use cosmwasm_std::{
    attr, coins, to_json_binary, BankMsg, CosmosMsg, DepsMut, Env, MessageInfo, Response, WasmMsg,
};
use white_whale_std::pool_network::asset::AssetInfo;
use white_whale_std::vault_network::vault::PaybackAmountResponse;

use crate::err::{StdResult, VaultRouterError};
use crate::state::ACTIVE_LOAN;

pub fn complete_loan(deps: DepsMut, env: Env, info: MessageInfo) -> StdResult<Response> {
    // check that the contract itself is executing this message
    if info.sender != env.contract.address {
        return Err(VaultRouterError::Unauthorized {});
    }

    // settle only the loan the router started, once every asset has been loaned
    let loan = ACTIVE_LOAN
        .may_load(deps.storage)?
        .ok_or(VaultRouterError::Unauthorized {})?;
    if loan.loans_received as usize != loan.loaned_assets.len() {
        return Err(VaultRouterError::Unauthorized {});
    }
    ACTIVE_LOAN.remove(deps.storage);
    let initiator = loan.initiator;

    let mut attributes = vec![];

    // pay back loans and profit
    let messages: Vec<Vec<CosmosMsg>> = loan
        .loaned_assets
        .into_iter()
        .zip(loan.pre_loan_balances)
        .map(|((vault, loaned_asset), pre_loan_balance)| {
            let payback_amount: PaybackAmountResponse = deps.querier.query_wasm_smart(
                vault.clone(),
                &white_whale_std::vault_network::vault::QueryMsg::GetPaybackAmount {
                    amount: loaned_asset.amount,
                },
            )?;

            // calculate amount router has after performing flash-loan
            let final_amount = match &loaned_asset.info {
                AssetInfo::NativeToken { denom } => {
                    let amount = deps
                        .querier
                        .query_balance(env.contract.address.clone(), denom)?;

                    amount.amount
                }
                AssetInfo::Token { contract_addr } => {
                    let res: cw20::BalanceResponse = deps.querier.query_wasm_smart(
                        contract_addr,
                        &cw20::Cw20QueryMsg::Balance {
                            address: env.contract.address.clone().into_string(),
                        },
                    )?;

                    res.balance
                }
            };

            // what the router held before the loan is not the initiator's profit
            let profit_amount = final_amount
                .checked_sub(pre_loan_balance)
                .and_then(|gained| gained.checked_sub(payback_amount.payback_amount))
                .map_err(|_| VaultRouterError::NegativeProfit {
                    input: loaned_asset.clone(),
                    output_amount: final_amount.saturating_sub(pre_loan_balance),
                    required_amount: payback_amount.payback_amount,
                })?;

            attributes.push(attr(
                "payback_amount",
                payback_amount.payback_amount.to_string(),
            ));
            attributes.push(attr("profit_amount", profit_amount.to_string()));

            let mut response_messages: Vec<CosmosMsg> = vec![];
            let payback_loan_msg: StdResult<CosmosMsg> = match loaned_asset.info.clone() {
                AssetInfo::NativeToken { denom } => Ok(BankMsg::Send {
                    to_address: vault,
                    amount: coins(payback_amount.payback_amount.u128(), denom),
                }
                .into()),
                AssetInfo::Token { contract_addr } => Ok(WasmMsg::Execute {
                    contract_addr,
                    funds: vec![],
                    msg: to_json_binary(&cw20::Cw20ExecuteMsg::Transfer {
                        recipient: vault,
                        amount: payback_amount.payback_amount,
                    })?,
                }
                .into()),
            };

            response_messages.push(payback_loan_msg?);

            // add profit message if non-zero profit
            if !profit_amount.is_zero() {
                let profit_payback_msg: StdResult<CosmosMsg> = match loaned_asset.info {
                    AssetInfo::NativeToken { denom } => Ok(BankMsg::Send {
                        to_address: initiator.clone().into_string(),
                        amount: coins(profit_amount.u128(), denom),
                    }
                    .into()),
                    AssetInfo::Token { contract_addr } => Ok(WasmMsg::Execute {
                        contract_addr,
                        funds: vec![],
                        msg: to_json_binary(&cw20::Cw20ExecuteMsg::Transfer {
                            recipient: initiator.clone().into_string(),
                            amount: profit_amount,
                        })?,
                    }
                    .into()),
                };

                response_messages.push(profit_payback_msg?);
            }

            Ok(response_messages)
        })
        .collect::<StdResult<Vec<Vec<_>>>>()?;

    Ok(Response::new()
        .add_messages(messages.concat())
        .add_attributes(vec![("method", "complete_loan")])
        .add_attributes(attributes))
}

#[cfg(test)]
mod tests {
    use cosmwasm_std::{coin, coins, to_json_binary, Addr, CosmosMsg, Uint128, WasmMsg};
    use cw_multi_test::{App, Executor};
    use white_whale_std::pool_network::asset::{Asset, AssetInfo};
    use white_whale_std::vault_network::vault_router::ExecuteMsg;

