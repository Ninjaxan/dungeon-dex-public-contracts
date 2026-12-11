use cosmwasm_std::{
    to_json_binary, Addr, BankMsg, Coin, CosmosMsg, Decimal256, Deps, DepsMut, MessageInfo,
    Order, StdResult, Uint128, Uint256, WasmMsg,
};
use cw_storage_plus::Bound;

use white_whale_std::pool_network::asset::AssetInfo;
use white_whale_std::pool_network::incentive::Flow;

use crate::helpers::{get_flow_asset_amount_at_epoch, get_flow_current_end_epoch};
use crate::state::{EpochId, ADDRESS_WEIGHT_HISTORY, GLOBAL_WEIGHT_SNAPSHOT, LAST_CLAIMED_EPOCH};
use crate::{error::ContractError, helpers, state::FLOWS};

/// The most epochs a single claim walks. A claim that stops short records where it stopped,
/// so the next claim carries on from there and no epoch is ever skipped.
pub const EPOCH_CLAIM_CAP: u64 = 100u64;

/// Result of walking a user's unclaimed epochs.
pub struct RewardWalk {
    /// Last epoch this walk covered. Saved as the user's last claimed epoch.
    pub claim_until: EpochId,
    /// The user's weight from `claim_until + 1` on, carried into the weight history.
    pub carry_weight: Uint128,
    /// Reward per flow, same order as the flows passed in.
    pub rewards: Vec<Uint128>,
}

/// The user's weight in effect at `epoch`: the latest weight-history entry at or before it.
fn weight_at(deps: Deps, address: &Addr, epoch: EpochId) -> StdResult<Uint128> {
    Ok(ADDRESS_WEIGHT_HISTORY
        .prefix(address)
        .range(
            deps.storage,
            None,
            Some(Bound::inclusive(epoch)),
            Order::Descending,
        )
        .next()
        .transpose()?
        .map(|(_, weight)| weight)
        .unwrap_or_default())
}

fn flow_totals(flow: &Flow) -> (Uint128, EpochId) {
    flow.asset_history
        .last_key_value()
        .map(|(_, v)| *v)
        .unwrap_or((flow.flow_asset.amount, flow.end_epoch))
}

/// Walks one window of at most [`EPOCH_CLAIM_CAP`] unclaimed epochs, shared by claim and the
/// rewards query so both always agree. Updates each flow's emitted tokens and claimed amount
/// in place; claim saves them, the query throws them away.
pub fn walk_rewards(
    deps: Deps,
    address: &Addr,
    current_epoch: EpochId,
    last_claimed_epoch: Option<EpochId>,
    flows: &mut [Flow],
) -> Result<RewardWalk, ContractError> {
    let mut rewards = vec![Uint128::zero(); flows.len()];

    // a flow still owes something unless it ended and was fully paid out
    let is_open = |flow: &Flow| {
        let (total, end) = flow_totals(flow);
        !(current_epoch > end && flow.claimed_amount == total)
    };

    // Epochs before the earliest open flow pay nothing, so the window starts there instead of
    // spending the cap on them. A first claim starts at the flow's start, not at the user's
    // first weight: each epoch's emission is built from the previous epoch's emitted total, so
    // a flow must be walked from its start without gaps.
    let earliest_flow_start = flows
        .iter()
        .filter(|f| is_open(f))
        .map(|f| f.start_epoch)
        .min()
        .unwrap_or(current_epoch);
    // The address has no weight before its first recorded weight, so never start a window earlier
    // (otherwise a first claim can spend its whole window on epochs before the address staked).
    let first_weight_epoch = ADDRESS_WEIGHT_HISTORY
        .prefix(address)
        .keys(deps.storage, None, None, Order::Ascending)
        .next()
        .transpose()?
        .unwrap_or(current_epoch);
    // Emission records are chained epoch to epoch, so they are walked from here...
    let walk_from = match last_claimed_epoch {
        Some(last) => (last + 1).max(earliest_flow_start),
        None => earliest_flow_start,
    };
    // ...but the 100-epoch window and the payout start where the address has weight.
    let start = walk_from.max(first_weight_epoch);

    let claim_until = if start > current_epoch {
        current_epoch
    } else {
        current_epoch.min(start + EPOCH_CLAIM_CAP - 1)
    };

    for (i, flow) in flows.iter_mut().enumerate() {
        if !is_open(flow) {
            continue;
        }
        let (expanded_asset_amount, expanded_end_epoch) = flow_totals(flow);

        // end epoch is exclusive
        let first = walk_from.max(flow.start_epoch);
        let last = claim_until.min(expanded_end_epoch.saturating_sub(1));
        if first > last {
            continue;
        }

        for epoch_id in first..=last {
            // tokens emitted up to the previous epoch; zero if nobody recorded it yet
            let emitted_tokens = *flow
                .emitted_tokens
                .get(&epoch_id.saturating_sub(1))
                .unwrap_or(&Uint128::zero());

            // use the flow asset amount at this epoch considering flow expansions
            let flow_asset_amount = get_flow_asset_amount_at_epoch(flow, epoch_id);
            let flow_expanded_end_epoch = get_flow_current_end_epoch(flow, epoch_id);

            let emission_per_epoch = flow_asset_amount
                .saturating_sub(emitted_tokens)
                .checked_div(Uint128::from(flow_expanded_end_epoch - epoch_id))?;

            flow.emitted_tokens
                .entry(epoch_id)
                .or_insert(emission_per_epoch.checked_add(emitted_tokens)?);

            if epoch_id < start {
                continue; // before the address staked: bookkeeping only
            }
            let user_weight = weight_at(deps, address, epoch_id)?;
            if user_weight.is_zero() {
                continue;
            }

            let global_weight_at_epoch = GLOBAL_WEIGHT_SNAPSHOT
                .may_load(deps.storage, epoch_id)?
                .unwrap_or_default();
            if global_weight_at_epoch.is_zero() {
                continue;
            }

            let user_share_at_epoch = Decimal256::from_ratio(user_weight, global_weight_at_epoch);
            let user_reward_at_epoch: Uint128 =
                (Uint256::from_uint128(emission_per_epoch) * user_share_at_epoch).try_into()?;

            // sanity check for user_reward_at_epoch
            if user_reward_at_epoch > emission_per_epoch
                || user_reward_at_epoch.checked_add(flow.claimed_amount)? > expanded_asset_amount
            {
                return Err(ContractError::InvalidReward {});
            }

            flow.claimed_amount = flow.claimed_amount.checked_add(user_reward_at_epoch)?;
            rewards[i] = rewards[i].checked_add(user_reward_at_epoch)?;
        }
    }

    Ok(RewardWalk {
        claim_until,
        carry_weight: weight_at(deps, address, claim_until + 1)?,
        rewards,
    })
}

