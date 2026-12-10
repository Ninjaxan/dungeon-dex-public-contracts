// Test scaffolding. Real multi-hop tests require a mock pool contract
// (cw-multi-test instantiable that responds to PoolExecuteMsg::Swap by
// debiting offer + crediting ask at a configurable rate). That comes in a
// follow-up commit so the first compile pass doesn't get blocked on test
// infrastructure.
//
// What this currently covers: pipeline-validation edge cases that don't
// require a pool to exist (empty operations, too many ops, broken chain,
// wrong input denom, etc.).

use cosmwasm_std::testing::{mock_dependencies, mock_env, mock_info};
use cosmwasm_std::{coins, Uint128};

use crate::contract::{execute, instantiate};
use crate::error::ContractError;
use crate::msg::{ExecuteMsg, InstantiateMsg, SwapOperation};

fn init(max_ops: Option<u32>) -> cosmwasm_std::OwnedDeps<
    cosmwasm_std::MemoryStorage,
    cosmwasm_std::testing::MockApi,
    cosmwasm_std::testing::MockQuerier,
> {
    let mut deps = mock_dependencies();
    let info = mock_info("admin", &[]);
    instantiate(
        deps.as_mut(),
        mock_env(),
        info,
        InstantiateMsg {
            admin: None,
            max_operations: max_ops,
        },
    )
    .unwrap();
    deps
}

#[test]
fn rejects_empty_operations() {
    let mut deps = init(None);
    let info = mock_info("user", &coins(100, "udgn"));
    let err = execute(
        deps.as_mut(),
        mock_env(),
        info,
        ExecuteMsg::ExecuteSwapOperations {
            operations: vec![],
            minimum_receive: None,
            to: None,
            max_spread: None,
        },
    )
    .unwrap_err();
    assert!(matches!(err, ContractError::NoOperations));
}

#[test]
fn rejects_too_many_operations() {
    let mut deps = init(Some(2));
    let info = mock_info("user", &coins(100, "udgn"));
    let ops = vec![
        SwapOperation {
            pool_address: "pool1".into(),
            offer_denom: "udgn".into(),
            ask_denom: "uusdc".into(),
        },
        SwapOperation {
            pool_address: "pool2".into(),
            offer_denom: "uusdc".into(),
            ask_denom: "uatom".into(),
        },
        SwapOperation {
            pool_address: "pool3".into(),
            offer_denom: "uatom".into(),
            ask_denom: "uwbtc".into(),
        },
    ];
    let err = execute(
        deps.as_mut(),
        mock_env(),
        info,
        ExecuteMsg::ExecuteSwapOperations {
            operations: ops,
            minimum_receive: None,
            to: None,
            max_spread: None,
        },
    )
    .unwrap_err();
    assert!(matches!(err, ContractError::TooManyOperations { max: 2 }));
}

#[test]
fn rejects_broken_operation_chain() {
    let mut deps = init(None);
    let info = mock_info("user", &coins(100, "udgn"));
    let ops = vec![
        SwapOperation {
            pool_address: "pool1".into(),
            offer_denom: "udgn".into(),
            ask_denom: "uusdc".into(),
        },
        // ❌ offer_denom doesn't match previous ask_denom
        SwapOperation {
            pool_address: "pool2".into(),
            offer_denom: "uatom".into(),
            ask_denom: "uwbtc".into(),
        },
    ];
    let err = execute(
        deps.as_mut(),
        mock_env(),
        info,
        ExecuteMsg::ExecuteSwapOperations {
            operations: ops,
            minimum_receive: None,
            to: None,
            max_spread: None,
        },
    )
    .unwrap_err();
    assert!(matches!(err, ContractError::OperationChainBroken { idx: 1 }));
}

#[test]
fn rejects_wrong_input_denom() {
    let mut deps = init(None);
    let info = mock_info("user", &coins(100, "uatom"));
    let ops = vec![SwapOperation {
        pool_address: "pool1".into(),
        offer_denom: "udgn".into(),
        ask_denom: "uusdc".into(),
    }];
    let err = execute(
        deps.as_mut(),
        mock_env(),
        info,
        ExecuteMsg::ExecuteSwapOperations {
            operations: ops,
            minimum_receive: None,
            to: None,
            max_spread: None,
        },
    )
    .unwrap_err();
    match err {
        ContractError::InputDenomMismatch { got, expected } => {
            assert_eq!(got, "uatom");
            assert_eq!(expected, "udgn");
        }
        _ => panic!("expected InputDenomMismatch, got {:?}", err),
    }
}

#[test]
fn rejects_multi_coin_input() {
    let mut deps = init(None);
    let info = mock_info(
        "user",
        &[
            cosmwasm_std::Coin {
                denom: "udgn".into(),
                amount: Uint128::new(100),
            },
            cosmwasm_std::Coin {
                denom: "uatom".into(),
                amount: Uint128::new(50),
            },
        ],
    );
    let ops = vec![SwapOperation {
        pool_address: "pool1".into(),
        offer_denom: "udgn".into(),
        ask_denom: "uusdc".into(),
    }];
    let err = execute(
        deps.as_mut(),
        mock_env(),
        info,
        ExecuteMsg::ExecuteSwapOperations {
            operations: ops,
            minimum_receive: None,
            to: None,
            max_spread: None,
        },
    )
    .unwrap_err();
    assert!(matches!(err, ContractError::SingleCoinInputRequired { count: 2 }));
}

#[test]
fn happy_single_hop_dispatches_first_submsg() {
    let mut deps = init(None);
    let info = mock_info("user", &coins(1_000_000, "udgn"));
    let ops = vec![SwapOperation {
        pool_address: "dungeon1pooladdr".into(),
        offer_denom: "udgn".into(),
        ask_denom: "uusdc".into(),
    }];
    let resp = execute(
        deps.as_mut(),
        mock_env(),
        info,
        ExecuteMsg::ExecuteSwapOperations {
            operations: ops,
            minimum_receive: None,
            to: None,
            max_spread: Some("0.005".into()),
        },
    )
    .unwrap();
    // Expect 1 submessage to the pool
    assert_eq!(resp.messages.len(), 1);
    // Pipeline state persisted
    let pipeline = crate::state::SWAP_PIPELINE
        .load(&deps.storage)
        .expect("pipeline saved");
    assert_eq!(pipeline.operations.len(), 1);
    assert_eq!(pipeline.next_op_idx, 1);
}
