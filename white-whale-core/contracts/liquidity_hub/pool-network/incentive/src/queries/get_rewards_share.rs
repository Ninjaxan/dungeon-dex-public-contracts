use cosmwasm_std::{Addr, Decimal256, Deps, Order, Uint128};
use cw_storage_plus::Bound;

use white_whale_std::pool_network::incentive::RewardsShareResponse;

use crate::error::ContractError;
use crate::helpers;
use crate::state::{ADDRESS_WEIGHT_HISTORY, GLOBAL_WEIGHT_SNAPSHOT};

#[allow(unused_assignments)]
/// Gets the global weight for the current epoch. Returns a [GlobalWeightResponse] struct or an error
/// if no global weight snapshot has been taken for the current epoch.
pub fn get_rewards_share(deps: Deps, address: Addr) -> Result<RewardsShareResponse, ContractError> {
    let mut last_user_weight_seen: Uint128 = Uint128::zero();
    let earliest_available_weight_for_user =
        helpers::get_earliest_available_weight_snapshot_for_user(deps, &&address)?;

    let current_epoch = helpers::get_current_epoch(deps)?;

    if !earliest_available_weight_for_user.is_empty() {
        (_, last_user_weight_seen) = earliest_available_weight_for_user[0];
    } else {
        let global_weight_at_current_epoch = GLOBAL_WEIGHT_SNAPSHOT
            .may_load(deps.storage, current_epoch)?
            .unwrap_or_default();

        return Ok(RewardsShareResponse {
            address,
            global_weight: global_weight_at_current_epoch,
            address_weight: Uint128::zero(),
            share: Decimal256::zero(),
            epoch_id: current_epoch,
        });
    }

    // the latest recorded weight at or before the current epoch, read directly instead of probing
    // every epoch since the first record (unbounded scan, audit 2026-12-11)
    if let Some((_, weight)) = ADDRESS_WEIGHT_HISTORY
        .prefix(&address)
        .range(
            deps.storage,
            None,
            Some(Bound::inclusive(current_epoch)),
            Order::Descending,
        )
        .next()
        .transpose()?
    {
        last_user_weight_seen = weight;
    }

    let global_weight_at_current_epoch =
        GLOBAL_WEIGHT_SNAPSHOT.may_load(deps.storage, current_epoch)?;

    if let Some(global_weight_snapshot) = global_weight_at_current_epoch {
        // zero global weight is a zero share, not a divide-by-zero panic (audit 2026-12-11)
        let user_share_at_epoch = if global_weight_snapshot.is_zero() {
            Decimal256::zero()
        } else {
            Decimal256::from_ratio(last_user_weight_seen, global_weight_snapshot)
        };

        Ok(RewardsShareResponse {
            address,
            global_weight: global_weight_snapshot,
            address_weight: last_user_weight_seen,
            share: user_share_at_epoch,
            epoch_id: current_epoch,
        })
    } else {
        Err(ContractError::GlobalWeightSnapshotNotTakenForEpoch {
            epoch: current_epoch,
        })
    }
}
