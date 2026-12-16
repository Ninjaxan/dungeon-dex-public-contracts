use std::ops::Mul;

use cosmwasm_schema::cw_serde;
#[cfg(any(feature = "osmosis_token_factory", feature = "injective"))]
use cosmwasm_std::CosmosMsg;
use cosmwasm_std::{
    to_json_binary, Decimal, Decimal256, DepsMut, Env, ReplyOn, Response, StdError, StdResult,
    Storage, SubMsg, Uint128, Uint256, Uint512, WasmMsg,
};
use cw20::MinterResponse;
use cw_storage_plus::Item;

use dungeon_dex_std::pool_network::asset::{Asset, AssetInfo, AssetInfoRaw, PairType};
#[cfg(feature = "injective")]
use dungeon_dex_std::pool_network::denom_injective::MsgCreateDenom;
#[cfg(feature = "osmosis_token_factory")]
use dungeon_dex_std::pool_network::denom_osmosis::MsgCreateDenom;
use dungeon_dex_std::pool_network::pair::{InstantiateMsg, PoolFee};
use dungeon_dex_std::pool_network::token::InstantiateMsg as TokenInstantiateMsg;

use crate::contract::INSTANTIATE_REPLY_ID;
use crate::error::ContractError;
use crate::math::Decimal256Helper;
use crate::state::{LP_SYMBOL, PAIR_INFO};

/// The amount of iterations to perform when calculating the Newton-Raphson approximation.
const NEWTON_ITERATIONS: u64 = 32;

// the number of pools in the pair
const N_COINS: Uint256 = Uint256::from_u128(2);

fn calculate_stableswap_d(
    offer_pool: Decimal256,
    ask_pool: Decimal256,
    amp: &u64,
    precision: u8,
) -> Result<Decimal256, ContractError> {
    let n_coins = Decimal256::from_ratio(N_COINS, Uint256::from_u128(1));

    let sum_pools = offer_pool.checked_add(ask_pool)?;
    if sum_pools.is_zero() {
        // there was nothing to swap, return `0`.
        return Ok(Decimal256::zero());
    }

    // ann = amp * n_coins
    let ann = Decimal256::from_ratio(Uint256::from_u128((*amp).into()).checked_mul(N_COINS)?, 1u8);

    // perform Newton-Raphson method
    let mut current_d = sum_pools;
    for _ in 0..NEWTON_ITERATIONS {
        // multiply each pool by the number of coins
        // and multiply together
        let new_d = [offer_pool, ask_pool]
            .into_iter()
            .try_fold::<_, _, Result<_, ContractError>>(current_d, |acc, pool| {
                let mul_pools = pool.checked_mul(n_coins)?;
                acc.checked_multiply_ratio(current_d, mul_pools)
            })?;

        let old_d = current_d;
        // current_d = ((ann * sum_pools + new_d * n_coins) * current_d) / ((ann - 1) * current_d + (n_coins + 1) * new_d)
        current_d = (ann
            .checked_mul(sum_pools)?
            .checked_add(new_d.checked_mul(n_coins)?)?
            .checked_mul(current_d)?)
        .checked_div(
            (ann.checked_sub(Decimal256::one())?
                .checked_mul(current_d)?
                .checked_add(n_coins.checked_add(Decimal256::one())?.checked_mul(new_d)?))?,
        )?;

        if current_d >= old_d {
            if current_d.checked_sub(old_d)? <= Decimal256::decimal_with_precision(1u8, precision)?
            {
                // success
                return Ok(current_d);
            }
        } else if old_d.checked_sub(current_d)?
            <= Decimal256::decimal_with_precision(1u8, precision)?
        {
            // success
            return Ok(current_d);
        }
    }

    // completed iterations
    // but we never approximated correctly
    Err(ContractError::ConvergeError {})
}

/// Determines the direction of `offer_pool` -> `ask_pool`.
///
/// In a `ReverseSimulate`, we subtract the `offer_pool` from `offer_amount` to get the pool sum.
///
/// In a `Simulate`, we add the two.
pub enum StableSwapDirection {
    Simulate,
    ReverseSimulate,
}