    use crate::{
        err::VaultRouterError,
        tests::{
            create_dummy_contract, mock_admin, mock_app_with_balance, mock_creator,
            mock_instantiate::{app_mock_instantiate, AppInstantiateResponse},
        },
    };

    fn uluna(amount: u128) -> Asset {
        Asset {
            amount: Uint128::new(amount),
            info: AssetInfo::NativeToken {
                denom: "uluna".to_string(),
            },
        }
    }

    /// A payload that sends `amount` uluna to the router from a dummy contract funded by the admin.
    fn native_repayment(app: &mut App, router: &Addr, amount: u128) -> Vec<CosmosMsg> {
        let dummy = create_dummy_contract(app);
        app.send_tokens(mock_admin(), dummy.clone(), &coins(amount, "uluna"))
            .unwrap();
        vec![WasmMsg::Execute {
            contract_addr: dummy.into_string(),
            msg: to_json_binary(&crate::tests::ExecuteMsg::Send {
                to_address: router.clone(),
                amount: coins(amount, "uluna"),
            })
            .unwrap(),
            funds: vec![],
        }
        .into()]
    }

    /// A payload in which the router pulls `amount` tokens from the admin (who approved it).
    fn token_repayment(app: &mut App, token: &Addr, router: &Addr, amount: u128) -> Vec<CosmosMsg> {
        app.execute_contract(
            mock_admin(),
            token.clone(),
            &cw20::Cw20ExecuteMsg::IncreaseAllowance {
                spender: router.to_string(),
                amount: Uint128::new(amount),
                expires: None,
            },
            &[],
        )
        .unwrap();
        vec![WasmMsg::Execute {
            contract_addr: token.to_string(),
            msg: to_json_binary(&cw20::Cw20ExecuteMsg::TransferFrom {
                owner: mock_admin().to_string(),
                recipient: router.to_string(),
                amount: Uint128::new(amount),
            })
            .unwrap(),
            funds: vec![],
        }
        .into()]
    }

    fn token_balance(app: &App, token: &Addr, address: &Addr) -> u128 {
        let res: cw20::BalanceResponse = app
            .wrap()
            .query_wasm_smart(
                token,
                &cw20::Cw20QueryMsg::Balance {
                    address: address.to_string(),
                },
            )
            .unwrap();
        res.balance.u128()
    }

    #[test]
    fn does_handle_native_zero_profit_loan() {
        let mut app = mock_app_with_balance(vec![(mock_admin(), coins(10_532, "uluna"))]);
        let AppInstantiateResponse {
            router_addr,
            native_vault_addr,
            ..
        } = app_mock_instantiate(&mut app);

        // the payload brings back the 32 fee on top of the 500 loan
        let msgs = native_repayment(&mut app, &router_addr, 32);
        app.execute_contract(
            mock_creator().sender,
            router_addr,
            &ExecuteMsg::FlashLoan {
                assets: vec![uluna(500)],
                msgs,
            },
            &[],
        )
        .unwrap();

        // native vault should have the 10k deposit + 532 returned from loan
        assert_eq!(
            app.wrap()
                .query_balance(native_vault_addr, "uluna")
                .unwrap(),
            coin(10_032, "uluna")
        );
    }

    #[test]
    fn does_handle_native_profit_loan() {
        let mut app = mock_app_with_balance(vec![(mock_admin(), coins(10_500, "uluna"))]);
        let AppInstantiateResponse {
            router_addr,
            native_vault_addr,
            ..
        } = app_mock_instantiate(&mut app);

        // payback amount is 532, but the payload brings an excess profit of 468
        let msgs = native_repayment(&mut app, &router_addr, 500);
        app.execute_contract(
            mock_creator().sender,
            router_addr,
            &ExecuteMsg::FlashLoan {
                assets: vec![uluna(500)],
                msgs,
            },
            &[],
        )
        .unwrap();

        assert_eq!(
            app.wrap()
                .query_balance(native_vault_addr, "uluna")
                .unwrap(),
            coin(10_032, "uluna")
        );
        // profit should have been returned back to loan creator
        assert_eq!(
            app.wrap()
                .query_balance(mock_creator().sender, "uluna")
                .unwrap(),
            coin(468, "uluna")
        );
    }

    #[test]
    fn does_handle_token_zero_profit_loan() {
        let mut app = mock_app_with_balance(vec![(mock_admin(), coins(10_000, "uluna"))]);
        let AppInstantiateResponse {
            router_addr,
            token_addr,
            token_vault_addr,
            ..
        } = app_mock_instantiate(&mut app);

        let msgs = token_repayment(&mut app, &token_addr, &router_addr, 32);
        app.execute_contract(
            mock_creator().sender,
            router_addr,
            &ExecuteMsg::FlashLoan {
                assets: vec![Asset {
                    amount: Uint128::new(500),
                    info: AssetInfo::Token {
                        contract_addr: token_addr.to_string(),
                    },
                }],
                msgs,
            },
            &[],
        )
        .unwrap();

        assert_eq!(token_balance(&app, &token_addr, &token_vault_addr), 10_032);
    }

