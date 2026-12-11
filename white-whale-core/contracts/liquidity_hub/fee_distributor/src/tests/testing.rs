use cosmwasm_std::testing::{mock_dependencies, mock_env, mock_info};
use cosmwasm_std::{Addr, Uint64};

use white_whale_std::fee_distributor::Config;

use crate::tests::robot::TestingRobot;
use crate::ContractError;
use white_whale_std::epoch_manager::epoch_manager::EpochConfig;
use white_whale_std::pool_network::asset::AssetInfo;

#[test]
fn instantiate_successfully() {
    let mut robot = TestingRobot::new(mock_dependencies(), mock_env());
    let grace_period = Uint64::new(2);
    let distribution_asset = AssetInfo::NativeToken {
        denom: "uwhale".to_string(),
    };
    let epoch_config = EpochConfig {
        duration: Uint64::new(86_400_000_000_000u64), // a day
        genesis_epoch: Uint64::new(1678802400_000000000u64), // March 14, 2023 2:00:00 PM
    };

    robot
        .instantiate(
            mock_info("owner", &[]),
            "bonding_contract_addr".to_string(),
            "fee_collector_addr".to_string(),
            grace_period,
            epoch_config.clone(),
            distribution_asset.clone(),
        )
        .asset_config(Config {
            owner: Addr::unchecked("owner"),
            grace_period,
            bonding_contract_addr: Addr::unchecked("bonding_contract_addr"),
            fee_collector_addr: Addr::unchecked("fee_collector_addr"),
            epoch_config,
            distribution_asset,
        });
}

#[test]
fn instantiate_unsuccessfully() {
    let mut robot = TestingRobot::new(mock_dependencies(), mock_env());
    let invalid_grace_period = Uint64::zero();
    let distribution_asset = AssetInfo::NativeToken {
        denom: "uwhale".to_string(),
    };
    let epoch_config = EpochConfig {
        duration: Uint64::new(86_400_000_000_000u64), // a day
        genesis_epoch: Uint64::new(1678802400_000000000u64), // March 14, 2023 2:00:00 PM
    };

    robot.instantiate_err(
        mock_info("owner", &[]),
        "bonding_contract_addr".to_string(),
        "fee_collector_addr".to_string(),
        invalid_grace_period,
        epoch_config.clone(),
        distribution_asset.clone(),
    );

    let invalid_grace_period = Uint64::new(31);
    robot.instantiate_err(
        mock_info("owner", &[]),
        "bonding_contract_addr".to_string(),
        "fee_collector_addr".to_string(),
        invalid_grace_period,
        epoch_config.clone(),
        distribution_asset.clone(),
    );

    let invalid_epoch_duration = Uint64::new(3600u64);
    robot.instantiate_err(
        mock_info("owner", &[]),
        "bonding_contract_addr".to_string(),
        "fee_collector_addr".to_string(),
        Uint64::one(),
        EpochConfig {
            duration: invalid_epoch_duration,                    // a day
            genesis_epoch: Uint64::new(1678802400_000000000u64), // March 14, 2023 2:00:00 PM
        },
        distribution_asset.clone(),
    );
}

