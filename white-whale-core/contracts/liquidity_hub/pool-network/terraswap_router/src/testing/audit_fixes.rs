// Regression tests for the 2026-12 security audit fixes.
use cosmwasm_std::testing::{mock_env, mock_info, MOCK_CONTRACT_ADDR};
use cosmwasm_std::{
    coin, to_json_binary, Addr, ContractInfoResponse, ContractResult, CosmosMsg, Coin, SubMsg,
    SystemResult, Uint128, WasmMsg, WasmQuery,
};
use cw20::{Cw20ExecuteMsg, Cw20ReceiveMsg};
use white_whale_std::pool_network;
use white_whale_std::pool_network::asset::{AssetInfo, PairInfo, PairType};
use white_whale_std::pool_network::mock_querier::mock_dependencies;
use white_whale_std::pool_network::router::{Cw20HookMsg, ExecuteMsg, InstantiateMsg, SwapOperation};

use crate::contract::{execute, instantiate};
use crate::error::ContractError;
use crate::helpers::assert_admin;

fn native(denom: &str) -> AssetInfo {
    AssetInfo::NativeToken {
        denom: denom.to_string(),
    }
}

fn token(addr: &str) -> AssetInfo {
    AssetInfo::Token {
        contract_addr: addr.to_string(),
    }
}

fn op(offer: AssetInfo, ask: AssetInfo) -> SwapOperation {
    SwapOperation::TerraSwap {
        offer_asset_info: offer,
        ask_asset_info: ask,
    }
}

#[test]
fn route_registry_requires_an_admin() {
    let mut deps = cosmwasm_std::testing::mock_dependencies();
    deps.querier.update_wasm(|q| match q {
        WasmQuery::ContractInfo { .. } => {
            // a contract without a chain-level admin
            let info = ContractInfoResponse::default();
            SystemResult::Ok(ContractResult::Ok(to_json_binary(&info).unwrap()))
        }
        _ => panic!("unexpected query"),
    });
    let err = assert_admin(deps.as_ref(), &mock_env(), &Addr::unchecked("anyone")).unwrap_err();
    assert!(matches!(err, ContractError::Unauthorized {}));
}

fn setup() -> cosmwasm_std::OwnedDeps<
    cosmwasm_std::MemoryStorage,
    cosmwasm_std::testing::MockApi,
    white_whale_std::pool_network::mock_querier::WasmMockQuerier,
> {
    let mut deps = mock_dependencies(&[]);
    instantiate(
        deps.as_mut(),
        mock_env(),
        mock_info("addr0000", &[]),
        InstantiateMsg {
            terraswap_factory: "terraswapfactory".to_string(),
        },
    )
    .unwrap();
    deps
}

#[test]
fn native_entry_requires_the_offered_coins() {
    let mut deps = setup();
    let msg = ExecuteMsg::ExecuteSwapOperations {
        operations: vec![op(native("uusd"), token("asset0000"))],
        minimum_receive: None,
        to: None,
        max_spread: None,
    };
    // nothing attached: previously the router would swap its whole uusd balance
    let err = execute(deps.as_mut(), mock_env(), mock_info("attacker", &[]), msg.clone())
        .unwrap_err();
    assert!(matches!(err, ContractError::InvalidOfferFunds {}));
    // wrong denom attached
    let err = execute(
        deps.as_mut(),
        mock_env(),
        mock_info("attacker", &[coin(1, "uluna")]),
        msg,
    )
    .unwrap_err();
    assert!(matches!(err, ContractError::InvalidOfferFunds {}));
}

#[test]
fn cw20_hook_must_come_from_the_offered_token() {
    let mut deps = setup();
    let msg = ExecuteMsg::Receive(Cw20ReceiveMsg {
        sender: "attacker".to_string(),
        amount: Uint128::new(1_000_000),
        msg: to_json_binary(&Cw20HookMsg::ExecuteSwapOperations {
            operations: vec![op(token("asset0000"), native("uusd"))],
            minimum_receive: None,
            to: None,
            max_spread: None,
        })
        .unwrap(),
    });
    let err = execute(deps.as_mut(), mock_env(), mock_info("fake_cw20", &[]), msg).unwrap_err();
    assert!(matches!(err, ContractError::InvalidOfferFunds {}));
}

