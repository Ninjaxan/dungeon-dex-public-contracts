// Regression tests for the 2026-12 security audit fixes.
#![cfg(not(feature = "osmosis"))]

use cosmwasm_std::testing::{mock_env, mock_info};
use cosmwasm_std::{coin, Decimal, Uint128};
use white_whale_std::fee::Fee;
use white_whale_std::pool_network::asset::{AssetInfo, PairType};
use white_whale_std::pool_network::mock_querier::mock_dependencies;
use white_whale_std::pool_network::pair::{ExecuteMsg, FeatureToggle, InstantiateMsg, PoolFee};

use crate::contract::{execute, instantiate};
use crate::error::ContractError;
use crate::state::{get_fees_for_asset, store_fee, COLLECTED_PROTOCOL_FEES};

fn setup() -> cosmwasm_std::OwnedDeps<
    cosmwasm_std::MemoryStorage,
    cosmwasm_std::testing::MockApi,
    white_whale_std::pool_network::mock_querier::WasmMockQuerier,
> {
    let mut deps = mock_dependencies(&[]);
    deps.querier.with_token_balances(&[(
        &"asset0000".to_string(),
        &[(&"addr0000".to_string(), &Uint128::new(1))],
    )]);
    instantiate(
        deps.as_mut(),
        mock_env(),
        mock_info("addr0000", &[]),
        InstantiateMsg {
            asset_infos: [
                AssetInfo::NativeToken {
                    denom: "uusd".to_string(),
                },
                AssetInfo::Token {
                    contract_addr: "asset0000".to_string(),
                },
            ],
            token_code_id: 10u64,
            asset_decimals: [6u8, 8u8],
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
            pair_type: PairType::ConstantProduct,
            token_factory_lp: false,
        },
    )
    .unwrap();
    deps
}

#[test]
fn collect_protocol_fees_keeps_sub_threshold_balances() {
    let mut deps = setup();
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

#[test]
fn native_withdrawal_respects_withdrawal_pause() {
    let mut deps = setup();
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