    #[test]
    fn does_handle_token_profit_loan() {
        let mut app = mock_app_with_balance(vec![(mock_admin(), coins(10_000, "uluna"))]);
        let AppInstantiateResponse {
            router_addr,
            token_addr,
            token_vault_addr,
            ..
        } = app_mock_instantiate(&mut app);

        let msgs = token_repayment(&mut app, &token_addr, &router_addr, 500);
        app.execute_contract(
            mock_creator().sender,
            router_addr,
            &ExecuteMsg::FlashLoan {
                assets: vec![Asset {
                    amount: Uint128::new(500),
                    info: AssetInfo::Token {
                        contract_addr: token_addr.to_string(),
                    },
                }],
                msgs,
            },
            &[],
        )
        .unwrap();

        assert_eq!(token_balance(&app, &token_addr, &token_vault_addr), 10_032);
        // profit should have been returned back to loan creator
        assert_eq!(
            token_balance(&app, &token_addr, &mock_creator().sender),
            468
        );
    }

    #[test]
    fn does_error_on_negative_profit() {
        let mut app = mock_app_with_balance(vec![(mock_admin(), coins(10_005, "uluna"))]);
        let AppInstantiateResponse { router_addr, .. } = app_mock_instantiate(&mut app);

        // the payload only brings back 5 of the 66 fee
        let msgs = native_repayment(&mut app, &router_addr, 5);
        let err = app
            .execute_contract(
                mock_creator().sender,
                router_addr,
                &ExecuteMsg::FlashLoan {
                    assets: vec![uluna(1_000)],
                    msgs,
                },
                &[],
            )
            .unwrap_err();

        assert_eq!(
            err.root_cause().to_string(),
            VaultRouterError::NegativeProfit {
                input: uluna(1_000),
                output_amount: Uint128::new(1_005),
                required_amount: Uint128::new(1_066)
            }
            .to_string()
        );
    }

    #[test]
    fn does_require_authorization() {
        let mut app = mock_app_with_balance(vec![(mock_admin(), coins(10_000, "uluna"))]);
        let AppInstantiateResponse {
            router_addr,
            native_vault_addr,
            ..
        } = app_mock_instantiate(&mut app);

        // now try to complete loan from unauthorized addr
        let err = app
            .execute_contract(
                mock_creator().sender,
                router_addr,
                &ExecuteMsg::CompleteLoan {
                    initiator: mock_creator().sender,
                    loaned_assets: vec![(native_vault_addr.into_string(), uluna(1_000))],
                },
                &[],
            )
            .unwrap_err();

        assert_eq!(
            err.downcast::<VaultRouterError>().unwrap(),
            VaultRouterError::Unauthorized {}
        );
    }

    // Audit fix: a CompleteLoan the router did not start (e.g. smuggled into a payload) pays nothing.
    #[test]
    fn rejects_complete_loan_without_active_loan() {
        let mut app = mock_app_with_balance(vec![(mock_admin(), coins(11_000, "uluna"))]);
        let AppInstantiateResponse {
            router_addr,
            native_vault_addr,
            ..
        } = app_mock_instantiate(&mut app);
        app.send_tokens(mock_admin(), router_addr.clone(), &coins(1_000, "uluna"))
            .unwrap();

        let err = app
            .execute_contract(
                router_addr.clone(),
                router_addr,
                &ExecuteMsg::CompleteLoan {
                    initiator: mock_creator().sender,
                    loaned_assets: vec![(native_vault_addr.into_string(), uluna(1))],
                },
                &[],
            )
            .unwrap_err();
        assert_eq!(
            err.downcast::<VaultRouterError>().unwrap(),
            VaultRouterError::Unauthorized {}
        );
    }

    // Audit fix: funds the router already held are not paid out as the initiator's profit.
    #[test]
    fn does_not_sweep_pre_existing_router_balance() {
        let mut app = mock_app_with_balance(vec![(mock_admin(), coins(11_032, "uluna"))]);
        let AppInstantiateResponse {
            router_addr,
            native_vault_addr,
            ..
        } = app_mock_instantiate(&mut app);
        // someone else's funds stranded in the router
        app.send_tokens(mock_admin(), router_addr.clone(), &coins(1_000, "uluna"))
            .unwrap();

        let msgs = native_repayment(&mut app, &router_addr, 32);
        app.execute_contract(
            mock_creator().sender,
            router_addr.clone(),
            &ExecuteMsg::FlashLoan {
                assets: vec![uluna(500)],
                msgs,
            },
            &[],
        )
        .unwrap();

        assert_eq!(
            app.wrap()
                .query_balance(native_vault_addr, "uluna")
                .unwrap(),
            coin(10_032, "uluna")
        );
        assert_eq!(
            app.wrap()
                .query_balance(mock_creator().sender, "uluna")
                .unwrap(),
            coin(0, "uluna")
        );
        assert_eq!(
            app.wrap().query_balance(router_addr, "uluna").unwrap(),
            coin(1_000, "uluna")
        );
    }
}
