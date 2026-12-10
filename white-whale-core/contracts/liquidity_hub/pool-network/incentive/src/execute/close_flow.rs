use cosmwasm_std::{
    coins, to_json_binary, BankMsg, CosmosMsg, DepsMut, Env, MessageInfo, Order, Response,
    StdResult, Uint128, WasmMsg,
};

use white_whale_std::pool_network::asset::AssetInfo;
use white_whale_std::pool_network::incentive::{Flow, FlowIdentifier};

use crate::helpers::{
    get_current_epoch, get_flow_asset_amount_at_epoch, get_flow_current_end_epoch,
    get_flow_end_epoch,
};
use crate::{
    error::ContractError,
    state::{CLOSED_POSITIONS, CONFIG, FLOWS, OPEN_POSITIONS},
};

/// The amount a flow distributes in total, counting every expansion.
pub(crate) fn flow_total(flow: &Flow) -> Uint128 {
    flow.asset_history
        .last_key_value()
        .map(|(_, (amount, _))| *amount)
        .unwrap_or(flow.flow_asset.amount)
}

/// Fills `emitted_tokens` through `last_epoch` with exactly the numbers `claim` would compute,
/// and returns the cumulative emission at `last_epoch`. Epochs already recorded are kept as is.
pub(crate) fn emitted_through(flow: &mut Flow, last_epoch: u64) -> StdResult<Uint128> {
    let mut emitted = Uint128::zero();
    if last_epoch < flow.start_epoch {
        return Ok(emitted);
    }
    for epoch in flow.start_epoch..=last_epoch {
        if let Some(recorded) = flow.emitted_tokens.get(&epoch) {
            emitted = *recorded;
            continue;
        }
        // Same baseline as claim.rs: zero when nothing was ever recorded, else the previous
        // epoch's record (zero if that one is missing).
        let previous = if flow.emitted_tokens.is_empty() {
            Uint128::zero()
        } else {
            *flow
                .emitted_tokens
                .get(&epoch.saturating_sub(1))
                .unwrap_or(&Uint128::zero())
        };
        let amount = get_flow_asset_amount_at_epoch(flow, epoch);
        let end = get_flow_current_end_epoch(flow, epoch);
        let remaining = amount.saturating_sub(previous);
        let emission = if end > epoch {
            remaining.checked_div(Uint128::from(end - epoch))?
        } else {
            remaining
        };
        emitted = emission.checked_add(previous)?;
        flow.emitted_tokens.insert(epoch, emitted);
    }
    Ok(emitted)
}