#[test]
fn test_update_config() {
    let mut robot = TestingRobot::new(mock_dependencies(), mock_env());

    let new_config = Config {
        owner: Addr::unchecked("new_owner"),
        bonding_contract_addr: Addr::unchecked("new_bonding_contract_addr"),
        fee_collector_addr: Addr::unchecked("new_fee_collector_addr"),
        grace_period: Uint64::new(3),
        epoch_config: EpochConfig {
            duration: Uint64::new(86_400_000_000_000u64), // a day
            genesis_epoch: Uint64::new(1678802400_000000000u64), // March 14, 2023 2:00:00 PM
        },
        distribution_asset: AssetInfo::NativeToken {
            denom: "uwhale".to_string(),
        },
    };

    robot
        .instantiate_default()
        .update_config(
            mock_info("unauthorized", &[]),
            new_config.clone(),
            |res| match res {
                Ok(_) => panic!("should have returned ContractError::Unauthorized"),
                Err(ContractError::Unauthorized {}) => (),
                _ => panic!("should have returned ContractError::Unauthorized"),
            },
        )
        .update_config(
            mock_info("owner", &[]),
            Config {
                grace_period: Uint64::zero(),
                ..new_config.clone()
            },
            |res| match res {
                Ok(_) => panic!("should have returned ContractError::InvalidGracePeriod"),
                Err(ContractError::InvalidGracePeriod { .. }) => (),
                _ => panic!("should have returned ContractError::InvalidGracePeriod"),
            },
        )
        .update_config(
            mock_info("owner", &[]),
            Config {
                grace_period: Uint64::new(31),
                ..new_config.clone()
            },
            |res| match res {
                Ok(_) => panic!("should have returned ContractError::InvalidGracePeriod"),
                Err(ContractError::InvalidGracePeriod { .. }) => (),
                _ => panic!("should have returned ContractError::InvalidGracePeriod"),
            },
        )
        .update_config(
            mock_info("owner", &[]),
            Config {
                grace_period: Uint64::new(1),
                ..new_config.clone()
            },
            |res| match res {
                Ok(_) => panic!("should have returned ContractError::GracePeriodDecrease"),
                Err(ContractError::GracePeriodDecrease {}) => (),
                _ => panic!("should have returned ContractError::GracePeriodDecrease"),
            },
        )
        .update_config(mock_info("owner", &[]), new_config.clone(), |_| {})
        .asset_config(new_config.clone());
}

#[test]
// Audit 2026-12-11 (F-674159d3b7): migrating straight from a pre-0.9.0 version must also run the
// 0.9.1 repair, refunding faulty epochs' available fees to the fee collector.
fn migrate_from_pre_v090_runs_v091_repair() {
    use cosmwasm_schema::cw_serde;
    use cosmwasm_std::{
        to_json_binary, BankMsg, ContractResult, CosmosMsg, SystemResult, Timestamp, Uint128,
        WasmQuery,
    };
    use cw_storage_plus::Map;
    use white_whale_std::fee_distributor::MigrateMsg;
    use white_whale_std::pool_network::asset::Asset;
    use white_whale_std::whale_lair::GlobalIndex;

    #[cw_serde]
    struct EpochV08 {
        id: Uint64,
        start_time: Timestamp,
        total: Vec<Asset>,
        available: Vec<Asset>,
        claimed: Vec<Asset>,
    }
    const EPOCHSV08: Map<&[u8], EpochV08> = Map::new("epochs");

    let mut deps = mock_dependencies();
    deps.querier.update_wasm(|_: &WasmQuery| {
        SystemResult::Ok(ContractResult::Ok(
            to_json_binary(&GlobalIndex::default()).unwrap(),
        ))
    });
    crate::state::CONFIG
        .save(
            deps.as_mut().storage,
            &Config {
                owner: Addr::unchecked("owner"),
                bonding_contract_addr: Addr::unchecked("bonding"),
                fee_collector_addr: Addr::unchecked("fee_collector"),
                grace_period: Uint64::new(2),
                epoch_config: EpochConfig {
                    duration: Uint64::new(86_400_000_000_000),
                    genesis_epoch: Uint64::new(1_678_802_400_000_000_000),
                },
                distribution_asset: AssetInfo::NativeToken {
                    denom: "uwhale".to_string(),
                },
            },
        )
        .unwrap();
    let fees = vec![Asset {
        info: AssetInfo::NativeToken {
            denom: "uwhale".to_string(),
        },
        amount: Uint128::new(500),
    }];
    EPOCHSV08
        .save(
            deps.as_mut().storage,
            &Uint64::new(1).to_be_bytes(),
            &EpochV08 {
                id: Uint64::new(1),
                start_time: Timestamp::from_seconds(1_678_802_400),
                total: fees.clone(),
                available: fees,
                claimed: vec![],
            },
        )
        .unwrap();
    cw2::set_contract_version(deps.as_mut().storage, "white_whale-fee_distributor", "0.8.0")
        .unwrap();

    let res = crate::contract::migrate(deps.as_mut(), mock_env(), MigrateMsg { owner: None })
        .unwrap();

    assert_eq!(
        res.messages[0].msg,
        CosmosMsg::Bank(BankMsg::Send {
            to_address: "fee_collector".to_string(),
            amount: vec![cosmwasm_std::coin(500, "uwhale")],
        })
    );
}
