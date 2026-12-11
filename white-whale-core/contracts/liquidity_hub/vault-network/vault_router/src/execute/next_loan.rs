use cosmwasm_std::{to_json_binary, DepsMut, Env, MessageInfo, Response, WasmMsg};
use white_whale_std::pool_network::asset::AssetInfo;

use white_whale_std::vault_network::vault_router::ExecuteMsg;

use crate::err::{StdResult, VaultRouterError};
use crate::execute::flash_loan::vault_loan_msg;
use crate::state::{ACTIVE_LOAN, CONFIG};

pub fn next_loan(
    deps: DepsMut,
    env: Env,
    info: MessageInfo,
    source_vault: String,
    source_vault_asset: AssetInfo,
) -> StdResult<Response> {
    // check that the source vault is executing this message and it is a vault created by the WW vault factory
    let config = CONFIG.load(deps.storage)?;

    let Some(queried_vault) = deps.querier.query_wasm_smart::<Option<String>>(
        config.vault_factory,
        &white_whale_std::vault_network::vault_factory::QueryMsg::Vault {
            asset_info: source_vault_asset.clone(),
        },
    )?
    else {
        return Err(VaultRouterError::Unauthorized {});
    };

    let validated_source_vault = deps.api.addr_validate(&source_vault)?;

    if info.sender != validated_source_vault
        || deps.api.addr_validate(&queried_vault)? != validated_source_vault
    {
        return Err(VaultRouterError::Unauthorized {});
    }

    // the callback must be the next loan the router itself started, from the vault it expects
    let mut loan = ACTIVE_LOAN
        .may_load(deps.storage)?
        .ok_or(VaultRouterError::Unauthorized {})?;
    let stage = loan.loans_received as usize;
    match loan.loaned_assets.get(stage) {
        Some((vault, asset)) if vault == &source_vault && asset.info == source_vault_asset => {}
        _ => return Err(VaultRouterError::Unauthorized {}),
    }
    loan.loans_received += 1;

    let messages = match loan.loaned_assets.get(stage + 1) {
        // loan next asset
        Some((vault, asset)) => vec![vault_loan_msg(&loan.initiator, vault, asset)?],
        None => {
            let mut payload = std::mem::take(&mut loan.payload);
            // pay back all the loans at the end
            payload.push(
                WasmMsg::Execute {
                    contract_addr: env.contract.address.to_string(),
                    funds: vec![],
                    msg: to_json_binary(&ExecuteMsg::CompleteLoan {
                        initiator: loan.initiator.clone(),
                        loaned_assets: loan.loaned_assets.clone(),
                    })?,
                }
                .into(),
            );
            payload
        }
    };
    ACTIVE_LOAN.save(deps.storage, &loan)?;

    Ok(Response::new()
        .add_messages(messages)
        .add_attributes(vec![("method", "next_loan")]))
}

#[cfg(test)]
mod tests {
    use cosmwasm_std::{coins, Addr};
    use cw_multi_test::Executor;
    use white_whale_std::pool_network::asset::AssetInfo;

    use white_whale_std::vault_network::vault_router::ExecuteMsg;

    use crate::err::VaultRouterError;
    use crate::tests::mock_instantiate::{app_mock_instantiate, AppInstantiateResponse};
    use crate::tests::{mock_admin, mock_app_with_balance};

    // Once the nested flashloan feature is enabled again, write proper tests covering payload verification,
    // order of execution, next_loan is called as it should with nested loans and so on.

    #[test]
    fn does_require_authorization() {
        let mut app = mock_app_with_balance(vec![(mock_admin(), coins(10_000, "uluna"))]);

        let AppInstantiateResponse {
            router_addr,
            factory_addr,
            ..
        } = app_mock_instantiate(&mut app);

        // try calling NextLoan with an unauthorized vault, i.e. one that doesn't exist on the factory
        let err = app
            .execute_contract(
                Addr::unchecked("unauthorized"),
                router_addr.clone(),
                &ExecuteMsg::NextLoan {
                    initiator: Addr::unchecked("initiator_addr"),
                    source_vault: "source_vault".to_string(),
                    source_vault_asset_info: AssetInfo::Token {
                        contract_addr: "non_existing".to_string(),
                    },
                    payload: vec![],
                    to_loan: vec![],
                    loaned_assets: vec![],
                },
                &[],
            )
            .unwrap_err();

        assert_eq!(
            err.downcast::<VaultRouterError>().unwrap(),
            VaultRouterError::Unauthorized {}
        );

        let luna_vault: Option<String> = app
            .wrap()
            .query_wasm_smart(
                factory_addr,
                &white_whale_std::vault_network::vault_factory::QueryMsg::Vault {
                    asset_info: AssetInfo::NativeToken {
                        denom: "uluna".to_string(),
                    },
                },
            )
            .unwrap();

        //query address of vault contract
        let err = app
            .execute_contract(
                Addr::unchecked("unauthorized"),
                router_addr,
                &ExecuteMsg::NextLoan {
                    initiator: Addr::unchecked("initiator_addr"),
                    source_vault: luna_vault.unwrap(),
                    source_vault_asset_info: AssetInfo::NativeToken {
                        denom: "uluna".to_string(),
                    },
                    payload: vec![],
                    to_loan: vec![],
                    loaned_assets: vec![],
                },
                &[],
            )
            .unwrap_err();

        assert_eq!(
            err.downcast::<VaultRouterError>().unwrap(),
            VaultRouterError::Unauthorized {}
        );
    }

    // Audit fix: a callback from a genuine vault is still rejected unless it continues a loan the
    // router itself started; its initiator / loaned_assets fields are never trusted.
    #[test]
    fn rejects_vault_callback_without_active_loan() {
        let mut app = mock_app_with_balance(vec![(mock_admin(), coins(10_000, "uluna"))]);

        let AppInstantiateResponse {
            router_addr,
            native_vault_addr,
            ..
        } = app_mock_instantiate(&mut app);

        let err = app
            .execute_contract(
                native_vault_addr.clone(),
                router_addr,
                &ExecuteMsg::NextLoan {
                    initiator: Addr::unchecked("attacker"),
                    source_vault: native_vault_addr.to_string(),
                    source_vault_asset_info: AssetInfo::NativeToken {
                        denom: "uluna".to_string(),
                    },
                    payload: vec![],
                    to_loan: vec![],
                    loaned_assets: vec![],
                },
                &[],
            )
            .unwrap_err();

        assert_eq!(
            err.downcast::<VaultRouterError>().unwrap(),
            VaultRouterError::Unauthorized {}
        );
    }
}
