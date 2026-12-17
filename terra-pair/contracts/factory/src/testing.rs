use cosmwasm_std::testing::{
    mock_dependencies_with_balance, mock_env, mock_info, MockApi, MockStorage, MOCK_CONTRACT_ADDR,
};
use cosmwasm_std::{
    attr, coin, from_json, to_json_binary, Api, CanonicalAddr, Coin, CosmosMsg, Decimal, OwnedDeps,
    Reply, ReplyOn, Response, Storage, SubMsg, SubMsgResponse, SubMsgResult, Uint128, WasmMsg,
};

use dungeon_dex_std::fee::Fee;
use dungeon_dex_std::pool_network;
use dungeon_dex_std::pool_network::asset::{
    AssetInfo, AssetInfoRaw, PairInfo, PairInfoRaw, PairType,
};
use dungeon_dex_std::pool_network::factory::{
    ConfigResponse, ExecuteMsg, InstantiateMsg, MigrateMsg, NativeTokenDecimalsResponse,
    PermissionlessPairPolicyResponse, QueryMsg,
};
use dungeon_dex_std::pool_network::mock_querier::{
    mock_dependencies, mock_dependencies_trio, WasmMockQuerier, WasmMockTrioQuerier,
};
use dungeon_dex_std::pool_network::pair::{
    InstantiateMsg as PairInstantiateMsg, MigrateMsg as PairMigrateMsg, PoolFee,
};
use dungeon_dex_std::pool_network::trio::{
    InstantiateMsg as TrioInstantiateMsg, MigrateMsg as TrioMigrateMsg, PoolFee as TrioPoolFee,
};

use crate::contract::{execute, instantiate, migrate, query, reply};
use crate::error::ContractError;
use crate::state::{
    pair_key, trio_key, TmpPairInfo, TmpTrioInfo, PAIRS, TMP_PAIR_INFO, TMP_TRIO_INFO,
};

#[test]
fn proper_initialization() {
    let mut deps = mock_dependencies(&[]);

    let msg = InstantiateMsg {
        pair_code_id: 321u64,
        trio_code_id: 456u64,
        token_code_id: 123u64,
        fee_collector_addr: "collector".to_string(),
        pair_creation_fee: coin(0u128, "uusd"),
    };

    let info = mock_info("addr0000", &[]);

    // we can just call .unwrap() to assert this was a success
    let _res = instantiate(deps.as_mut(), mock_env(), info, msg).unwrap();

    let query_res = query(deps.as_ref(), mock_env(), QueryMsg::Config {}).unwrap();
    let config_res: ConfigResponse = from_json(&query_res).unwrap();
    assert_eq!(123u64, config_res.token_code_id);
    assert_eq!(321u64, config_res.pair_code_id);
    assert_eq!("addr0000".to_string(), config_res.owner);
}

#[test]
fn can_migrate_contract() {
    let mut deps = mock_dependencies(&[]);

    let msg = InstantiateMsg {
        pair_code_id: 321u64,
        trio_code_id: 456u64,
        token_code_id: 123u64,
        fee_collector_addr: "collector".to_string(),
        pair_creation_fee: coin(0u128, "uusd"),
    };

    let info = mock_info("addr0000", &[]);

    instantiate(deps.as_mut(), mock_env(), info, msg).unwrap();

    let res = migrate(deps.as_mut(), mock_env(), MigrateMsg {});

    // should not be able to migrate as the version is lower
    match res {
        Err(ContractError::MigrateInvalidVersion { .. }) => (),
        _ => panic!("should return ContractError::MigrateInvalidVersion"),
    }
}

#[test]
fn update_config() {
    let mut deps = mock_dependencies(&[]);

    let msg = InstantiateMsg {
        pair_code_id: 321u64,
        trio_code_id: 456u64,
        token_code_id: 123u64,
        fee_collector_addr: "collector".to_string(),
        pair_creation_fee: coin(0u128, "uusd"),
    };

    let info = mock_info("addr0000", &[]);

    // we can just call .unwrap() to assert this was a success
    let _res = instantiate(deps.as_mut(), mock_env(), info, msg).unwrap();

    // update owner
    let info = mock_info("addr0000", &[]);

    let msg = ExecuteMsg::UpdateConfig {
        owner: Some("addr0001".to_string()),
        pair_code_id: None,
        trio_code_id: None,
        token_code_id: None,
        fee_collector_addr: None,
        pair_creation_fee: None,
    };

    let res = execute(deps.as_mut(), mock_env(), info, msg).unwrap();
    assert_eq!(0, res.messages.len());

    // it worked, let's query the state
    let query_res = query(deps.as_ref(), mock_env(), QueryMsg::Config {}).unwrap();
    let config_res: ConfigResponse = from_json(&query_res).unwrap();
    assert_eq!(123u64, config_res.token_code_id);
    assert_eq!(321u64, config_res.pair_code_id);
    assert_eq!("addr0001".to_string(), config_res.owner);
    assert_eq!("collector".to_string(), config_res.fee_collector_addr);

    // update left items
    let env = mock_env();
    let info = mock_info("addr0001", &[]);

    let msg = ExecuteMsg::UpdateConfig {
        owner: None,
        pair_code_id: Some(100u64),
        trio_code_id: Some(300u64),
        token_code_id: Some(200u64),
        fee_collector_addr: Some("new_collector".to_string()),
        pair_creation_fee: None,
    };

    let res = execute(deps.as_mut(), env, info, msg).unwrap();
    assert_eq!(0, res.messages.len());

    // it worked, let's query the state
    let query_res = query(deps.as_ref(), mock_env(), QueryMsg::Config {}).unwrap();
    let config_res: ConfigResponse = from_json(&query_res).unwrap();
    assert_eq!(200u64, config_res.token_code_id);
    assert_eq!(100u64, config_res.pair_code_id);
    assert_eq!(300u64, config_res.trio_code_id);
    assert_eq!("addr0001".to_string(), config_res.owner);
    assert_eq!("new_collector".to_string(), config_res.fee_collector_addr);

    // Unauthorized err
    let env = mock_env();
    let info = mock_info("addr0000", &[]);
    let msg = ExecuteMsg::UpdateConfig {
        owner: None,
        fee_collector_addr: None,
        pair_code_id: None,
        trio_code_id: None,
        token_code_id: None,
        pair_creation_fee: None,
    };

    let res = execute(deps.as_mut(), env, info, msg);
    match res {
        Err(ContractError::Unauthorized {}) => (),
        _ => panic!("Must return ContractError::Unauthorized error"),
    }
}

fn init(
    mut deps: OwnedDeps<MockStorage, MockApi, WasmMockQuerier>,
) -> OwnedDeps<MockStorage, MockApi, WasmMockQuerier> {
    let msg = InstantiateMsg {
        pair_code_id: 321u64,
        trio_code_id: 456u64,
        token_code_id: 123u64,
        fee_collector_addr: "collector".to_string(),
        pair_creation_fee: coin(0u128, "uusd"),
    };

    let env = mock_env();
    let info = mock_info("addr0000", &[]);

    deps.querier.with_token_balances(&[(
        &"asset0001".to_string(),
        &[(&"addr0000".to_string(), &Uint128::zero())],
    )]);
    // we can just call .unwrap() to assert this was a success
    let _res = instantiate(deps.as_mut(), env, info, msg).unwrap();

    deps
}

fn init_trio(
    mut deps: OwnedDeps<MockStorage, MockApi, WasmMockTrioQuerier>,
) -> OwnedDeps<MockStorage, MockApi, WasmMockTrioQuerier> {
    let msg = InstantiateMsg {
        pair_code_id: 321u64,
        trio_code_id: 456u64,
        token_code_id: 123u64,
        fee_collector_addr: "collector".to_string(),
        pair_creation_fee: coin(0u128, "uusd"),
    };

    let env = mock_env();
    let info = mock_info("addr0000", &[]);

    deps.querier.with_token_balances(&[(
        &"asset0001".to_string(),
        &[(&"addr0000".to_string(), &Uint128::zero())],
    )]);
    // we can just call .unwrap() to assert this was a success
    let _res = instantiate(deps.as_mut(), env, info, msg).unwrap();

    deps
}

