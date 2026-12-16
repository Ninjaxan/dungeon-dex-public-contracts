//! Exchange rates for StableSwap pairs that hold liquid staking tokens (LSTs).
//!
//! The StableSwap curve assumes both assets are worth the same. An LST is worth more than the coin
//! it wraps, and that value grows with staking rewards, so its amounts are multiplied by the
//! exchange rate of its staking hub before any curve math and divided back afterwards.
//!
//! The hubs are fixed in the code on purpose: nobody, including the factory owner, can point a pool
//! at a fake rate. Supporting another LST takes a new code version. A hub is trusted completely,
//! because it is also the minter of its token: a malicious hub could mint its way through the pool
//! whatever rate we used.
//!
//! Withdrawals never read a rate, so a broken hub can stop swaps and deposits but not exits.

use cosmwasm_std::{Decimal, QuerierWrapper, Uint128, Uint256};
use serde::{Deserialize, Serialize};

use dungeon_dex_std::pool_network::asset::{AssetInfo, PairType};
use dungeon_dex_std::pool_network::pair::PoolFee;

use crate::error::ContractError;
use crate::helpers::{self, SwapComputation};

/// (asset id, staking hub) on Terra (phoenix-1). Both hubs answer `state` with an `exchange_rate`.
const LST_HUBS: &[(&str, &str)] = &[
    // ampLUNA, Eris
    (
        "terra1ecgazyd0waaj3g7l9cmy5gulhxkps2gmxu9ghducvuypjq68mq2s5lvsct",
        "terra10788fkzah89xrdm27zkj5yvhj9x3494lxawzm5qq3vvxcqz2yzaqyd3enk",
    ),
    // boneLUNA, BackBone Labs
    (
        "terra17aj4ty4sz4yhgm08na8drc0v03v2jwr3waxcqrwhajj729zhl7zqnpc0ml",
        "terra1l2nd99yze5fszmhl5svyh5fky9wm4nz4etlgnztfu4e8809gd52q04n3ea",
    ),
    #[cfg(test)]
    ("ulst", "contract0"),
];

/// A rate outside of these bounds means the hub is broken or was slashed beyond recognition.
const MIN_RATE: Decimal = Decimal::one();
const MAX_RATE: u128 = 100;

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum HubQueryMsg {
    State {},
}

/// Only the field we need. Not `cw_serde`, which would reject the hub's other fields.
#[derive(Deserialize)]
struct HubState {
    exchange_rate: Decimal,
}

/// How much of the underlying coin one unit of each asset is worth. 1 for anything but a known LST
/// in a StableSwap pair.
pub fn query_rates(
    querier: &QuerierWrapper,
    pair_type: &PairType,
    asset_infos: [&AssetInfo; 2],
) -> Result<[Decimal; 2], ContractError> {
    let mut rates = [Decimal::one(); 2];
    if let PairType::StableSwap { .. } = pair_type {
        for (rate, info) in rates.iter_mut().zip(asset_infos) {
            let id = match info {
                AssetInfo::Token { contract_addr } => contract_addr,
                AssetInfo::NativeToken { denom } => denom,
            };
            if let Some((_, hub)) = LST_HUBS.iter().find(|(asset, _)| asset == id) {
                let state: HubState = querier.query_wasm_smart(*hub, &HubQueryMsg::State {})?;
                *rate = state.exchange_rate;
                if *rate < MIN_RATE || *rate > Decimal::from_ratio(MAX_RATE, 1u128) {
                    return Err(ContractError::InvalidExchangeRate { rate: *rate });
                }
            }
        }
    }
    Ok(rates)
}

/// Token amount -> underlying value, rounded down.
pub fn to_value(amount: Uint128, rate: Decimal) -> Result<Uint128, ContractError> {
    amount
        .checked_mul_floor(rate)
        .map_err(|_| ContractError::SwapOverflowError {})
}

/// Token amount -> underlying value, rounded up.
pub fn to_value_ceil(amount: Uint128, rate: Decimal) -> Result<Uint128, ContractError> {
    amount
        .checked_mul_ceil(rate)
        .map_err(|_| ContractError::SwapOverflowError {})
}

/// Underlying value -> token amount, rounded down.
pub fn from_value(value: Uint128, rate: Decimal) -> Result<Uint128, ContractError> {
    value
        .checked_div_floor(rate)
        .map_err(|_| ContractError::SwapOverflowError {})
}

/// Underlying value -> token amount, rounded up.
pub fn from_value_ceil(value: Uint128, rate: Decimal) -> Result<Uint128, ContractError> {
    value
        .checked_div_ceil(rate)
        .map_err(|_| ContractError::SwapOverflowError {})
}

/// [from_value] for the 256-bit amounts of the reverse simulation.
pub fn from_value_256(value: Uint256, rate: Decimal) -> Result<Uint256, ContractError> {
    Ok(from_value(
        value
            .try_into()
            .map_err(|_| ContractError::SwapOverflowError {})?,
        rate,
    )?
    .into())
}

/// [helpers::compute_swap] on underlying values. `rates` is `[offer, ask]`. Every result is in
/// units of the ask token and rounds in favour of the pool.
#[allow(clippy::too_many_arguments)]
pub fn compute_swap(
    offer_pool: Uint128,
    ask_pool: Uint128,
    offer_amount: Uint128,
    pool_fees: PoolFee,
    pair_type: &PairType,
    offer_decimal: u8,
    ask_decimal: u8,
    [offer_rate, ask_rate]: [Decimal; 2],
) -> Result<SwapComputation, ContractError> {
    let rated = offer_rate != Decimal::one() || ask_rate != Decimal::one();
    let mut swap = helpers::compute_swap(
        to_value(offer_pool, offer_rate)?,
        to_value(ask_pool, ask_rate)?,
        to_value(offer_amount, offer_rate)?,
        pool_fees,
        pair_type,
        offer_decimal,
        ask_decimal,
    )?;
    if rated {
        // The curve is solved to within one unit, so keep that unit in the pool.
        swap.return_amount =
            from_value(swap.return_amount.saturating_sub(Uint128::one()), ask_rate)?;
        for amount in [
            &mut swap.spread_amount,
            &mut swap.swap_fee_amount,
            &mut swap.protocol_fee_amount,
            &mut swap.burn_fee_amount,
        ] {
            *amount = from_value(*amount, ask_rate)?;
        }
        #[cfg(feature = "osmosis")]
        {
            swap.osmosis_fee_amount = from_value(swap.osmosis_fee_amount, ask_rate)?;
        }
    }
    Ok(swap)
}
