use cosmwasm_std::{Deps, Uint128};

use white_whale_std::pool_network::{asset::Asset, incentive::RewardsResponse};

use crate::claim::walk_rewards;
use crate::error::ContractError;
use crate::helpers;
use crate::state::LAST_CLAIMED_EPOCH;

/// Gets the rewards the address's next claim would pay. Runs the same walk as claim, on a copy
/// of the flows, so the two always agree.
pub fn get_rewards(deps: Deps, address: String) -> Result<RewardsResponse, ContractError> {
    let address = deps.api.addr_validate(&address)?;
    let current_epoch = helpers::get_current_epoch(deps)?;
    let last_claimed_epoch = LAST_CLAIMED_EPOCH.may_load(deps.storage, &address)?;

    if last_claimed_epoch == Some(current_epoch) {
        return Ok(RewardsResponse { rewards: vec![] });
    }

    let mut flows = helpers::get_available_flows(deps, &current_epoch)?;
    let walk = walk_rewards(deps, &address, current_epoch, last_claimed_epoch, &mut flows)?;

    let rewards = flows
        .iter()
        .zip(walk.rewards)
        .filter(|(_, amount)| *amount > Uint128::zero())
        .map(|(flow, amount)| Asset {
            amount,
            info: flow.flow_asset.info.clone(),
        })
        .collect();

    Ok(RewardsResponse { rewards })
}