#[test]
fn create_pair() {
    let mut deps = mock_dependencies(&[coin(10u128, "uusd".to_string())]);
    deps = init(deps);
    deps.querier
        .with_pool_factory(&[], &[("uusd".to_string(), 6u8)]);
    let asset_infos = [
        AssetInfo::NativeToken {
            denom: "uusd".to_string(),
        },
        AssetInfo::Token {
            contract_addr: "asset0001".to_string(),
        },
    ];

    #[cfg(not(feature = "osmosis"))]
    let pool_fees = PoolFee {
        protocol_fee: Fee {
            share: Decimal::percent(1u64),
        },
        swap_fee: Fee {
            share: Decimal::percent(1u64),
        },
        burn_fee: Fee {
            share: Decimal::zero(),
        },
    };

    #[cfg(feature = "osmosis")]
    let pool_fees = PoolFee {
        protocol_fee: Fee {
            share: Decimal::percent(1u64),
        },
        swap_fee: Fee {
            share: Decimal::percent(1u64),
        },
        burn_fee: Fee {
            share: Decimal::zero(),
        },
        osmosis_fee: Fee {
            share: Decimal::percent(1u64),
        },
    };

    let msg = ExecuteMsg::CreatePair {
        asset_infos: asset_infos.clone(),
        pool_fees: pool_fees.clone(),
        pair_type: PairType::ConstantProduct,
        token_factory_lp: false,
    };

    let env = mock_env();
    let info = mock_info(
        "addr0000",
        &[Coin {
            denom: "uusd".to_string(),
            amount: Uint128::new(1u128),
        }],
    );
    let res = execute(deps.as_mut(), env, info, msg).unwrap();
    assert_eq!(
        res.attributes,
        vec![
            attr("action", "create_pair"),
            attr("pair", "uusd-mAAPL"),
            attr("pair_label", "uusd-mAAPL pair"),
            attr("pair_type", "ConstantProduct"),
        ]
    );

    let expected_msg = PairInstantiateMsg {
        asset_infos: asset_infos.clone(),
        token_code_id: 123u64,
        asset_decimals: [6u8, 8u8],
        pool_fees: pool_fees.clone(),
        fee_collector_addr: "collector".to_string(),
        pair_type: PairType::ConstantProduct,
        token_factory_lp: false,
    };

    assert_eq!(
        res.messages,
        vec![SubMsg {
            id: 1,
            gas_limit: None,
            reply_on: ReplyOn::Success,
            msg: WasmMsg::Instantiate {
                msg: to_json_binary(&expected_msg).unwrap(),
                code_id: 321u64,
                funds: [Coin {
                    denom: "uusd".to_string(),
                    amount: Uint128::new(1u128),
                }]
                .to_vec(),
                label: "uusd-mAAPL pair".to_string(),
                admin: Some(MOCK_CONTRACT_ADDR.to_string()),
            }
            .into(),
        },]
    );

    let raw_infos = [
        asset_infos[0].to_raw(deps.as_ref().api).unwrap(),
        asset_infos[1].to_raw(deps.as_ref().api).unwrap(),
    ];

    assert_eq!(
        TMP_PAIR_INFO.load(&deps.storage).unwrap(),
        TmpPairInfo {
            asset_infos: raw_infos.clone(),
            pair_key: pair_key(&raw_infos),
            asset_decimals: [6u8, 8u8],
            pair_type: PairType::ConstantProduct,
        }
    );
}

#[test]
fn create_stableswap_pair() {
    let mut deps = mock_dependencies(&[coin(10u128, "uusd".to_string())]);
    deps = init(deps);
    deps.querier
        .with_pool_factory(&[], &[("uusd".to_string(), 8u8)]);
    let asset_infos = [
        AssetInfo::NativeToken {
            denom: "uusd".to_string(),
        },
        AssetInfo::Token {
            contract_addr: "asset0001".to_string(),
        },
    ];

    #[cfg(not(feature = "osmosis"))]
    let pool_fees = PoolFee {
        protocol_fee: Fee {
            share: Decimal::percent(1u64),
        },
        swap_fee: Fee {
            share: Decimal::percent(1u64),
        },
        burn_fee: Fee {
            share: Decimal::zero(),
        },
    };

    #[cfg(feature = "osmosis")]
    let pool_fees = PoolFee {
        protocol_fee: Fee {
            share: Decimal::percent(1u64),
        },
        swap_fee: Fee {
            share: Decimal::percent(1u64),
        },
        burn_fee: Fee {
            share: Decimal::zero(),
        },
        osmosis_fee: Fee {
            share: Decimal::percent(1u64),
        },
    };

    let msg = ExecuteMsg::CreatePair {
        asset_infos: asset_infos.clone(),
        pool_fees: pool_fees.clone(),
        pair_type: PairType::StableSwap { amp: 100 },
        token_factory_lp: false,
    };

    let env = mock_env();
    let info = mock_info("addr0000", &[]);
    let res = execute(deps.as_mut(), env, info, msg).unwrap();
    assert_eq!(
        res.attributes,
        vec![
            attr("action", "create_pair"),
            attr("pair", "uusd-mAAPL"),
            attr("pair_label", "uusd-mAAPL pair"),
            attr("pair_type", "StableSwap"),
        ]
    );

    let expected_msg = PairInstantiateMsg {
        asset_infos: asset_infos.clone(),
        token_code_id: 123u64,
        asset_decimals: [8u8, 8u8],
        pool_fees: pool_fees.clone(),
        fee_collector_addr: "collector".to_string(),
        pair_type: PairType::StableSwap { amp: 100 },
        token_factory_lp: false,
    };

    assert_eq!(
        res.messages,
        vec![SubMsg {
            id: 1,
            gas_limit: None,
            reply_on: ReplyOn::Success,
            msg: WasmMsg::Instantiate {
                msg: to_json_binary(&expected_msg).unwrap(),
                code_id: 321u64,
                funds: vec![],
                label: "uusd-mAAPL pair".to_string(),
                admin: Some(MOCK_CONTRACT_ADDR.to_string()),
            }
            .into(),
        },]
    );

    let raw_infos = [
        asset_infos[0].to_raw(deps.as_ref().api).unwrap(),
        asset_infos[1].to_raw(deps.as_ref().api).unwrap(),
    ];

    assert_eq!(
        TMP_PAIR_INFO.load(&deps.storage).unwrap(),
        TmpPairInfo {
            asset_infos: raw_infos.clone(),
            pair_key: pair_key(&raw_infos),
            asset_decimals: [8u8, 8u8],
            pair_type: PairType::StableSwap { amp: 100 },
        }
    );
}

#[test]
fn create_pair_native_token_and_ibc_token() {
    let mut deps = mock_dependencies(&[
        coin(10u128, "uusd".to_string()),
        coin(
            10u128,
            "ibc/27394FB092D2ECCD56123C74F36E4C1F926001CEADA9CA97EA622B25F41E5EB2".to_string(),
        ),
    ]);
    deps = init(deps);
    deps.querier.with_pool_factory(
        &[],
        &[
            ("uusd".to_string(), 6u8),
            (
                "ibc/27394FB092D2ECCD56123C74F36E4C1F926001CEADA9CA97EA622B25F41E5EB2".to_string(),
                6u8,
            ),
        ],
    );

    let asset_infos = [
        AssetInfo::NativeToken {
            denom: "uusd".to_string(),
        },
        AssetInfo::NativeToken {
            denom: "ibc/27394FB092D2ECCD56123C74F36E4C1F926001CEADA9CA97EA622B25F41E5EB2"
                .to_string(),
        },
    ];

    #[cfg(not(feature = "osmosis"))]
    let pool_fees = PoolFee {
        protocol_fee: Fee {
            share: Decimal::percent(1u64),
        },
        swap_fee: Fee {
            share: Decimal::percent(1u64),
        },
        burn_fee: Fee {
            share: Decimal::zero(),
        },
    };

    #[cfg(feature = "osmosis")]
    let pool_fees = PoolFee {
        protocol_fee: Fee {
            share: Decimal::percent(1u64),
        },
        swap_fee: Fee {
            share: Decimal::percent(1u64),
        },
        burn_fee: Fee {
            share: Decimal::zero(),
        },
        osmosis_fee: Fee {
            share: Decimal::percent(1u64),
        },
    };

    let msg = ExecuteMsg::CreatePair {
        asset_infos: asset_infos.clone(),
        pool_fees: pool_fees.clone(),
        pair_type: PairType::ConstantProduct,
        token_factory_lp: false,
    };

    let env = mock_env();
    let info = mock_info("addr0000", &[]);
    let res = execute(deps.as_mut(), env, info, msg).unwrap();
    assert_eq!(
        res.attributes,
        vec![
            attr("action", "create_pair"),
            attr("pair", "uusd-ibc/2739...5EB2"),
            attr("pair_label", "uusd-ibc/2739...5EB2 pair"),
            attr("pair_type", "ConstantProduct"),
        ]
    );

    let expected_msg = PairInstantiateMsg {
        asset_infos: asset_infos.clone(),
        token_code_id: 123u64,
        asset_decimals: [6u8, 6u8],
        pool_fees: pool_fees.clone(),
        fee_collector_addr: "collector".to_string(),
        pair_type: PairType::ConstantProduct,
        token_factory_lp: false,
    };

    assert_eq!(
        res.messages,
        vec![SubMsg {
            id: 1,
            gas_limit: None,
            reply_on: ReplyOn::Success,
            msg: WasmMsg::Instantiate {
                msg: to_json_binary(&expected_msg).unwrap(),
                code_id: 321u64,
                funds: vec![],
                label: "uusd-ibc/2739...5EB2 pair".to_string(),
                admin: Some(MOCK_CONTRACT_ADDR.to_string()),
            }
            .into(),
        },]
    );

    let raw_infos = [
        asset_infos[0].to_raw(deps.as_ref().api).unwrap(),
        asset_infos[1].to_raw(deps.as_ref().api).unwrap(),
    ];

    assert_eq!(
        TMP_PAIR_INFO.load(&deps.storage).unwrap(),
        TmpPairInfo {
            asset_infos: raw_infos.clone(),
            pair_key: pair_key(&raw_infos),
            asset_decimals: [6u8, 6u8],
            pair_type: PairType::ConstantProduct,
        }
    );
}