/// Computes the Stable Swap invariant (D).
///
/// The invariant is defined as follows:
///
/// ```text
/// A * sum(x_i) * n**n + D = A * D * n**n + D**(n+1) / (n**n * prod(x_i))
/// ```
///
/// # Arguments
///
/// - `amount_a` - The amount of token A owned by the LP pool. (i.e. token A reserves)
/// - `amount_b` - The amount of token B owned by the LP pool. (i.e. token B reserves)
///
///
/// Returns `None` instead of panicking on arithmetic overflow, division by zero or `amp_factor == 0`.
pub fn compute_d(amp_factor: &u64, amount_a: Uint128, amount_b: Uint128) -> Option<Uint512> {
    let sum_x = amount_a.checked_add(amount_b).ok()?; // sum(x_i), a.k.a S

    // a and b
    let n_coins = Uint128::new(2);

    if sum_x == Uint128::zero() {
        Some(Uint512::zero())
    } else {
        let amount_a_times_coins = amount_a.checked_mul(n_coins).ok()?;
        let amount_b_times_coins = amount_b.checked_mul(n_coins).ok()?;

        // Newton's method to approximate D
        let mut d_prev: Uint512;
        let mut d: Uint512 = sum_x.into();
        for _ in 0..256 {
            let mut d_prod = d;
            d_prod = d_prod
                .checked_mul(d)
                .ok()?
                .checked_div(amount_a_times_coins.into())
                .ok()?;
            d_prod = d_prod
                .checked_mul(d)
                .ok()?
                .checked_div(amount_b_times_coins.into())
                .ok()?;
            d_prev = d;
            d = compute_next_d(amp_factor, d, d_prod, sum_x, n_coins)?;
            // Equality with the precision of 1
            if d > d_prev {
                if d.checked_sub(d_prev).ok()? <= Uint512::one() {
                    break;
                }
            } else if d_prev.checked_sub(d).ok()? <= Uint512::one() {
                break;
            }
        }

        Some(d)
    }
}

fn compute_next_d(
    amp_factor: &u64,
    d_init: Uint512,
    d_prod: Uint512,
    sum_x: Uint128,
    n_coins: Uint128,
) -> Option<Uint512> {
    let ann = amp_factor.checked_mul(u64::try_from(n_coins.u128()).ok()?)?;
    let leverage = Uint512::from(sum_x).checked_mul(ann.into()).ok()?;
    // d = (ann * sum_x + d_prod * n_coins) * d / ((ann - 1) * d + (n_coins + 1) * d_prod)
    let numerator = d_init
        .checked_mul(
            d_prod
                .checked_mul(n_coins.into())
                .ok()?
                .checked_add(leverage)
                .ok()?,
        )
        .ok()?;
    let denominator = d_init
        .checked_mul(ann.checked_sub(1)?.into())
        .ok()?
        .checked_add(
            d_prod
                .checked_mul((n_coins.checked_add(1u128.into()).ok()?).into())
                .ok()?,
        )
        .ok()?;
    numerator.checked_div(denominator).ok()
}

/// Calculates the new pool amount given the current pools and swap size.
pub fn calculate_stableswap_y(
    offer_pool: Decimal256,
    ask_pool: Decimal256,
    offer_amount: Decimal256,
    amp: &u64,
    ask_precision: u8,
    direction: StableSwapDirection,
) -> Result<Uint128, ContractError> {
    let ann = Uint256::from_u128((*amp).into()).checked_mul(N_COINS)?;

    let d = calculate_stableswap_d(offer_pool, ask_pool, amp, ask_precision)?
        .to_uint256_with_precision(u32::from(ask_precision))?;

    let pool_sum = match direction {
        StableSwapDirection::Simulate => offer_pool.checked_add(offer_amount)?,
        StableSwapDirection::ReverseSimulate => ask_pool.checked_sub(offer_amount)?,
    }
    .to_uint256_with_precision(u32::from(ask_precision))?;

    let c = d
        .checked_multiply_ratio(d, pool_sum.checked_mul(N_COINS)?)?
        .checked_multiply_ratio(d, ann.checked_mul(N_COINS)?)?;

    let b = pool_sum.checked_add(d.checked_div(ann)?)?;

    // attempt to converge solution using Newton-Raphson method
    let mut y = d;
    for _ in 0..NEWTON_ITERATIONS {
        let previous_y = y;
        // y = (y^2 + c) / (2y + b - d)
        y = y
            .checked_mul(y)?
            .checked_add(c)?
            .checked_div(y.checked_add(y)?.checked_add(b)?.checked_sub(d)?)?;

        if y >= previous_y {
            if y.checked_sub(previous_y)? <= Uint256::one() {
                return y
                    .try_into()
                    .map_err(|_| ContractError::SwapOverflowError {});
            }
        } else if y < previous_y && previous_y.checked_sub(y)? <= Uint256::one() {
            return y
                .try_into()
                .map_err(|_| ContractError::SwapOverflowError {});
        }
    }

    Err(ContractError::ConvergeError {})
}