#[test]
fn hops_spend_only_attached_amount_and_per_hop_output() {
    let mut deps = setup();
    let pair = |addr: &str, a: AssetInfo, b: AssetInfo| PairInfo {
        asset_infos: [a, b],
        contract_addr: addr.to_string(),
        liquidity_token: token("lp"),
        asset_decimals: [6u8, 6u8],
        pair_type: PairType::ConstantProduct,
    };
    let p0 = pair("pair0000", native("uusd"), token("asset0000"));
    let p1 = pair("pair0001", token("asset0000"), native("uluna"));
    deps.querier.with_pool_factory(
        &[
            (&"uusdasset0000".to_string(), &p0),
            (&"asset0000uusd".to_string(), &p0),
            (&"asset0000uluna".to_string(), &p1),
            (&"ulunaasset0000".to_string(), &p1),
        ],
        &[("uusd".to_string(), 6u8), ("uluna".to_string(), 6u8)],
    );
    // the router holds stranded funds of both assets that belong to someone else
    deps.querier.with_balance(&[(
        &MOCK_CONTRACT_ADDR.to_string(),
        vec![Coin {
            denom: "uusd".to_string(),
            amount: Uint128::new(5_000_000 + 100),
        }],
    )]);
    deps.querier.with_token_balances(&[(
        &"asset0000".to_string(),
        &[(&MOCK_CONTRACT_ADDR.to_string(), &Uint128::new(7_000_000))],
    )]);

    let ops = vec![
        op(native("uusd"), token("asset0000")),
        op(token("asset0000"), native("uluna")),
    ];
    execute(
        deps.as_mut(),
        mock_env(),
        mock_info("user", &[coin(100, "uusd")]),
        ExecuteMsg::ExecuteSwapOperations {
            operations: ops.clone(),
            minimum_receive: None,
            to: None,
            max_spread: None,
        },
    )
    .unwrap();

    // a nested swap may not start while this one is pending
    let err = execute(
        deps.as_mut(),
        mock_env(),
        mock_info("user", &[coin(100, "uusd")]),
        ExecuteMsg::ExecuteSwapOperations {
            operations: ops.clone(),
            minimum_receive: None,
            to: None,
            max_spread: None,
        },
    )
    .unwrap_err();
    assert!(matches!(err, ContractError::SwapInProgress {}));

    // hop 1 spends exactly the 100 uusd attached
    let res = execute(
        deps.as_mut(),
        mock_env(),
        mock_info(MOCK_CONTRACT_ADDR, &[]),
        ExecuteMsg::ExecuteSwapOperation {
            operation: ops[0].clone(),
            to: None,
            max_spread: None,
        },
    )
    .unwrap();
    match &res.messages[0].msg {
        CosmosMsg::Wasm(WasmMsg::Execute { funds, .. }) => {
            assert_eq!(funds, &vec![coin(100, "uusd")])
        }
        m => panic!("unexpected {m:?}"),
    }

    // the pair returns 90 asset0000 to the router; hop 2 spends only those 90
    deps.querier.with_token_balances(&[(
        &"asset0000".to_string(),
        &[(&MOCK_CONTRACT_ADDR.to_string(), &Uint128::new(7_000_090))],
    )]);
    let res = execute(
        deps.as_mut(),
        mock_env(),
        mock_info(MOCK_CONTRACT_ADDR, &[]),
        ExecuteMsg::ExecuteSwapOperation {
            operation: ops[1].clone(),
            to: Some("user".to_string()),
            max_spread: None,
        },
    )
    .unwrap();
    assert_eq!(
        res.messages,
        vec![SubMsg::new(CosmosMsg::Wasm(WasmMsg::Execute {
            contract_addr: "asset0000".to_string(),
            funds: vec![],
            msg: to_json_binary(&Cw20ExecuteMsg::Send {
                contract: "pair0001".to_string(),
                amount: Uint128::new(90),
                msg: to_json_binary(&pool_network::pair::Cw20HookMsg::Swap {
                    belief_price: None,
                    max_spread: None,
                    to: Some("user".to_string()),
                })
                .unwrap(),
            })
            .unwrap(),
        }))]
    );

    // the swap context is gone once the last hop ran
    assert!(!crate::state::PENDING_HOP.exists(deps.as_ref().storage));
}