#[test]
fn create_ibc_tokens_pair() {
    let mut deps = mock_dependencies(&[
        coin(
            10u128,
            "ibc/4CD525F166D32B0132C095F353F4C6F033B0FF5C49141470D1EFDA1D63303D04".to_string(),
        ),
        coin(
            10u128,
            "ibc/27394FB092D2ECCD56123C74F36E4C1F926001CEADA9CA97EA622B25F41E5EB2".to_string(),
        ),
    ]);
    deps = init(deps);
    deps.querier.with_pool_factory(
        &[],
        &[
            (
                "ibc/4CD525F166D32B0132C095F353F4C6F033B0FF5C49141470D1EFDA1D63303D04".to_string(),
                6u8,
            ),
            (
                "ibc/27394FB092D2ECCD56123C74F36E4C1F926001CEADA9CA97EA622B25F41E5EB2".to_string(),
                6u8,
            ),
        ],
    );

    let asset_infos = [
        AssetInfo::NativeToken {
            denom: "ibc/4CD525F166D32B0132C095F353F4C6F033B0FF5C49141470D1EFDA1D63303D04"
                .to_string(),
        },
        AssetInfo::NativeToken {
            denom: "ibc/27394FB092D2ECCD56123C74F36E4C1F926001CEADA9CA97EA622B25F41E5EB2"
                .to_string(),
        },
    ];

    #[cfg(not(feature = "osmosis"))]
    let pool_fees = PoolFee {
        protocol_fee: Fee {
            share: Decimal::percent(1u64),
        },
        swap_fee: Fee {
            share: Decimal::percent(1u64),
        },
        burn_fee: Fee {
            share: Decimal::zero(),
        },
    };

    #[cfg(feature = "osmosis")]
    let pool_fees = PoolFee {
        protocol_fee: Fee {
            share: Decimal::percent(1u64),
        },
        swap_fee: Fee {
            share: Decimal::percent(1u64),
        },
        burn_fee: Fee {
            share: Decimal::zero(),
        },
        osmosis_fee: Fee {
            share: Decimal::percent(1u64),
        },
    };

    let msg = ExecuteMsg::CreatePair {
        asset_infos: asset_infos.clone(),
        pool_fees: pool_fees.clone(),
        pair_type: PairType::ConstantProduct,
        token_factory_lp: false,
    };

    let env = mock_env();
    let info = mock_info("addr0000", &[]);
    let res = execute(deps.as_mut(), env, info, msg).unwrap();
    assert_eq!(
        res.attributes,
        vec![
            attr("action", "create_pair"),
            attr("pair", "ibc/4CD5...3D04-ibc/2739...5EB2"),
            attr("pair_label", "ibc/4CD5...3D04-ibc/2739...5EB2 pair"),
            attr("pair_type", "ConstantProduct"),
        ]
    );

    let expected_msg = PairInstantiateMsg {
        asset_infos: asset_infos.clone(),
        token_code_id: 123u64,
        asset_decimals: [6u8, 6u8],
        pool_fees: pool_fees.clone(),
        fee_collector_addr: "collector".to_string(),
        pair_type: PairType::ConstantProduct,
        token_factory_lp: false,
    };

    assert_eq!(
        res.messages,
        vec![SubMsg {
            id: 1,
            gas_limit: None,
            reply_on: ReplyOn::Success,
            msg: WasmMsg::Instantiate {
                msg: to_json_binary(&expected_msg).unwrap(),
                code_id: 321u64,
                funds: vec![],
                label: "ibc/4CD5...3D04-ibc/2739...5EB2 pair".to_string(),
                admin: Some(MOCK_CONTRACT_ADDR.to_string()),
            }
            .into(),
        },]
    );

    let raw_infos = [
        asset_infos[0].to_raw(deps.as_ref().api).unwrap(),
        asset_infos[1].to_raw(deps.as_ref().api).unwrap(),
    ];

    assert_eq!(
        TMP_PAIR_INFO.load(&deps.storage).unwrap(),
        TmpPairInfo {
            asset_infos: raw_infos.clone(),
            pair_key: pair_key(&raw_infos),
            asset_decimals: [6u8, 6u8],
            pair_type: PairType::ConstantProduct,
        }
    );
}

#[cfg(feature = "injective")]
#[test]
fn create_pair_ethereum_asset_and_ibc_token() {
    let mut deps = mock_dependencies(&[
        coin(
            10u128,
            "peggy0x87aB3B4C8661e07D6372361211B96ed4Dc36B1B5".to_string(),
        ),
        coin(
            10u128,
            "ibc/27394FB092D2ECCD56123C74F36E4C1F926001CEADA9CA97EA622B25F41E5EB2".to_string(),
        ),
    ]);
    deps = init(deps);
    deps.querier.with_pool_factory(
        &[],
        &[
            (
                "peggy0x87aB3B4C8661e07D6372361211B96ed4Dc36B1B5".to_string(),
                6u8,
            ),
            (
                "ibc/27394FB092D2ECCD56123C74F36E4C1F926001CEADA9CA97EA622B25F41E5EB2".to_string(),
                6u8,
            ),
        ],
    );

    let asset_infos = [
        AssetInfo::NativeToken {
            denom: "peggy0x87aB3B4C8661e07D6372361211B96ed4Dc36B1B5".to_string(),
        },
        AssetInfo::NativeToken {
            denom: "ibc/27394FB092D2ECCD56123C74F36E4C1F926001CEADA9CA97EA622B25F41E5EB2"
                .to_string(),
        },
    ];

    let msg = ExecuteMsg::CreatePair {
        asset_infos: asset_infos.clone(),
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
        pair_type: PairType::ConstantProduct,
        token_factory_lp: false,
    };

    let env = mock_env();
    let info = mock_info("addr0000", &[]);
    let res = execute(deps.as_mut(), env, info, msg).unwrap();
    assert_eq!(
        res.attributes,
        vec![
            attr("action", "create_pair"),
            attr("pair", "peggy0x87a...1B5-ibc/2739...5EB2"),
            attr("pair_label", "peggy0x87a...1B5-ibc/2739...5EB2 pair"),
            attr("pair_type", "ConstantProduct"),
        ]
    );
    assert_eq!(
        res.messages,
        vec![SubMsg {
            id: 1,
            gas_limit: None,
            reply_on: ReplyOn::Success,
            msg: WasmMsg::Instantiate {
                msg: to_json_binary(&PairInstantiateMsg {
                    asset_infos: asset_infos.clone(),
                    token_code_id: 123u64,
                    asset_decimals: [6u8, 6u8],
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
                })
                .unwrap(),
                code_id: 321u64,
                funds: vec![],
                label: "peggy0x87a...1B5-ibc/2739...5EB2 pair".to_string(),
                admin: Some(MOCK_CONTRACT_ADDR.to_string()),
            }
            .into(),
        },]
    );

    let raw_infos = [
        asset_infos[0].to_raw(deps.as_ref().api).unwrap(),
        asset_infos[1].to_raw(deps.as_ref().api).unwrap(),
    ];

    assert_eq!(
        TMP_PAIR_INFO.load(&deps.storage).unwrap(),
        TmpPairInfo {
            asset_infos: raw_infos.clone(),
            pair_key: pair_key(&raw_infos),
            asset_decimals: [6u8, 6u8],
            pair_type: PairType::ConstantProduct,
        }
    );
}

#[cfg(not(feature = "osmosis"))]
#[test]
fn fail_to_create_same_pair() {
    let mut deps = mock_dependencies(&[coin(10u128, "uusd".to_string())]);
    deps = init(deps);

    let asset_infos = [
        AssetInfo::NativeToken {
            denom: "uusd".to_string(),
        },
        AssetInfo::NativeToken {
            denom: "uusd".to_string(),
        },
    ];

    let msg = ExecuteMsg::CreatePair {
        asset_infos,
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
        pair_type: PairType::ConstantProduct,
        token_factory_lp: false,
    };

    let env = mock_env();
    let info = mock_info("addr0000", &[]);

    let res = execute(deps.as_mut(), env, info, msg);
    match res {
        Ok(_) => panic!("Should return ContractError::SameAsset"),
        Err(ContractError::SameAsset { .. }) => (),
        _ => panic!("Should return ContractError::SameAsset"),
    }
}

#[cfg(not(feature = "osmosis"))]
#[test]
fn fail_to_create_existing_pair() {
    let mut deps = mock_dependencies(&[coin(10u128, "uusd".to_string())]);
    deps = init(deps);
    deps.querier
        .with_pool_factory(&[], &[("uusd".to_string(), 6u8)]);
    let asset_infos = [
        AssetInfo::NativeToken {
            denom: "uusd".to_string(),
        },
        AssetInfo::Token {
            contract_addr: "asset0001".to_string(),
        },
    ];

    let msg = ExecuteMsg::CreatePair {
        asset_infos: asset_infos.clone(),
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
        pair_type: PairType::ConstantProduct,
        token_factory_lp: false,
    };

    let env = mock_env();
    let info = mock_info("addr0000", &[]);

    // inject pair into PAIRS
    let raw_infos = [
        asset_infos[0].to_raw(deps.as_ref().api).unwrap(),
        asset_infos[1].to_raw(deps.as_ref().api).unwrap(),
    ];
    let pair_key = pair_key(&raw_infos);

    PAIRS
        .save(
            &mut deps.storage,
            &pair_key,
            &PairInfoRaw {
                liquidity_token: AssetInfoRaw::Token {
                    contract_addr: CanonicalAddr::from(vec![]),
                },
                contract_addr: deps.api.addr_canonicalize("pair_contract").unwrap(),
                asset_infos: raw_infos,
                asset_decimals: [6u8, 6u8],
                pair_type: PairType::ConstantProduct,
            },
        )
        .unwrap();

    // try to recreate the same pair
    let res = execute(deps.as_mut(), env, info, msg);
    match res {
        Ok(_) => panic!("Should return ContractError::ExistingPair"),
        Err(ContractError::ExistingPair { .. }) => (),
        _ => panic!("Should return ContractError::ExistingPair"),
    }
}