/// Computes the amount of pool tokens to mint after a StableSwap deposit, charging a
/// Curve-style imbalance fee.
///
/// For `n = 2` coins:
/// - `D0 = D(old balances)`, `D1 = D(old balances + deposits)`
/// - `ideal_i = old_i * D1 / D0` (the balances of a perfectly proportional deposit)
/// - `fee_i = fee_rate * n / (4 * (n - 1)) * |new_i - ideal_i| = fee_rate / 2 * |new_i - ideal_i|`
///   (rounded up, in favour of the pool)
/// - `D2 = D(new_i - fee_i)`
/// - `minted = pool_token_supply * (D2 - D0) / D0`
///
/// The fees are not removed from the pool, they only reduce the LP minted to the depositor, so
/// they accrue to the existing LPs. A balanced deposit pays (almost) no fee, while a single-sided
/// deposit pays roughly the swap fee on the part that is implicitly swapped.
///
/// Returns `None` on any arithmetic failure or if the deposit does not increase the invariant.
pub fn compute_lp_mint_amount_for_stableswap_deposit(
    amp_factor: &u64,
    deposit_amount_a: Uint128,
    deposit_amount_b: Uint128,
    swap_amount_a: Uint128,
    swap_amount_b: Uint128,
    pool_token_supply: Uint128,
    fee_rate: Decimal,
) -> Option<Uint128> {
    let old_balances = [swap_amount_a, swap_amount_b];
    let new_balances = [
        swap_amount_a.checked_add(deposit_amount_a).ok()?,
        swap_amount_b.checked_add(deposit_amount_b).ok()?,
    ];

    // Initial invariant
    let d_0 = compute_d(amp_factor, old_balances[0], old_balances[1])?;
    if d_0.is_zero() {
        return None;
    }
    // Invariant after change
    let d_1 = compute_d(amp_factor, new_balances[0], new_balances[1])?;
    if d_1 <= d_0 {
        return None;
    }

    // fee_rate * n / (4 * (n - 1)), with n = 2 => fee_rate / 2
    let fee_numerator = Uint512::from(fee_rate.atomics());
    let fee_denominator = Uint512::from(Decimal::one().atomics())
        .checked_mul(Uint512::from(2u8))
        .ok()?;

    let mut adjusted_balances = [Uint128::zero(); 2];
    for i in 0..2 {
        let new_balance = Uint512::from(new_balances[i]);
        let ideal_balance = Uint512::from(old_balances[i])
            .checked_mul(d_1)
            .ok()?
            .checked_div(d_0)
            .ok()?;
        let difference = if ideal_balance > new_balance {
            ideal_balance.checked_sub(new_balance).ok()?
        } else {
            new_balance.checked_sub(ideal_balance).ok()?
        };
        // ceil(difference * fee_numerator / fee_denominator)
        let fee = difference
            .checked_mul(fee_numerator)
            .ok()?
            .checked_add(fee_denominator.checked_sub(Uint512::one()).ok()?)
            .ok()?
            .checked_div(fee_denominator)
            .ok()?;
        adjusted_balances[i] = Uint128::try_from(new_balance.checked_sub(fee).ok()?).ok()?;
    }

    // Invariant after change, net of the imbalance fees
    let d_2 = compute_d(amp_factor, adjusted_balances[0], adjusted_balances[1])?;
    if d_2 <= d_0 {
        return None;
    }

    let amount = Uint512::from(pool_token_supply)
        .checked_mul(d_2.checked_sub(d_0).ok()?)
        .ok()?
        .checked_div(d_0)
        .ok()?;
    Uint128::try_from(amount).ok()
}

