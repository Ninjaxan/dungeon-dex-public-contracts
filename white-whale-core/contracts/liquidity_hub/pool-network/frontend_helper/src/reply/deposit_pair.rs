use cosmwasm_std::{coin, to_json_binary, Deps, DepsMut, Env, Reply, Response, Uint128, WasmMsg};
use white_whale_std::pool_network::{
    asset::AssetInfo, frontend_helper::TempState, incentive::QueryPosition,
};

use crate::{
    error::ContractError,
    state::{CONFIG, LP_BALANCE_BEFORE, TEMP_STATE},
};

/// The helper's current balance of the given LP token.
pub fn lp_balance(deps: Deps, env: &Env, lp_token: &AssetInfo) -> Result<Uint128, ContractError> {
    Ok(match lp_token {
        AssetInfo::NativeToken { denom } => {
            deps.querier
                .query_balance(env.contract.address.clone(), denom)?
                .amount
        }
        AssetInfo::Token { contract_addr } => {
            let balance: cw20::BalanceResponse = deps.querier.query_wasm_smart(
                contract_addr.clone(),
                &cw20::Cw20QueryMsg::Balance {
                    address: env.contract.address.to_string(),
                },
            )?;
            balance.balance
        }
    })
}

/// The reply ID for submessages after depositing to the pair contract.
pub const DEPOSIT_PAIR_REPLY_ID: u64 = 1;

/// Triggered after a new deposit is made to a pair.
///
/// Triggered to allow us to register the new contract in state.
pub fn deposit_pair(deps: DepsMut, env: Env, msg: Reply) -> Result<Response, ContractError> {
    msg.result
        .into_result()
        .map_err(|e| ContractError::DepositCallback { reason: e })?;

    let TempState {
        unbonding_duration,
        receiver,
        pair_addr,
    } = TEMP_STATE.load(deps.storage)?;
    let lp_balance_before = LP_BALANCE_BEFORE.load(deps.storage)?;
    TEMP_STATE.remove(deps.storage);
    LP_BALANCE_BEFORE.remove(deps.storage);

    // now perform the incentive position creation
    let config = CONFIG.load(deps.storage)?;

    let pair_info: white_whale_std::pool_network::asset::PairInfo = deps.querier.query_wasm_smart(
        pair_addr.clone(),
        &white_whale_std::pool_network::pair::QueryMsg::Pair {},
    )?;

    let incentive_address: white_whale_std::pool_network::incentive_factory::IncentiveResponse =
        deps.querier.query_wasm_smart(
            config.incentive_factory_addr,
            &white_whale_std::pool_network::incentive_factory::QueryMsg::Incentive {
                lp_asset: pair_info.liquidity_token.clone(),
            },
        )?;
    // return an error if there was no incentive address
    let incentive_address = incentive_address.map_or_else(
        || {
            Err(ContractError::MissingIncentive {
                pair_address: pair_addr.to_string(),
            })
        },
        Ok,
    )?;

    // only the LP tokens minted by this deposit belong to the receiver, not anything already held
    let lp_amount = lp_balance(deps.as_ref(), &env, &pair_info.liquidity_token)?
        .checked_sub(lp_balance_before)
        .map_err(cosmwasm_std::StdError::from)?;
    let mut messages = vec![];
    let mut funds = vec![];
    match pair_info.liquidity_token {
        AssetInfo::NativeToken { denom } => {
            // add the funds to the message
            funds.push(coin(lp_amount.u128(), denom));
        }
        AssetInfo::Token { contract_addr } => {
            // add a message to increase allowance on the incentive contract
            // to spend our new LP tokens
            messages.push(WasmMsg::Execute {
                contract_addr,
                msg: to_json_binary(&cw20::Cw20ExecuteMsg::IncreaseAllowance {
                    spender: incentive_address.to_string(),
                    amount: lp_amount,
                    expires: None,
                })?,
                funds: vec![],
            });
        }
    };

    // find out if the user has an open position with that unbonding_duration
    let positions: white_whale_std::pool_network::incentive::PositionsResponse =
        deps.querier.query_wasm_smart(
            incentive_address.clone(),
            &white_whale_std::pool_network::incentive::QueryMsg::Positions {
                address: receiver.clone().into_string(),
            },
        )?;
    let has_existing_position = positions.positions.into_iter().any(|position| {
        let QueryPosition::OpenPosition {
            unbonding_duration: position_unbonding_duration,
            ..
        } = position
        else {
            return false;
        };

        unbonding_duration == position_unbonding_duration
    });

    Ok(Response::default()
        .add_attributes(vec![
            ("action", "deposit_pair_reply"),
            ("pair_address", pair_addr.to_string().as_str()),
            ("lp_amount", &lp_amount.to_string()),
            ("unbonding_duration", &unbonding_duration.to_string()),
            ("receiver", receiver.as_ref()),
        ])
        .add_messages(messages)
        .add_message(WasmMsg::Execute {
            contract_addr: incentive_address.into_string(),
            msg: to_json_binary(&match has_existing_position {
                true => white_whale_std::pool_network::incentive::ExecuteMsg::ExpandPosition {
                    amount: lp_amount,
                    unbonding_duration,
                    receiver: Some(receiver.into_string()),
                },
                false => white_whale_std::pool_network::incentive::ExecuteMsg::OpenPosition {
                    amount: lp_amount,
                    unbonding_duration,
                    receiver: Some(receiver.into_string()),
                },
            })?,
            funds,
        }))
}