#[cfg(not(feature = "osmosis"))]
#[test]
fn fail_to_create_pair_with_inactive_denoms() {
    let mut deps = mock_dependencies(&[coin(10u128, "uusd".to_string())]);
    deps = init(deps);

    let asset_infos = [
        AssetInfo::NativeToken {
            denom: "uusd".to_string(),
        },
        AssetInfo::NativeToken {
            denom: "uxxx".to_string(),
        },
    ];

    let msg = ExecuteMsg::CreatePair {
        asset_infos,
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
        pair_type: PairType::ConstantProduct,
        token_factory_lp: false,
    };

    let env = mock_env();
    let info = mock_info("addr0000", &[]);

    let res = execute(deps.as_mut(), env, info, msg);
    match res {
        Ok(_) => panic!("Should return ContractError::InvalidAsset"),
        Err(ContractError::InvalidAsset { .. }) => (),
        _ => panic!("Should return ContractError::InvalidAsset"),
    }
}

#[cfg(not(feature = "osmosis"))]
#[test]
fn fail_to_create_pair_with_invalid_denom() {
    let mut deps = mock_dependencies(&[coin(10u128, "valid".to_string())]);
    deps = init(deps);
    deps.querier
        .with_pool_factory(&[], &[("valid".to_string(), 6u8)]);

    let asset_infos = [
        AssetInfo::NativeToken {
            denom: "valid".to_string(),
        },
        AssetInfo::NativeToken {
            denom: "invalid".to_string(),
        },
    ];

    let msg = ExecuteMsg::CreatePair {
        asset_infos,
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
        pair_type: PairType::ConstantProduct,
        token_factory_lp: false,
    };

    let env = mock_env();
    let info = mock_info("addr0000", &[]);

    let res = execute(deps.as_mut(), env, info, msg);
    match res {
        Ok(_) => panic!("Should return ContractError::InvalidAsset"),
        Err(ContractError::InvalidAsset { asset }) => assert_eq!("invalid", asset),
        _ => panic!("Should return ContractError::InvalidAsset"),
    }

    let asset_infos = [
        AssetInfo::NativeToken {
            denom: "invalid".to_string(),
        },
        AssetInfo::NativeToken {
            denom: "valid".to_string(),
        },
    ];

    let msg = ExecuteMsg::CreatePair {
        asset_infos,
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
        pair_type: PairType::ConstantProduct,
        token_factory_lp: false,
    };

    let env = mock_env();
    let info = mock_info("addr0000", &[]);

    let res = execute(deps.as_mut(), env, info, msg);
    match res {
        Ok(_) => panic!("Should return ContractError::InvalidAsset"),
        Err(ContractError::InvalidAsset { asset }) => assert_eq!("invalid", asset),
        _ => panic!("Should return ContractError::InvalidAsset"),
    }
}

#[cfg(not(feature = "osmosis"))]
#[test]
fn fail_to_create_pair_with_unknown_token() {
    let mut deps = mock_dependencies(&[coin(10u128, "uusd".to_string())]);

    let msg = InstantiateMsg {
        pair_code_id: 321u64,
        trio_code_id: 456u64,
        token_code_id: 123u64,
        fee_collector_addr: "collector".to_string(),
        pair_creation_fee: coin(0u128, "uusd"),
    };

    let env = mock_env();
    let info = mock_info("addr0000", &[]);

    // we can just call .unwrap() to assert this was a success
    let _res = instantiate(deps.as_mut(), env, info, msg).unwrap();

    let asset_infos = [
        AssetInfo::NativeToken {
            denom: "uluna".to_string(),
        },
        AssetInfo::Token {
            contract_addr: "xxx".to_string(),
        },
    ];

    let msg = ExecuteMsg::CreatePair {
        asset_infos,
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
        pair_type: PairType::ConstantProduct,
        token_factory_lp: false,
    };

    let env = mock_env();
    let info = mock_info("addr0000", &[]);

    let res = execute(deps.as_mut(), env, info, msg);
    match res {
        Ok(_) => panic!("Should return ContractError::InvalidAsset"),
        Err(ContractError::InvalidAsset { .. }) => (),
        _ => panic!("Should return ContractError::InvalidAsset"),
    }
}

#[cfg(not(feature = "osmosis"))]
#[test]
fn fail_to_create_pair_with_unknown_ibc_token() {
    let mut deps = mock_dependencies_with_balance(&[coin(10u128, "uusd".to_string())]);

    let msg = InstantiateMsg {
        pair_code_id: 321u64,
        trio_code_id: 456u64,
        token_code_id: 123u64,
        fee_collector_addr: "collector".to_string(),
        pair_creation_fee: coin(0u128, "uusd"),
    };

    let env = mock_env();
    let info = mock_info("addr0000", &[]);

    // we can just call .unwrap() to assert this was a success
    let _res = instantiate(deps.as_mut(), env, info, msg).unwrap();

    let asset_infos = [
        AssetInfo::NativeToken {
            denom: "uluna".to_string(),
        },
        AssetInfo::NativeToken {
            denom: "ibc/HA".to_string(),
        },
    ];

    let msg = ExecuteMsg::CreatePair {
        asset_infos,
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
        pair_type: PairType::ConstantProduct,
        token_factory_lp: false,
    };

    let env = mock_env();
    let info = mock_info("addr0000", &[]);

    let res = execute(deps.as_mut(), env, info, msg);
    match res {
        Ok(_) => panic!("Should return ContractError::InvalidAsset"),
        Err(ContractError::InvalidAsset { .. }) => (),
        _ => panic!("Should return ContractError::InvalidAsset"),
    }
}

#[test]
fn reply_test() {
    let mut deps = mock_dependencies(&[]);

    deps.querier.with_token_balances(&[(
        &MOCK_CONTRACT_ADDR.to_string(),
        &[
            (&"asset0000".to_string(), &Uint128::from(100u128)),
            (&"asset0001".to_string(), &Uint128::from(100u128)),
        ],
    )]);

    let asset_infos = [
        AssetInfo::Token {
            contract_addr: "asset0000".to_string(),
        },
        AssetInfo::Token {
            contract_addr: "asset0001".to_string(),
        },
    ];

    let raw_infos = [
        asset_infos[0].to_raw(deps.as_ref().api).unwrap(),
        asset_infos[1].to_raw(deps.as_ref().api).unwrap(),
    ];

    let pair_key = pair_key(&raw_infos);
    TMP_PAIR_INFO
        .save(
            &mut deps.storage,
            &TmpPairInfo {
                asset_infos: raw_infos,
                pair_key,
                asset_decimals: [8u8, 8u8],
                pair_type: PairType::ConstantProduct,
            },
        )
        .unwrap();

    let reply_msg = Reply {
        id: 1,
        result: SubMsgResult::Ok(SubMsgResponse {
            events: vec![],
            data: Some(vec![10, 4, 48, 48, 48, 48].into()),
        }),
    };

    // register pool pair querier
    deps.querier.with_pool_factory(
        &[(
            &"0000".to_string(),
            &PairInfo {
                asset_infos: [
                    AssetInfo::Token {
                        contract_addr: "asset0000".to_string(),
                    },
                    AssetInfo::Token {
                        contract_addr: "asset0001".to_string(),
                    },
                ],
                contract_addr: "0000".to_string(),
                liquidity_token: AssetInfo::Token {
                    contract_addr: "liquidity0000".to_string(),
                },
                asset_decimals: [8u8, 8u8],
                pair_type: PairType::ConstantProduct,
            },
        )],
        &[],
    );

    let _res = reply(deps.as_mut(), mock_env(), reply_msg).unwrap();

    let query_res = query(
        deps.as_ref(),
        mock_env(),
        QueryMsg::Pair {
            asset_infos: asset_infos.clone(),
        },
    )
    .unwrap();

    let pair_res: PairInfo = from_json(&query_res).unwrap();
    assert_eq!(
        pair_res,
        PairInfo {
            liquidity_token: AssetInfo::Token {
                contract_addr: "liquidity0000".to_string(),
            },
            contract_addr: "0000".to_string(),
            asset_infos,
            asset_decimals: [8u8, 8u8],
            pair_type: PairType::ConstantProduct,
        }
    );
}

#[test]
fn normal_add_allow_native_token() {
    let mut deps = mock_dependencies(&[coin(1u128, "uluna".to_string())]);
    deps = init(deps);

    let msg = ExecuteMsg::AddNativeTokenDecimals {
        denom: "uluna".to_string(),
        decimals: 6u8,
    };

    let info = mock_info("addr0000", &[]);

    assert_eq!(
        execute(deps.as_mut(), mock_env(), info, msg).unwrap(),
        Response::new().add_attributes(vec![
            ("action", "add_allow_native_token"),
            ("denom", "uluna"),
            ("decimals", "6"),
        ])
    );

    let res = query(
        deps.as_ref(),
        mock_env(),
        QueryMsg::NativeTokenDecimals {
            denom: "uluna".to_string(),
        },
    )
    .unwrap();
    let res: NativeTokenDecimalsResponse = from_json(&res).unwrap();
    assert_eq!(6u8, res.decimals)
}

#[test]
fn failed_add_allow_native_token_with_non_admin() {
    let mut deps = mock_dependencies(&[coin(1u128, "uluna".to_string())]);
    deps = init(deps);

    let msg = ExecuteMsg::AddNativeTokenDecimals {
        denom: "uluna".to_string(),
        decimals: 6u8,
    };

    let info = mock_info("noadmin", &[]);

    let res = execute(deps.as_mut(), mock_env(), info, msg);
    match res {
        Err(ContractError::InvalidVerificationBalance {}) => (),
        _ => panic!("should return ContractError::InvalidVerificationBalance"),
    }
}