pub fn compute_swap(
    offer_pool: Uint128,
    ask_pool: Uint128,
    offer_amount: Uint128,
    pool_fees: PoolFee,
    swap_type: &PairType,
    offer_precision: u8,
    ask_precision: u8,
) -> Result<SwapComputation, ContractError> {
    let offer_pool: Uint256 = offer_pool.into();
    let ask_pool: Uint256 = ask_pool.into();
    let offer_amount: Uint256 = offer_amount.into();

    match swap_type {
        PairType::ConstantProduct => {
            // offer => ask
            // ask_amount = (ask_pool * offer_amount / (offer_pool + offer_amount)) - swap_fee - protocol_fee - burn_fee
            let return_amount: Uint256 = Uint256::one()
                * Decimal256::from_ratio(ask_pool.mul(offer_amount), offer_pool + offer_amount);

            // calculate spread, swap and protocol fees
            let exchange_rate = Decimal256::from_ratio(ask_pool, offer_pool);
            let spread_amount: Uint256 = (offer_amount * exchange_rate) - return_amount;
            let swap_fee_amount: Uint256 = pool_fees.swap_fee.compute(return_amount);
            let protocol_fee_amount: Uint256 = pool_fees.protocol_fee.compute(return_amount);
            let burn_fee_amount: Uint256 = pool_fees.burn_fee.compute(return_amount);

            // swap and protocol fee will be absorbed by the pool. Burn fee amount will be burned on a subsequent msg.
            #[cfg(not(feature = "osmosis"))]
            {
                let return_amount: Uint256 =
                    return_amount - swap_fee_amount - protocol_fee_amount - burn_fee_amount;

                Ok(SwapComputation {
                    return_amount: return_amount
                        .try_into()
                        .map_err(|_| ContractError::SwapOverflowError {})?,
                    spread_amount: spread_amount
                        .try_into()
                        .map_err(|_| ContractError::SwapOverflowError {})?,
                    swap_fee_amount: swap_fee_amount
                        .try_into()
                        .map_err(|_| ContractError::SwapOverflowError {})?,
                    protocol_fee_amount: protocol_fee_amount
                        .try_into()
                        .map_err(|_| ContractError::SwapOverflowError {})?,
                    burn_fee_amount: burn_fee_amount
                        .try_into()
                        .map_err(|_| ContractError::SwapOverflowError {})?,
                })
            }

            #[cfg(feature = "osmosis")]
            {
                let osmosis_fee_amount: Uint256 = pool_fees.osmosis_fee.compute(return_amount);

                let return_amount: Uint256 = return_amount
                    - swap_fee_amount
                    - protocol_fee_amount
                    - burn_fee_amount
                    - osmosis_fee_amount;

                Ok(SwapComputation {
                    return_amount: return_amount
                        .try_into()
                        .map_err(|_| ContractError::SwapOverflowError {})?,
                    spread_amount: spread_amount
                        .try_into()
                        .map_err(|_| ContractError::SwapOverflowError {})?,
                    swap_fee_amount: swap_fee_amount
                        .try_into()
                        .map_err(|_| ContractError::SwapOverflowError {})?,
                    protocol_fee_amount: protocol_fee_amount
                        .try_into()
                        .map_err(|_| ContractError::SwapOverflowError {})?,
                    burn_fee_amount: burn_fee_amount
                        .try_into()
                        .map_err(|_| ContractError::SwapOverflowError {})?,
                    osmosis_fee_amount: osmosis_fee_amount
                        .try_into()
                        .map_err(|_| ContractError::SwapOverflowError {})?,
                })
            }
        }
        PairType::StableSwap { amp } => {
            let offer_pool = Decimal256::decimal_with_precision(offer_pool, offer_precision)?;
            let ask_pool = Decimal256::decimal_with_precision(ask_pool, ask_precision)?;
            let offer_amount = Decimal256::decimal_with_precision(offer_amount, offer_precision)?;

            let new_pool = calculate_stableswap_y(
                offer_pool,
                ask_pool,
                offer_amount,
                amp,
                ask_precision,
                StableSwapDirection::Simulate,
            )?;

            let return_amount = ask_pool
                .to_uint256_with_precision(u32::from(ask_precision))?
                .checked_sub(Uint256::from_uint128(new_pool))?;

            // the spread is the loss from 1:1 conversion
            // thus is it the offer_amount - return_amount
            let spread_amount = offer_amount
                .to_uint256_with_precision(u32::from(ask_precision))?
                .saturating_sub(return_amount);

            // subtract fees from return_amount
            let swap_fee_amount: Uint256 = pool_fees.swap_fee.compute(return_amount);
            let protocol_fee_amount: Uint256 = pool_fees.protocol_fee.compute(return_amount);
            let burn_fee_amount: Uint256 = pool_fees.burn_fee.compute(return_amount);

            #[cfg(not(feature = "osmosis"))]
            {
                let return_amount = return_amount
                    .checked_sub(swap_fee_amount)?
                    .checked_sub(protocol_fee_amount)?
                    .checked_sub(burn_fee_amount)?;

                Ok(SwapComputation {
                    return_amount: return_amount
                        .try_into()
                        .map_err(|_| ContractError::SwapOverflowError {})?,
                    spread_amount: spread_amount
                        .try_into()
                        .map_err(|_| ContractError::SwapOverflowError {})?,
                    swap_fee_amount: swap_fee_amount
                        .try_into()
                        .map_err(|_| ContractError::SwapOverflowError {})?,
                    protocol_fee_amount: protocol_fee_amount
                        .try_into()
                        .map_err(|_| ContractError::SwapOverflowError {})?,
                    burn_fee_amount: burn_fee_amount
                        .try_into()
                        .map_err(|_| ContractError::SwapOverflowError {})?,
                })
            }

            #[cfg(feature = "osmosis")]
            {
                let osmosis_fee_amount: Uint256 = pool_fees.osmosis_fee.compute(return_amount);

                let return_amount = return_amount
                    .checked_sub(swap_fee_amount)?
                    .checked_sub(protocol_fee_amount)?
                    .checked_sub(burn_fee_amount)?
                    .checked_sub(osmosis_fee_amount)?;

                Ok(SwapComputation {
                    return_amount: return_amount
                        .try_into()
                        .map_err(|_| ContractError::SwapOverflowError {})?,
                    spread_amount: spread_amount
                        .try_into()
                        .map_err(|_| ContractError::SwapOverflowError {})?,
                    swap_fee_amount: swap_fee_amount
                        .try_into()
                        .map_err(|_| ContractError::SwapOverflowError {})?,
                    protocol_fee_amount: protocol_fee_amount
                        .try_into()
                        .map_err(|_| ContractError::SwapOverflowError {})?,
                    burn_fee_amount: burn_fee_amount
                        .try_into()
                        .map_err(|_| ContractError::SwapOverflowError {})?,
                    osmosis_fee_amount: osmosis_fee_amount
                        .try_into()
                        .map_err(|_| ContractError::SwapOverflowError {})?,
                })
            }
        }
    }
}

