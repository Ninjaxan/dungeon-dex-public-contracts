// Regression tests for the 2026-12 security audit fixes.
#[cfg(not(feature = "osmosis"))]
use cosmwasm_std::testing::{mock_env, mock_info};
#[cfg(not(feature = "osmosis"))]
use cosmwasm_std::{coin, Decimal, Uint128};
#[cfg(not(feature = "osmosis"))]
use white_whale_std::fee::Fee;
#[cfg(not(feature = "osmosis"))]
use white_whale_std::pool_network::asset::AssetInfo;
#[cfg(not(feature = "osmosis"))]
use white_whale_std::pool_network::mock_querier::mock_dependencies;
#[cfg(not(feature = "osmosis"))]
use white_whale_std::pool_network::trio::{ExecuteMsg, FeatureToggle, InstantiateMsg, PoolFee};

#[cfg(not(feature = "osmosis"))]
use crate::contract::{execute, instantiate};
#[cfg(not(feature = "osmosis"))]
use crate::error::ContractError;
#[cfg(not(feature = "osmosis"))]
use crate::state::{get_fees_for_asset, store_fee, COLLECTED_PROTOCOL_FEES};

#[cfg(not(feature = "osmosis"))]
fn instantiate_msg(asset_decimals: [u8; 3]) -> InstantiateMsg {
    InstantiateMsg {
        asset_infos: [
            AssetInfo::NativeToken {
                denom: "uusd".to_string(),
            },
            AssetInfo::Token {
                contract_addr: "asset0000".to_string(),
            },
            AssetInfo::Token {
                contract_addr: "asset0001".to_string(),
            },
        ],
        token_code_id: 10u64,
        asset_decimals,
        pool_fees: PoolFee {
            protocol_fee: Fee {
                share: Decimal::percent(1u64),
            },
            swap_fee: Fee {
                share: Decimal::percent(1u64),
            },
            burn_fee: Fee {
                share: Decimal::zero(),
            },
        },
        fee_collector_addr: "collector".to_string(),
        amp_factor: 1000,
        token_factory_lp: false,
    }
}

#[cfg(not(feature = "osmosis"))]
fn deps_with_tokens() -> cosmwasm_std::OwnedDeps<
    cosmwasm_std::MemoryStorage,
    cosmwasm_std::testing::MockApi,
    white_whale_std::pool_network::mock_querier::WasmMockQuerier,
> {
    let mut deps = mock_dependencies(&[]);
    deps.querier.with_token_balances(&[
        (
            &"asset0000".to_string(),
            &[(&"addr0000".to_string(), &Uint128::new(1))],
        ),
        (
            &"asset0001".to_string(),
            &[(&"addr0000".to_string(), &Uint128::new(1))],
        ),
    ]);
    deps
}

#[cfg(not(feature = "osmosis"))]
#[test]
fn instantiate_rejects_mismatched_decimals() {
    let mut deps = mock_dependencies(&[]);
    let err = instantiate(
        deps.as_mut(),
        mock_env(),
        mock_info("addr0000", &[]),
        instantiate_msg([6u8, 18u8, 6u8]),
    )
    .unwrap_err();
    assert_eq!(err, ContractError::AssetDecimalsMismatch {});
}

#[cfg(not(feature = "osmosis"))]
#[test]
fn collect_protocol_fees_keeps_sub_threshold_balances() {
    let mut deps = deps_with_tokens();
    instantiate(
        deps.as_mut(),
        mock_env(),
        mock_info("addr0000", &[]),
        instantiate_msg([6u8, 6u8, 6u8]),
    )
    .unwrap();

    store_fee(
        deps.as_mut().storage,
        Uint128::new(500),
        "uusd".to_string(),
        COLLECTED_PROTOCOL_FEES,
    )
    .unwrap();
    store_fee(
        deps.as_mut().storage,
        Uint128::new(5_000),
        "asset0000".to_string(),
        COLLECTED_PROTOCOL_FEES,
    )
    .unwrap();

    let res = execute(
        deps.as_mut(),
        mock_env(),
        mock_info("anyone", &[]),
        ExecuteMsg::CollectProtocolFees {},
    )
    .unwrap();
    assert_eq!(res.messages.len(), 1);

    let native = get_fees_for_asset(
        deps.as_ref().storage,
        "uusd".to_string(),
        COLLECTED_PROTOCOL_FEES,
    )
    .unwrap();
    assert_eq!(native.amount, Uint128::new(500));
    let token = get_fees_for_asset(
        deps.as_ref().storage,
        "asset0000".to_string(),
        COLLECTED_PROTOCOL_FEES,
    )
    .unwrap();
    assert_eq!(token.amount, Uint128::zero());
}

#[cfg(not(feature = "osmosis"))]
#[test]
fn native_withdrawal_respects_withdrawal_pause() {
    let mut deps = deps_with_tokens();
    instantiate(
        deps.as_mut(),
        mock_env(),
        mock_info("addr0000", &[]),
        instantiate_msg([6u8, 6u8, 6u8]),
    )
    .unwrap();

    execute(
        deps.as_mut(),
        mock_env(),
        mock_info("addr0000", &[]),
        ExecuteMsg::UpdateConfig {
            owner: None,
            fee_collector_addr: None,
            pool_fees: None,
            feature_toggle: Some(FeatureToggle {
                withdrawals_enabled: false,
                deposits_enabled: true,
                swaps_enabled: true,
            }),
            amp_factor: None,
        },
    )
    .unwrap();

    let err = execute(
        deps.as_mut(),
        mock_env(),
        mock_info("addr0000", &[coin(100, "factory/lp")]),
        ExecuteMsg::WithdrawLiquidity {},
    )
    .unwrap_err();
    assert_eq!(
        err,
        ContractError::OperationDisabled("withdraw_liquidity".to_string())
    );
}

#[cfg(feature = "osmosis")]
#[test]
fn osmosis_swap_withholds_burn_fee() {
    use crate::helpers::compute_swap;
    use crate::stableswap_math::curve::StableSwap;
    use cosmwasm_std::{Decimal, Uint128};
    use white_whale_std::fee::Fee;
    use white_whale_std::pool_network::trio::PoolFee;

    let fee = |p| Fee {
        share: Decimal::percent(p),
    };
    let pool_fees = PoolFee {
        protocol_fee: fee(1),
        swap_fee: fee(1),
        burn_fee: fee(5),
        osmosis_fee: fee(1),
    };
    let invariant = StableSwap::new(100, 100, 0, 0, 0);
    let pool = Uint128::new(1_000_000_000);
    let offer = Uint128::new(1_000_000);
    let gross = invariant
        .swap_to(offer, pool, pool, pool)
        .unwrap()
        .amount_swapped;

    let res = compute_swap(pool, pool, pool, offer, pool_fees, invariant).unwrap();
    assert!(!res.burn_fee_amount.is_zero());
    assert_eq!(
        res.return_amount,
        gross
            - res.swap_fee_amount
            - res.protocol_fee_amount
            - res.burn_fee_amount
            - res.osmosis_fee_amount
    );
}