#[test]
fn append_add_allow_native_token_with_already_exist_token() {
    let mut deps = mock_dependencies(&[coin(1u128, "uluna".to_string())]);
    deps = init(deps);

    let msg = ExecuteMsg::AddNativeTokenDecimals {
        denom: "uluna".to_string(),

        decimals: 6u8,
    };

    let info = mock_info("addr0000", &[]);

    execute(deps.as_mut(), mock_env(), info.clone(), msg).unwrap();

    let res = query(
        deps.as_ref(),
        mock_env(),
        QueryMsg::NativeTokenDecimals {
            denom: "uluna".to_string(),
        },
    )
    .unwrap();
    let res: NativeTokenDecimalsResponse = from_json(&res).unwrap();
    assert_eq!(6u8, res.decimals);

    let msg = ExecuteMsg::AddNativeTokenDecimals {
        denom: "uluna".to_string(),
        decimals: 7u8,
    };

    execute(deps.as_mut(), mock_env(), info, msg).unwrap();

    let res = query(
        deps.as_ref(),
        mock_env(),
        QueryMsg::NativeTokenDecimals {
            denom: "uluna".to_string(),
        },
    )
    .unwrap();
    let res: NativeTokenDecimalsResponse = from_json(&res).unwrap();
    assert_eq!(7u8, res.decimals)
}

#[cfg(not(feature = "osmosis"))]
#[test]
fn execute_transactions_unauthorized() {
    let mut deps = mock_dependencies(&[coin(10u128, "uusd".to_string())]);
    deps = init(deps);
    deps.querier
        .with_pool_factory(&[], &[("uusd".to_string(), 6u8)]);
    let asset_infos = [
        AssetInfo::NativeToken {
            denom: "uusd".to_string(),
        },
        AssetInfo::Token {
            contract_addr: "asset0001".to_string(),
        },
    ];
    let env = mock_env();
    // unauthorized user
    let info = mock_info("unauthorized", &[]);

    // Try executing ExecuteMsg::CreatePair with fees above the permissionless cap
    let msg = ExecuteMsg::CreatePair {
        asset_infos,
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
        pair_type: PairType::ConstantProduct,
        token_factory_lp: false,
    };
    let res = execute(deps.as_mut(), env.clone(), info.clone(), msg);

    // CreatePair is permissionless, but a non-owner can't set a total fee above
    // the default permissionless max total fee (1% + 1% = 2% here)
    match res {
        Err(ContractError::PermissionlessPoolFeeTooHigh { .. }) => (),
        _ => panic!("Must return ContractError::PermissionlessPoolFeeTooHigh"),
    }

    // Try executing ExecuteMsg::AddNativeTokenDecimals
    let msg = ExecuteMsg::AddNativeTokenDecimals {
        denom: "any".to_string(),
        decimals: 6,
    };

    let res = execute(deps.as_mut(), env.clone(), info.clone(), msg);

    match res {
        Err(ContractError::InvalidVerificationBalance {}) => (),
        _ => panic!("Must return ContractError::InvalidVerificationBalance"),
    }

    // Try executing ExecuteMsg::UpdateConfig
    let msg = ExecuteMsg::UpdateConfig {
        owner: None,
        fee_collector_addr: None,
        token_code_id: None,
        pair_code_id: None,
        trio_code_id: None,
        pair_creation_fee: None,
    };

    let res = execute(deps.as_mut(), env, info, msg);

    match res {
        Ok(_) => panic!("Must return ContractError::Unauthorized"),
        Err(ContractError::Unauthorized {}) => (),
        _ => panic!("Must return ContractError::Unauthorized"),
    }
}

#[test]
fn normal_migrate_pair() {
    let mut deps = mock_dependencies(&[coin(1u128, "uluna".to_string())]);
    deps = init(deps);

    let msg = ExecuteMsg::MigratePair {
        code_id: Some(123u64),
        contract: "contract0000".to_string(),
    };

    let info = mock_info("addr0000", &[]);

    assert_eq!(
        execute(deps.as_mut(), mock_env(), info, msg).unwrap(),
        Response::new().add_message(CosmosMsg::Wasm(WasmMsg::Migrate {
            contract_addr: "contract0000".to_string(),
            new_code_id: 123u64,
            msg: to_json_binary(&PairMigrateMsg {}).unwrap(),
        })),
    );
}

#[test]
fn normal_migrate_trio() {
    let mut deps = mock_dependencies_trio(&[coin(1u128, "uluna".to_string())]);
    deps = init_trio(deps);

    let msg = ExecuteMsg::MigrateTrio {
        code_id: Some(123u64),
        contract: "contract0000".to_string(),
    };

    let info = mock_info("addr0000", &[]);

    assert_eq!(
        execute(deps.as_mut(), mock_env(), info, msg).unwrap(),
        Response::new().add_message(CosmosMsg::Wasm(WasmMsg::Migrate {
            contract_addr: "contract0000".to_string(),
            new_code_id: 123u64,
            msg: to_json_binary(&TrioMigrateMsg {}).unwrap(),
        })),
    );
}

#[test]
fn normal_migrate_pair_with_none_code_id_will_config_code_id() {
    let mut deps = mock_dependencies(&[coin(1u128, "uluna".to_string())]);
    deps = init(deps);

    let msg = ExecuteMsg::MigratePair {
        code_id: None,
        contract: "contract0000".to_string(),
    };

    let info = mock_info("addr0000", &[]);

    assert_eq!(
        execute(deps.as_mut(), mock_env(), info, msg).unwrap(),
        Response::new().add_message(CosmosMsg::Wasm(WasmMsg::Migrate {
            contract_addr: "contract0000".to_string(),
            new_code_id: 321u64,
            msg: to_json_binary(&PairMigrateMsg {}).unwrap(),
        })),
    );
}

#[test]
fn normal_migrate_trio_with_none_code_id_will_config_code_id() {
    let mut deps = mock_dependencies_trio(&[coin(1u128, "uluna".to_string())]);
    deps = init_trio(deps);

    let msg = ExecuteMsg::MigrateTrio {
        code_id: None,
        contract: "contract0000".to_string(),
    };

    let info = mock_info("addr0000", &[]);

    assert_eq!(
        execute(deps.as_mut(), mock_env(), info, msg).unwrap(),
        Response::new().add_message(CosmosMsg::Wasm(WasmMsg::Migrate {
            contract_addr: "contract0000".to_string(),
            new_code_id: 456u64,
            msg: to_json_binary(&TrioMigrateMsg {}).unwrap(),
        })),
    );
}

#[test]
fn failed_migrate_pair_with_no_admin() {
    let mut deps = mock_dependencies(&[coin(1u128, "uluna".to_string())]);
    deps = init(deps);

    let msg = ExecuteMsg::MigratePair {
        code_id: None,
        contract: "contract0000".to_string(),
    };

    let info = mock_info("noadmin", &[]);

    let res = execute(deps.as_mut(), mock_env(), info, msg);
    match res {
        Ok(_) => panic!("should return ContractError::Unauthorized"),
        Err(ContractError::Unauthorized {}) => (),
        _ => panic!("should return ContractError::Unauthorized"),
    }
}

#[test]
fn failed_migrate_trio_with_no_admin() {
    let mut deps = mock_dependencies(&[coin(1u128, "uluna".to_string())]);
    deps = init(deps);

    let msg = ExecuteMsg::MigrateTrio {
        code_id: None,
        contract: "contract0000".to_string(),
    };

    let info = mock_info("noadmin", &[]);

    let res = execute(deps.as_mut(), mock_env(), info, msg);
    match res {
        Ok(_) => panic!("should return ContractError::Unauthorized"),
        Err(ContractError::Unauthorized {}) => (),
        _ => panic!("should return ContractError::Unauthorized"),
    }
}

#[test]
fn delete_pair() {
    let mut deps = mock_dependencies(&[coin(10u128, "uusd".to_string())]);
    deps = init(deps);
    deps.querier
        .with_pool_factory(&[], &[("uusd".to_string(), 6u8)]);
    let asset_infos = [
        AssetInfo::NativeToken {
            denom: "uusd".to_string(),
        },
        AssetInfo::Token {
            contract_addr: "asset0001".to_string(),
        },
    ];

    let raw_infos = [
        asset_infos[0].to_raw(&deps.api).unwrap(),
        asset_infos[1].to_raw(&deps.api).unwrap(),
    ];

    let pair_key_vec = pair_key(&raw_infos);

    PAIRS
        .save(
            &mut deps.storage,
            &pair_key_vec,
            &PairInfoRaw {
                liquidity_token: AssetInfoRaw::Token {
                    contract_addr: CanonicalAddr(cosmwasm_std::Binary(vec![])),
                },
                contract_addr: deps.api.addr_canonicalize("pair0000").unwrap(),
                asset_infos: raw_infos,
                asset_decimals: [6, 6],
                pair_type: PairType::ConstantProduct,
            },
        )
        .unwrap();

    let pair = PAIRS.load(&deps.storage, &pair_key_vec);

    assert!(pair.is_ok(), "pair key should exist");

    let msg = ExecuteMsg::RemovePair { asset_infos };
    let env = mock_env();
    let info = mock_info("addr0000", &[]);
    let res = execute(deps.as_mut(), env, info, msg).unwrap();

    assert_eq!(
        res.attributes,
        vec![
            attr("action", "remove_pair"),
            attr("pair_contract_addr", "pair0000"),
        ]
    );

    let pair = PAIRS.load(&deps.storage, &pair_key_vec);

    assert!(pair.is_err(), "pair key should not exist");
}