/// Represents the swap computation values
#[cw_serde]
pub struct SwapComputation {
    pub return_amount: Uint128,
    pub spread_amount: Uint128,
    pub swap_fee_amount: Uint128,
    pub protocol_fee_amount: Uint128,
    pub burn_fee_amount: Uint128,
    #[cfg(feature = "osmosis")]
    pub osmosis_fee_amount: Uint128,
}

pub fn compute_offer_amount(
    offer_pool: Uint128,
    ask_pool: Uint128,
    ask_amount: Uint128,
    pool_fees: PoolFee,
) -> StdResult<OfferAmountComputation> {
    let offer_pool: Uint256 = offer_pool.into();
    let ask_pool: Uint256 = ask_pool.into();
    let ask_amount: Uint256 = ask_amount.into();

    // ask => offer
    // offer_amount = cp / (ask_pool - ask_amount / (1 - fees)) - offer_pool
    let fees = {
        let base_fees = pool_fees.swap_fee.to_decimal_256()
            + pool_fees.protocol_fee.to_decimal_256()
            + pool_fees.burn_fee.to_decimal_256();

        #[cfg(feature = "osmosis")]
        {
            base_fees + pool_fees.osmosis_fee.to_decimal_256()
        }

        #[cfg(not(feature = "osmosis"))]
        {
            base_fees
        }
    };

    let one_minus_commission = Decimal256::one() - fees;
    let inv_one_minus_commission = Decimal256::one() / one_minus_commission;

    let cp: Uint256 = offer_pool * ask_pool;
    let offer_amount: Uint256 = Uint256::one()
        .multiply_ratio(cp, ask_pool - ask_amount * inv_one_minus_commission)
        - offer_pool;

    let before_commission_deduction: Uint256 = ask_amount * inv_one_minus_commission;
    let before_spread_deduction: Uint256 =
        offer_amount * Decimal256::from_ratio(ask_pool, offer_pool);

    let spread_amount = before_spread_deduction.saturating_sub(before_commission_deduction);

    let swap_fee_amount: Uint256 = pool_fees.swap_fee.compute(before_commission_deduction);
    let protocol_fee_amount: Uint256 = pool_fees.protocol_fee.compute(before_commission_deduction);
    let burn_fee_amount: Uint256 = pool_fees.burn_fee.compute(before_commission_deduction);

    #[cfg(not(feature = "osmosis"))]
    {
        Ok(OfferAmountComputation {
            offer_amount: offer_amount.try_into()?,
            spread_amount: spread_amount.try_into()?,
            swap_fee_amount: swap_fee_amount.try_into()?,
            protocol_fee_amount: protocol_fee_amount.try_into()?,
            burn_fee_amount: burn_fee_amount.try_into()?,
        })
    }

    #[cfg(feature = "osmosis")]
    {
        let osmosis_fee_amount: Uint256 =
            pool_fees.osmosis_fee.compute(before_commission_deduction);

        Ok(OfferAmountComputation {
            offer_amount: offer_amount.try_into()?,
            spread_amount: spread_amount.try_into()?,
            swap_fee_amount: swap_fee_amount.try_into()?,
            protocol_fee_amount: protocol_fee_amount.try_into()?,
            burn_fee_amount: burn_fee_amount.try_into()?,
            osmosis_fee_amount: osmosis_fee_amount.try_into()?,
        })
    }
}