/// Closes a flow from the current epoch on (v1.0.14).
///
/// Upstream deleted the flow and returned `flow_asset.amount - claimed` to the creator. That
/// took back rewards stakers had already earned but not claimed, ignored expansions (1.0.11) or,
/// paired with the expand_flow reset bug, paid them twice (1.0.12, audit 2026-11-11).
///
/// Now the flow stops emitting after the current epoch and stays in storage, so every staker can
/// still claim what was emitted up to now. Only the never-emitted remainder goes back to the
/// creator, and never more than the contract holds beyond what other flows and staked LP need.
pub fn close_flow(
    deps: DepsMut,
    env: Env,
    info: MessageInfo,
    flow_identifier: FlowIdentifier,
) -> Result<Response, ContractError> {
    let config = CONFIG.load(deps.storage)?;
    let factory_config: white_whale_std::pool_network::incentive_factory::ConfigResponse =
        deps.querier.query_wasm_smart(
            config.factory_address.clone().into_string(),
            &white_whale_std::pool_network::incentive_factory::QueryMsg::Config {},
        )?;

    let flows = FLOWS
        .range(deps.storage, None, None, Order::Ascending)
        .collect::<StdResult<Vec<(_, Flow)>>>()?;
    let (key, mut flow) = flows
        .iter()
        .find(|(_, flow)| match &flow_identifier {
            FlowIdentifier::Id(id) => flow.flow_id == *id,
            FlowIdentifier::Label(label) => flow.flow_label.as_ref() == Some(label),
        })
        .cloned()
        .ok_or(ContractError::NonExistentFlow {
            invalid_identifier: flow_identifier.clone(),
        })?;

    if !(flow.flow_creator == info.sender || info.sender == factory_config.owner) {
        return Err(ContractError::UnauthorizedFlowClose { flow_identifier });
    }

    let current_epoch = get_current_epoch(deps.as_ref())?;
    let total = flow_total(&flow);
    // The last epoch that pays out: this one, or the flow's own last epoch if it already ended.
    let last_paid_epoch = current_epoch.min(get_flow_end_epoch(&flow).saturating_sub(1));
    let emitted = emitted_through(&mut flow, last_paid_epoch)?;
    let owed_to_stakers = emitted.max(flow.claimed_amount);
    let unemitted = total.saturating_sub(owed_to_stakers);

    // What this contract must keep: every other flow's unclaimed rewards in the same asset, this
    // flow's earned-but-unclaimed rewards and, if the asset is the LP token, all staked LP.
    let mut reserved = owed_to_stakers.saturating_sub(flow.claimed_amount);
    for (other_key, other) in flows.iter() {
        if *other_key != key && other.flow_asset.info == flow.flow_asset.info {
            reserved = reserved.checked_add(flow_total(other).saturating_sub(other.claimed_amount))?;
        }
    }
    if flow.flow_asset.info == config.lp_asset {
        for positions in OPEN_POSITIONS.range(deps.storage, None, None, Order::Ascending) {
            for p in positions?.1 {
                reserved = reserved.checked_add(p.amount)?;
            }
        }
        for positions in CLOSED_POSITIONS.range(deps.storage, None, None, Order::Ascending) {
            for p in positions?.1 {
                reserved = reserved.checked_add(p.amount)?;
            }
        }
    }
    let balance = match &flow.flow_asset.info {
        AssetInfo::NativeToken { denom } => {
            deps.querier
                .query_balance(env.contract.address.clone(), denom)?
                .amount
        }
        AssetInfo::Token { contract_addr } => {
            let r: cw20::BalanceResponse = deps.querier.query_wasm_smart(
                contract_addr,
                &cw20::Cw20QueryMsg::Balance {
                    address: env.contract.address.to_string(),
                },
            )?;
            r.balance
        }
    };
    let amount_to_return = unemitted.min(balance.saturating_sub(reserved));

    // Truncate: from the next epoch on the flow distributes nothing more. Earlier epochs keep
    // their exact emissions because claim reads the history only up to each epoch.
    let stop_epoch = last_paid_epoch + 1;
    flow.asset_history.retain(|epoch, _| *epoch < stop_epoch);
    flow.asset_history
        .insert(stop_epoch, (owed_to_stakers, stop_epoch));
    FLOWS.save(deps.storage, key, &flow)?;

    let mut messages: Vec<CosmosMsg> = vec![];
    if !amount_to_return.is_zero() {
        messages.push(match &flow.flow_asset.info {
            AssetInfo::NativeToken { denom } => BankMsg::Send {
                to_address: flow.flow_creator.clone().into_string(),
                amount: coins(amount_to_return.u128(), denom),
            }
            .into(),
            AssetInfo::Token { contract_addr } => WasmMsg::Execute {
                contract_addr: contract_addr.clone(),
                msg: to_json_binary(&cw20::Cw20ExecuteMsg::Transfer {
                    recipient: flow.flow_creator.clone().into_string(),
                    amount: amount_to_return,
                })?,
                funds: vec![],
            }
            .into(),
        });
    }

    Ok(Response::default()
        .add_attributes(vec![
            ("action", "close_flow".to_string()),
            ("flow_identifier", flow_identifier.to_string()),
            ("last_paid_epoch", last_paid_epoch.to_string()),
            ("owed_to_stakers", owed_to_stakers.to_string()),
            ("returned", amount_to_return.to_string()),
        ])
        .add_messages(messages))
}