#[test]
fn delete_pair_failed_if_not_found() {
    let mut deps = mock_dependencies(&[coin(10u128, "uusd".to_string())]);
    deps = init(deps);
    deps.querier
        .with_pool_factory(&[], &[("uusd".to_string(), 6u8)]);
    let asset_infos = [
        AssetInfo::NativeToken {
            denom: "uusd".to_string(),
        },
        AssetInfo::Token {
            contract_addr: "asset0001".to_string(),
        },
    ];

    let msg = ExecuteMsg::RemovePair { asset_infos };
    let env = mock_env();
    let info = mock_info("addr0000", &[]);
    let res = execute(deps.as_mut(), env, info, msg);

    match res {
        Ok(_) => panic!("should return ContractError::UnExistingPair"),
        Err(ContractError::UnExistingPair {}) => (),
        _ => panic!("should return ContractError::UnExistingPair"),
    }
}

#[test]
fn update_pair_config() {
    let mut deps = mock_dependencies(&[coin(10u128, "uusd".to_string())]);
    deps = init(deps);

    #[cfg(not(feature = "osmosis"))]
    let pool_fee = PoolFee {
        protocol_fee: Fee {
            share: Decimal::percent(1u64),
        },
        swap_fee: Fee {
            share: Decimal::percent(1u64),
        },
        burn_fee: Fee {
            share: Decimal::zero(),
        },
    };

    #[cfg(feature = "osmosis")]
    let pool_fee = PoolFee {
        protocol_fee: Fee {
            share: Decimal::percent(1u64),
        },
        swap_fee: Fee {
            share: Decimal::percent(1u64),
        },
        burn_fee: Fee {
            share: Decimal::zero(),
        },
        osmosis_fee: Fee {
            share: Decimal::zero(),
        },
    };

    #[cfg(not(feature = "osmosis"))]
    let msg = ExecuteMsg::UpdatePairConfig {
        pair_addr: "pair_addr".to_string(),
        owner: Some("new_owner".to_string()),
        fee_collector_addr: None,
        pool_fees: Some(pool_fee.clone()),
        feature_toggle: None,
    };

    #[cfg(feature = "osmosis")]
    let msg = ExecuteMsg::UpdatePairConfig {
        pair_addr: "pair_addr".to_string(),
        owner: Some("new_owner".to_string()),
        fee_collector_addr: None,
        pool_fees: Some(pool_fee.clone()),
        feature_toggle: None,
        cosmwasm_pool_interface: Some("new_interface".to_string()),
    };

    let env = mock_env();
    let info = mock_info("addr0000", &[]);
    let res = execute(deps.as_mut(), env, info, msg).unwrap();

    #[cfg(not(feature = "osmosis"))]
    let expected_msg = pool_network::pair::ExecuteMsg::UpdateConfig {
        owner: Some("new_owner".to_string()),
        fee_collector_addr: None,
        pool_fees: Some(pool_fee),
        feature_toggle: None,
    };

    #[cfg(feature = "osmosis")]
    let expected_msg = pool_network::pair::ExecuteMsg::UpdateConfig {
        owner: Some("new_owner".to_string()),
        fee_collector_addr: None,
        pool_fees: Some(pool_fee),
        feature_toggle: None,
        cosmwasm_pool_interface: Some("new_interface".to_string()),
    };

    assert_eq!(
        res,
        Response::new()
            .add_attributes(vec![attr("action", "update_pair_config")])
            .add_message(WasmMsg::Execute {
                contract_addr: "pair_addr".to_string(),
                funds: vec![],
                msg: to_json_binary(&expected_msg).unwrap(),
            })
    );
}