/// Represents the offer amount computation values
#[cw_serde]
pub struct OfferAmountComputation {
    pub offer_amount: Uint128,
    pub spread_amount: Uint128,
    pub swap_fee_amount: Uint128,
    pub protocol_fee_amount: Uint128,
    pub burn_fee_amount: Uint128,
    #[cfg(feature = "osmosis")]
    pub osmosis_fee_amount: Uint128,
}

pub fn assert_slippage_tolerance(
    slippage_tolerance: &Option<Decimal>,
    deposits: &[Uint128; 2],
    pools: &[Asset; 2],
    pair_type: PairType,
    amount: Uint128,
    pool_token_supply: Uint128,
) -> Result<(), ContractError> {
    if let Some(slippage_tolerance) = *slippage_tolerance {
        let slippage_tolerance: Decimal256 = slippage_tolerance.into();
        if slippage_tolerance > Decimal256::one() {
            return Err(StdError::generic_err("slippage_tolerance cannot bigger than 1").into());
        }

        let one_minus_slippage_tolerance = Decimal256::one() - slippage_tolerance;
        let deposits: [Uint256; 2] = [deposits[0].into(), deposits[1].into()];
        let pools: [Uint256; 2] = [pools[0].amount.into(), pools[1].amount.into()];

        // Ensure each prices are not dropped as much as slippage tolerance rate
        match pair_type {
            PairType::StableSwap { .. } => {
                let pools_total = pools[0].checked_add(pools[1])?;
                let deposits_total = deposits[0].checked_add(deposits[1])?;

                let pool_ratio = Decimal256::from_ratio(pools_total, pool_token_supply);
                let deposit_ratio = Decimal256::from_ratio(deposits_total, amount);

                // the slippage tolerance for the stableswap can't use a simple ratio for calculating
                // slippage when adding liquidity. Due to the math behind the stableswap, the amp factor
                // needs to be in as well, much like when swaps are done
                if pool_ratio * one_minus_slippage_tolerance > deposit_ratio {
                    return Err(ContractError::MaxSlippageAssertion {});
                }
            }
            PairType::ConstantProduct => {
                if Decimal256::from_ratio(deposits[0], deposits[1]) * one_minus_slippage_tolerance
                    > Decimal256::from_ratio(pools[0], pools[1])
                    || Decimal256::from_ratio(deposits[1], deposits[0])
                        * one_minus_slippage_tolerance
                        > Decimal256::from_ratio(pools[1], pools[0])
                {
                    return Err(ContractError::MaxSlippageAssertion {});
                }
            }
        }
    }

    Ok(())
}