/// Performs the claim function, returning all the [`CosmosMsg`]'s to run.
pub fn claim(deps: &mut DepsMut, info: &MessageInfo) -> Result<Vec<CosmosMsg>, ContractError> {
    let address = info.sender.clone();
    let current_epoch = helpers::get_current_epoch(deps.as_ref())?;
    let last_claimed_epoch = LAST_CLAIMED_EPOCH.may_load(deps.storage, &address)?;

    if last_claimed_epoch == Some(current_epoch) {
        return Err(ContractError::NothingToClaim {});
    }

    let mut flows = helpers::get_available_flows(deps.as_ref(), &current_epoch)?;
    let walk = walk_rewards(
        deps.as_ref(),
        &address,
        current_epoch,
        last_claimed_epoch,
        &mut flows,
    )?;

    let mut messages: Vec<CosmosMsg> = vec![];
    for (flow, reward) in flows.iter().zip(walk.rewards.iter()) {
        // save every flow, not only paying ones: emitted-token records feed other users' math
        FLOWS.save(deps.storage, (flow.start_epoch, flow.flow_id), flow)?;
        if reward.is_zero() {
            continue;
        }
        messages.push(match &flow.flow_asset.info {
            AssetInfo::NativeToken { denom } => BankMsg::Send {
                to_address: address.to_string(),
                amount: vec![Coin {
                    amount: *reward,
                    denom: denom.to_owned(),
                }],
            }
            .into(),
            AssetInfo::Token { contract_addr } => WasmMsg::Execute {
                contract_addr: contract_addr.to_owned(),
                msg: to_json_binary(&cw20::Cw20ExecuteMsg::Transfer {
                    recipient: address.to_string(),
                    amount: *reward,
                })?,
                funds: vec![],
            }
            .into(),
        });
    }

    // drop the weight history the walk has used up, keep anything later (a position change
    // after claim_until must not be overwritten with an older weight), and record the weight
    // in effect from the next unclaimed epoch
    let next_epoch = walk.claim_until + 1;
    let used: Vec<EpochId> = ADDRESS_WEIGHT_HISTORY
        .prefix(&address)
        .keys(
            deps.storage,
            None,
            Some(Bound::inclusive(next_epoch)),
            Order::Ascending,
        )
        .collect::<StdResult<_>>()?;
    for epoch in used {
        ADDRESS_WEIGHT_HISTORY.remove(deps.storage, (&address, epoch));
    }
    ADDRESS_WEIGHT_HISTORY.save(deps.storage, (&address, next_epoch), &walk.carry_weight)?;

    LAST_CLAIMED_EPOCH.save(deps.storage, &address, &walk.claim_until)?;

    Ok(messages)
}