#[cfg(not(feature = "osmosis"))]
#[test]
fn create_trio_cw20_lp() {
    let mut deps = mock_dependencies(&[
        coin(10u128, "uusd".to_string()),
        coin(10u128, "uusdc".to_string()),
        coin(10u128, "udai".to_string()),
    ]);
    deps = init(deps);
    deps.querier.with_pool_factory(
        &[],
        &[
            ("uusd".to_string(), 6u8),
            ("uusdc".to_string(), 8u8),
            ("udai".to_string(), 10u8),
        ],
    );
    let asset_infos = [
        AssetInfo::NativeToken {
            denom: "uusd".to_string(),
        },
        AssetInfo::NativeToken {
            denom: "uusdc".to_string(),
        },
        AssetInfo::NativeToken {
            denom: "udai".to_string(),
        },
    ];

    let msg = ExecuteMsg::CreateTrio {
        asset_infos: asset_infos.clone(),
        pool_fees: TrioPoolFee {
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
        amp_factor: 1000,
        token_factory_lp: false,
    };

    let env = mock_env();
    let info = mock_info("addr0000", &[]);
    let res = execute(deps.as_mut(), env, info, msg).unwrap();
    assert_eq!(
        res.attributes,
        vec![
            attr("action", "create_trio"),
            attr("trio", "uusd-uusdc-udai"),
            attr("trio_label", "uusd-uusdc-udai trio"),
        ]
    );
    assert_eq!(
        res.messages,
        vec![SubMsg {
            id: 2,
            gas_limit: None,
            reply_on: ReplyOn::Success,
            msg: WasmMsg::Instantiate {
                msg: to_json_binary(&TrioInstantiateMsg {
                    asset_infos: asset_infos.clone(),
                    token_code_id: 123u64,
                    asset_decimals: [6u8, 8u8, 10u8],
                    pool_fees: TrioPoolFee {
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
                })
                .unwrap(),
                code_id: 456u64,
                funds: vec![],
                label: "uusd-uusdc-udai trio".to_string(),
                admin: Some(MOCK_CONTRACT_ADDR.to_string()),
            }
            .into(),
        },]
    );

    let raw_infos = [
        asset_infos[0].to_raw(deps.as_ref().api).unwrap(),
        asset_infos[1].to_raw(deps.as_ref().api).unwrap(),
        asset_infos[2].to_raw(deps.as_ref().api).unwrap(),
    ];

    assert_eq!(
        TMP_TRIO_INFO.load(&deps.storage).unwrap(),
        TmpTrioInfo {
            asset_infos: raw_infos.clone(),
            trio_key: trio_key(&raw_infos),
            asset_decimals: [6u8, 8u8, 10u8],
        }
    );
}

#[cfg(not(feature = "osmosis"))]
#[test]
fn create_trio_with_native_tokens_token_factory_lp() {
    let mut deps = mock_dependencies(&[
        coin(10u128, "uusd".to_string()),
        coin(
            10u128,
            "ibc/27394FB092D2ECCD56123C74F36E4C1F926001CEADA9CA97EA622B25F41E5EB2".to_string(),
        ),
        coin(
            10u128,
            "factory/migaloo1nc5tatafv6eyq7llkr2gv50ff9e22mnf70qgjlv737ktmt4eswrqcjfh9y/token"
                .to_string(),
        ),
    ]);
    deps = init(deps);
    deps.querier.with_pool_factory(
        &[],
        &[
            ("uusd".to_string(), 6u8),
            (
                "ibc/27394FB092D2ECCD56123C74F36E4C1F926001CEADA9CA97EA622B25F41E5EB2".to_string(),
                6u8,
            ),
            (
                "factory/migaloo1nc5tatafv6eyq7llkr2gv50ff9e22mnf70qgjlv737ktmt4eswrqcjfh9y/token"
                    .to_string(),
                6u8,
            ),
        ],
    );

    let asset_infos = [
        AssetInfo::NativeToken {
            denom: "uusd".to_string(),
        },
        AssetInfo::NativeToken {
            denom: "ibc/27394FB092D2ECCD56123C74F36E4C1F926001CEADA9CA97EA622B25F41E5EB2"
                .to_string(),
        },
        AssetInfo::NativeToken {
            denom:
                "factory/migaloo1nc5tatafv6eyq7llkr2gv50ff9e22mnf70qgjlv737ktmt4eswrqcjfh9y/token"
                    .to_string(),
        },
    ];

    let msg = ExecuteMsg::CreateTrio {
        asset_infos: asset_infos.clone(),
        pool_fees: TrioPoolFee {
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
        amp_factor: 1000,
        token_factory_lp: true,
    };

    let env = mock_env();
    let info = mock_info("addr0000", &[]);
    let res = execute(deps.as_mut(), env, info, msg).unwrap();
    assert_eq!(
        res.attributes,
        vec![
            attr("action", "create_trio"),
            attr("trio", "uusd-ibc/2739...5EB2-factory/mig...h9y/token"),
            attr(
                "trio_label",
                "uusd-ibc/2739...5EB2-factory/mig...h9y/token trio"
            ),
        ]
    );
    assert_eq!(
        res.messages,
        vec![SubMsg {
            id: 2,
            gas_limit: None,
            reply_on: ReplyOn::Success,
            msg: WasmMsg::Instantiate {
                msg: to_json_binary(&TrioInstantiateMsg {
                    asset_infos: asset_infos.clone(),
                    token_code_id: 123u64,
                    asset_decimals: [6u8, 6u8, 6u8],
                    pool_fees: TrioPoolFee {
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
                    token_factory_lp: true,
                })
                .unwrap(),
                code_id: 456u64,
                funds: vec![],
                label: "uusd-ibc/2739...5EB2-factory/mig...h9y/token trio".to_string(),
                admin: Some(MOCK_CONTRACT_ADDR.to_string()),
            }
            .into(),
        },]
    );

    let raw_infos = [
        asset_infos[0].to_raw(deps.as_ref().api).unwrap(),
        asset_infos[1].to_raw(deps.as_ref().api).unwrap(),
        asset_infos[2].to_raw(deps.as_ref().api).unwrap(),
    ];

    assert_eq!(
        TMP_TRIO_INFO.load(&deps.storage).unwrap(),
        TmpTrioInfo {
            asset_infos: raw_infos.clone(),
            trio_key: trio_key(&raw_infos),
            asset_decimals: [6u8, 6u8, 6u8],
        }
    );
}

fn permissionless_pool_fees(protocol: u64, swap: u64, burn: u64) -> PoolFee {
    // fees expressed in basis points
    PoolFee {
        protocol_fee: Fee {
            share: Decimal::from_ratio(protocol, 10_000u128),
        },
        swap_fee: Fee {
            share: Decimal::from_ratio(swap, 10_000u128),
        },
        burn_fee: Fee {
            share: Decimal::from_ratio(burn, 10_000u128),
        },
        #[cfg(feature = "osmosis")]
        osmosis_fee: Fee {
            share: Decimal::zero(),
        },
    }
}

fn init_pair_creation_deps(uusd_decimals: u8) -> OwnedDeps<MockStorage, MockApi, WasmMockQuerier> {
    let mut deps = mock_dependencies(&[coin(10u128, "uusd".to_string())]);
    deps = init(deps);
    deps.querier
        .with_pool_factory(&[], &[("uusd".to_string(), uusd_decimals)]);
    deps
}

fn uusd_asset0001() -> [AssetInfo; 2] {
    [
        AssetInfo::NativeToken {
            denom: "uusd".to_string(),
        },
        AssetInfo::Token {
            contract_addr: "asset0001".to_string(),
        },
    ]
}

#[test]
fn non_owner_can_create_constant_product_pair_within_fee_cap() {
    let mut deps = init_pair_creation_deps(6u8);

    // exactly the default max total fee (0.1% + 0.8% + 0.1% = 1%) is allowed
    let pool_fees = permissionless_pool_fees(10, 80, 10);
    assert_eq!(
        pool_fees.aggregate().unwrap(),
        crate::state::DEFAULT_PERMISSIONLESS_MAX_TOTAL_FEE
    );

    let res = execute(
        deps.as_mut(),
        mock_env(),
        mock_info("anyone", &[]),
        ExecuteMsg::CreatePair {
            asset_infos: uusd_asset0001(),
            pool_fees: pool_fees.clone(),
            pair_type: PairType::ConstantProduct,
            token_factory_lp: true,
        },
    )
    .unwrap();

    assert_eq!(res.messages.len(), 1);
    assert_eq!(
        res.messages[0].msg,
        WasmMsg::Instantiate {
            msg: to_json_binary(&PairInstantiateMsg {
                asset_infos: uusd_asset0001(),
                token_code_id: 123u64,
                asset_decimals: [6u8, 8u8],
                pool_fees,
                fee_collector_addr: "collector".to_string(),
                pair_type: PairType::ConstantProduct,
                token_factory_lp: true,
            })
            .unwrap(),
            code_id: 321u64,
            funds: vec![],
            label: "uusd-mAAPL pair".to_string(),
            admin: Some(MOCK_CONTRACT_ADDR.to_string()),
        }
        .into()
    );
}

#[test]
fn non_owner_cannot_create_stableswap_pair() {
    let mut deps = init_pair_creation_deps(8u8);

    let err = execute(
        deps.as_mut(),
        mock_env(),
        mock_info("anyone", &[]),
        ExecuteMsg::CreatePair {
            asset_infos: uusd_asset0001(),
            pool_fees: permissionless_pool_fees(10, 20, 0),
            pair_type: PairType::StableSwap { amp: 100 },
            token_factory_lp: false,
        },
    )
    .unwrap_err();

    match err {
        ContractError::StableSwapPairOwnerOnly {} => (),
        _ => panic!("Must return ContractError::StableSwapPairOwnerOnly, got {err:?}"),
    }
}

#[test]
fn non_owner_cannot_create_pair_with_excessive_fees() {
    let mut deps = init_pair_creation_deps(6u8);

    // 0% protocol fee + 98% swap fee: the pair-squatting scenario from the audit
    for pool_fees in [
        permissionless_pool_fees(0, 9_800, 0),
        // just over the cap: 0.1% + 0.8% + 0.11% = 1.01%
        permissionless_pool_fees(10, 80, 11),
    ] {
        let err = execute(
            deps.as_mut(),
            mock_env(),
            mock_info("anyone", &[]),
            ExecuteMsg::CreatePair {
                asset_infos: uusd_asset0001(),
                pool_fees,
                pair_type: PairType::ConstantProduct,
                token_factory_lp: false,
            },
        )
        .unwrap_err();

        match err {
            ContractError::PermissionlessPoolFeeTooHigh { .. } => (),
            _ => panic!("Must return ContractError::PermissionlessPoolFeeTooHigh, got {err:?}"),
        }
    }
}

#[test]
fn owner_can_create_pairs_without_permissionless_restrictions() {
    // high fee ConstantProduct
    let mut deps = init_pair_creation_deps(6u8);
    execute(
        deps.as_mut(),
        mock_env(),
        mock_info("addr0000", &[]),
        ExecuteMsg::CreatePair {
            asset_infos: uusd_asset0001(),
            pool_fees: permissionless_pool_fees(500, 500, 0),
            pair_type: PairType::ConstantProduct,
            token_factory_lp: false,
        },
    )
    .unwrap();

    // high fee StableSwap
    let mut deps = init_pair_creation_deps(8u8);
    let res = execute(
        deps.as_mut(),
        mock_env(),
        mock_info("addr0000", &[]),
        ExecuteMsg::CreatePair {
            asset_infos: uusd_asset0001(),
            pool_fees: permissionless_pool_fees(500, 500, 0),
            pair_type: PairType::StableSwap { amp: 100 },
            token_factory_lp: false,
        },
    )
    .unwrap();
    assert!(res.attributes.contains(&attr("pair_type", "StableSwap")));
}

#[test]
fn create_stableswap_pair_rejects_invalid_amp() {
    use crate::commands::{MAX_STABLESWAP_AMP, MIN_STABLESWAP_AMP};

    for amp in [0u64, MAX_STABLESWAP_AMP + 1, u64::MAX] {
        let mut deps = init_pair_creation_deps(8u8);
        let err = execute(
            deps.as_mut(),
            mock_env(),
            mock_info("addr0000", &[]),
            ExecuteMsg::CreatePair {
                asset_infos: uusd_asset0001(),
                pool_fees: permissionless_pool_fees(10, 20, 0),
                pair_type: PairType::StableSwap { amp },
                token_factory_lp: false,
            },
        )
        .unwrap_err();

        match err {
            ContractError::InvalidStableSwapAmp { amp: a, min, max } => {
                assert_eq!(a, amp);
                assert_eq!(min, MIN_STABLESWAP_AMP);
                assert_eq!(max, MAX_STABLESWAP_AMP);
            }
            _ => panic!("Must return ContractError::InvalidStableSwapAmp, got {err:?}"),
        }
    }

    // bounds are inclusive
    for amp in [MIN_STABLESWAP_AMP, MAX_STABLESWAP_AMP] {
        let mut deps = init_pair_creation_deps(8u8);
        execute(
            deps.as_mut(),
            mock_env(),
            mock_info("addr0000", &[]),
            ExecuteMsg::CreatePair {
                asset_infos: uusd_asset0001(),
                pool_fees: permissionless_pool_fees(10, 20, 0),
                pair_type: PairType::StableSwap { amp },
                token_factory_lp: false,
            },
        )
        .unwrap();
    }
}

#[test]
fn create_stableswap_pair_rejects_mismatched_decimals() {
    // uusd has 6 decimals, asset0001 has 8
    let mut deps = init_pair_creation_deps(6u8);
    let err = execute(
        deps.as_mut(),
        mock_env(),
        mock_info("addr0000", &[]),
        ExecuteMsg::CreatePair {
            asset_infos: uusd_asset0001(),
            pool_fees: permissionless_pool_fees(10, 20, 0),
            pair_type: PairType::StableSwap { amp: 100 },
            token_factory_lp: false,
        },
    )
    .unwrap_err();

    match err {
        ContractError::StableSwapDecimalsMismatch {
            decimals_0,
            decimals_1,
        } => {
            assert_eq!(decimals_0, 6u8);
            assert_eq!(decimals_1, 8u8);
        }
        _ => panic!("Must return ContractError::StableSwapDecimalsMismatch, got {err:?}"),
    }
}

fn query_permissionless_policy(
    deps: &OwnedDeps<MockStorage, MockApi, WasmMockQuerier>,
) -> PermissionlessPairPolicyResponse {
    from_json(
        query(
            deps.as_ref(),
            mock_env(),
            QueryMsg::PermissionlessPairPolicy {},
        )
        .unwrap(),
    )
    .unwrap()
}

#[test]
fn permissionless_policy_defaults_when_unset() {
    let deps = init_pair_creation_deps(6u8);

    // nothing stored at instantiate: existing deployments migrating from <= 1.2.6 behave the same
    assert!(crate::state::PERMISSIONLESS_POLICY
        .may_load(&deps.storage)
        .unwrap()
        .is_none());
    assert_eq!(
        query_permissionless_policy(&deps),
        PermissionlessPairPolicyResponse {
            max_total_fee: Decimal::percent(1),
            min_protocol_fee: Decimal::permille(1),
        }
    );
}

#[test]
fn update_permissionless_policy_is_owner_only() {
    let mut deps = init_pair_creation_deps(6u8);

    let msg = ExecuteMsg::UpdatePermissionlessPairPolicy {
        max_total_fee: Decimal::percent(2),
        min_protocol_fee: Decimal::percent(1),
    };
    let err = execute(
        deps.as_mut(),
        mock_env(),
        mock_info("anyone", &[]),
        msg.clone(),
    )
    .unwrap_err();
    match err {
        ContractError::Unauthorized {} => (),
        _ => panic!("Must return ContractError::Unauthorized, got {err:?}"),
    }

    let res = execute(deps.as_mut(), mock_env(), mock_info("addr0000", &[]), msg).unwrap();
    assert_eq!(
        res.attributes,
        vec![
            attr("action", "update_permissionless_pair_policy"),
            attr("max_total_fee", "0.02"),
            attr("min_protocol_fee", "0.01"),
        ]
    );
    assert_eq!(
        query_permissionless_policy(&deps),
        PermissionlessPairPolicyResponse {
            max_total_fee: Decimal::percent(2),
            min_protocol_fee: Decimal::percent(1),
        }
    );
}

#[test]
fn update_permissionless_policy_rejects_invalid_values() {
    let mut deps = init_pair_creation_deps(6u8);

    for (max_total_fee, min_protocol_fee) in [
        (Decimal::percent(100), Decimal::zero()),
        (Decimal::percent(150), Decimal::percent(1)),
        (Decimal::percent(1), Decimal::percent(100)),
        // min_protocol_fee > max_total_fee
        (Decimal::percent(1), Decimal::percent(2)),
    ] {
        let err = execute(
            deps.as_mut(),
            mock_env(),
            mock_info("addr0000", &[]),
            ExecuteMsg::UpdatePermissionlessPairPolicy {
                max_total_fee,
                min_protocol_fee,
            },
        )
        .unwrap_err();
        match err {
            ContractError::InvalidPermissionlessPairPolicy { .. } => (),
            _ => panic!("Must return ContractError::InvalidPermissionlessPairPolicy, got {err:?}"),
        }
    }

    // boundary: min == max, and a zero minimum, are allowed
    for (max_total_fee, min_protocol_fee) in [
        (Decimal::percent(1), Decimal::percent(1)),
        (Decimal::percent(99), Decimal::zero()),
    ] {
        execute(
            deps.as_mut(),
            mock_env(),
            mock_info("addr0000", &[]),
            ExecuteMsg::UpdatePermissionlessPairPolicy {
                max_total_fee,
                min_protocol_fee,
            },
        )
        .unwrap();
    }
}

fn create_pair_as(
    deps: &mut OwnedDeps<MockStorage, MockApi, WasmMockQuerier>,
    sender: &str,
    pool_fees: PoolFee,
) -> Result<Response, ContractError> {
    execute(
        deps.as_mut(),
        mock_env(),
        mock_info(sender, &[]),
        ExecuteMsg::CreatePair {
            asset_infos: uusd_asset0001(),
            pool_fees,
            pair_type: PairType::ConstantProduct,
            token_factory_lp: true,
        },
    )
}

#[test]
fn non_owner_must_pay_min_protocol_fee() {
    let mut deps = init_pair_creation_deps(6u8);

    // default minimum is 0.1%: 0% and 0.09% protocol fees are rejected
    for pool_fees in [
        permissionless_pool_fees(0, 30, 0),
        permissionless_pool_fees(9, 30, 0),
    ] {
        let err = create_pair_as(&mut deps, "anyone", pool_fees).unwrap_err();
        match err {
            ContractError::PermissionlessProtocolFeeTooLow {
                protocol_fee: _,
                ref min_protocol_fee,
            } => assert_eq!(min_protocol_fee, "0.001"),
            _ => panic!("Must return ContractError::PermissionlessProtocolFeeTooLow, got {err:?}"),
        }
    }

    // exactly the minimum is allowed
    create_pair_as(&mut deps, "anyone", permissionless_pool_fees(10, 30, 0)).unwrap();

    // the owner is exempt
    let mut deps = init_pair_creation_deps(6u8);
    create_pair_as(&mut deps, "addr0000", permissionless_pool_fees(0, 30, 0)).unwrap();
}

#[test]
fn updated_permissionless_policy_is_enforced() {
    let mut deps = init_pair_creation_deps(6u8);

    execute(
        deps.as_mut(),
        mock_env(),
        mock_info("addr0000", &[]),
        ExecuteMsg::UpdatePermissionlessPairPolicy {
            max_total_fee: Decimal::percent(3),
            min_protocol_fee: Decimal::percent(1),
        },
    )
    .unwrap();

    // 0.1% protocol fee was fine under the defaults but is now below the minimum
    let err = create_pair_as(&mut deps, "anyone", permissionless_pool_fees(10, 30, 0)).unwrap_err();
    match err {
        ContractError::PermissionlessProtocolFeeTooLow { .. } => (),
        _ => panic!("Must return ContractError::PermissionlessProtocolFeeTooLow, got {err:?}"),
    }

    // 3.01% total is above the new maximum
    let err =
        create_pair_as(&mut deps, "anyone", permissionless_pool_fees(100, 201, 0)).unwrap_err();
    match err {
        ContractError::PermissionlessPoolFeeTooHigh { ref max_fee, .. } => {
            assert_eq!(max_fee, "0.03")
        }
        _ => panic!("Must return ContractError::PermissionlessPoolFeeTooHigh, got {err:?}"),
    }

    // 2.5% total (above the old 1% cap) with 1% protocol fee is now allowed
    create_pair_as(&mut deps, "anyone", permissionless_pool_fees(100, 150, 0)).unwrap();
}

#[test]
fn non_owner_needs_a_paid_route_to_open_a_pool() {
    let mut deps = init_pair_creation_deps(6u8);
    let msg = ExecuteMsg::CreatePair {
        asset_infos: uusd_asset0001(),
        pool_fees: permissionless_pool_fees(10, 20, 0),
        pair_type: PairType::ConstantProduct,
        token_factory_lp: false,
    };

    // No factory fee and no chain denom fee: refused for strangers, allowed for the owner.
    let res = execute(
        deps.as_mut(),
        mock_env(),
        mock_info("anyone", &[]),
        msg.clone(),
    );
    assert!(matches!(res, Err(ContractError::TokenFactoryLpRequired {})));
    execute(
        deps.as_mut(),
        mock_env(),
        mock_info("addr0000", &[]),
        msg.clone(),
    )
    .unwrap();

    // With a factory fee the cw20 LP stays available, as on Cosmos Hub.
    execute(
        deps.as_mut(),
        mock_env(),
        mock_info("addr0000", &[]),
        ExecuteMsg::UpdateConfig {
            owner: None,
            fee_collector_addr: None,
            token_code_id: None,
            pair_code_id: None,
            trio_code_id: None,
            pair_creation_fee: Some(coin(5, "uatom")),
        },
    )
    .unwrap();
    execute(
        deps.as_mut(),
        mock_env(),
        mock_info("anyone", &[coin(5, "uatom")]),
        msg,
    )
    .unwrap();
}

#[test]
fn non_owner_denom_registration_limits() {
    let mut deps = init(mock_dependencies(&[]));
    let mut add = |sender: &str, funds: &[Coin], decimals: u8| {
        execute(
            deps.as_mut(),
            mock_env(),
            mock_info(sender, funds),
            ExecuteMsg::AddNativeTokenDecimals {
                denom: "ibc/NEW".to_string(),
                decimals,
            },
        )
    };
    let unit = [coin(1, "ibc/NEW")];

    // The sender must hold the denom they register, and nothing else may come along.
    for funds in [
        vec![],
        vec![coin(1, "uluna")],
        vec![coin(0, "ibc/NEW")],
        vec![coin(1, "ibc/NEW"), coin(1, "uluna")],
    ] {
        assert!(matches!(
            add("anyone", &funds, 6),
            Err(ContractError::InvalidVerificationBalance {})
        ));
    }
    assert!(matches!(
        add("anyone", &unit, 19),
        Err(ContractError::InvalidDecimals { .. })
    ));
    add("anyone", &unit, 8).unwrap();

    // First registration wins; only the owner can correct it.
    assert!(matches!(
        add("other", &unit, 6),
        Err(ContractError::DenomAlreadyRegistered { .. })
    ));
    add("addr0000", &[], 6).unwrap();
}

#[test]
fn migrates_the_white_whale_factory() {
    let mut deps = init(mock_dependencies(&[]));
    let owner = deps.api.addr_canonicalize("addr0000").unwrap();
    let config = |extra: &str| {
        format!(
            r#"{{"owner":{},"fee_collector_addr":"collector","pair_code_id":3435,"trio_code_id":3170,"token_code_id":2823{extra}}}"#,
            String::from_utf8(to_json_binary(&owner).unwrap().to_vec()).unwrap()
        )
    };
    deps.storage.set(b"config", config("").as_bytes());

    // An unrelated contract is still refused.
    cw2::set_contract_version(&mut deps.storage, "white_whale-pool_router", "1.2.5").unwrap();
    migrate(deps.as_mut(), mock_env(), MigrateMsg {}).unwrap_err();

    cw2::set_contract_version(&mut deps.storage, "white_whale-pool_factory", "1.2.5").unwrap();
    migrate(deps.as_mut(), mock_env(), MigrateMsg {}).unwrap();

    assert_eq!(
        cw2::get_contract_version(&deps.storage).unwrap().contract,
        "dungeon_dex-pool_factory"
    );
    assert_eq!(
        String::from_utf8(deps.storage.get(b"config").unwrap()).unwrap(),
        config(r#","pair_creation_fee":{"denom":"uluna","amount":"0"}"#)
    );
    // A second run is refused.
    migrate(deps.as_mut(), mock_env(), MigrateMsg {}).unwrap_err();
}