/// Gets the protocol fee amount for the given asset_id
pub fn get_protocol_fee_for_asset(
    collected_protocol_fees: Vec<Asset>,
    asset_id: String,
) -> Uint128 {
    let protocol_fee_asset = collected_protocol_fees
        .iter()
        .find(|&protocol_fee_asset| protocol_fee_asset.clone().get_id() == asset_id.clone())
        .cloned();

    // get the protocol fee for the given pool_asset
    if let Some(protocol_fee_asset) = protocol_fee_asset {
        protocol_fee_asset.amount
    } else {
        Uint128::zero()
    }
}

/// Instantiates fees for a given fee_storage_item
pub fn instantiate_fees(
    storage: &mut dyn Storage,
    asset_info_0: AssetInfo,
    asset_info_1: AssetInfo,
    fee_storage_item: Item<Vec<Asset>>,
) -> StdResult<()> {
    fee_storage_item.save(
        storage,
        &vec![
            Asset {
                info: asset_info_0,
                amount: Uint128::zero(),
            },
            Asset {
                info: asset_info_1,
                amount: Uint128::zero(),
            },
        ],
    )
}

/// Creates a new LP token for this pool
pub fn create_lp_token(
    deps: DepsMut,
    env: &Env,
    msg: &InstantiateMsg,
    lp_token_name: &String,
) -> Result<Response, ContractError> {
    if msg.token_factory_lp {
        // create native LP token
        PAIR_INFO.update(deps.storage, |mut pair_info| -> StdResult<_> {
            let denom = format!("{}/{}/{}", "factory", env.contract.address, LP_SYMBOL);
            pair_info.liquidity_token = AssetInfoRaw::NativeToken { denom };

            Ok(pair_info)
        })?;

        #[cfg(any(feature = "osmosis_token_factory", feature = "injective"))]
        return Ok(
            Response::new().add_message(<MsgCreateDenom as Into<CosmosMsg>>::into(
                MsgCreateDenom {
                    sender: env.contract.address.to_string(),
                    subdenom: LP_SYMBOL.to_string(),
                },
            )),
        );
        #[allow(unreachable_code)]
        Err(ContractError::TokenFactoryNotEnabled {})
    } else {
        Ok(Response::new().add_submessage(SubMsg {
            // Create LP token
            msg: WasmMsg::Instantiate {
                admin: None,
                code_id: msg.token_code_id,
                msg: to_json_binary(&TokenInstantiateMsg {
                    name: lp_token_name.to_owned(),
                    symbol: LP_SYMBOL.to_string(),
                    decimals: 6,
                    initial_balances: vec![],
                    mint: Some(MinterResponse {
                        minter: env.contract.address.to_string(),
                        cap: None,
                    }),
                })?,
                funds: vec![],
                label: lp_token_name.to_owned(),
            }
            .into(),
            gas_limit: None,
            id: INSTANTIATE_REPLY_ID,
            reply_on: ReplyOn::Success,
        }))
    }
}
