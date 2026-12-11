#[cfg(not(feature = "library"))]
use cosmwasm_std::entry_point;
use cosmwasm_std::{
    to_json_binary, Binary, Deps, DepsMut, Env, MessageInfo, Reply, Response, StdResult,
};
use cw2::{get_contract_version, set_contract_version};
use semver::Version;

use white_whale_std::pool_network::incentive_factory::{
    Config, ExecuteMsg, InstantiateMsg, MigrateMsg, QueryMsg,
};

use crate::error::ContractError;
use crate::error::ContractError::MigrateInvalidVersion;
use crate::reply::create_incentive_reply::CREATE_INCENTIVE_REPLY_ID;
use crate::state::CONFIG;
use crate::{execute, queries, reply};

// version info for migration info
const CONTRACT_NAME: &str = "white_whale-incentive_factory";
const CONTRACT_VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg_attr(not(feature = "library"), entry_point)]
pub fn instantiate(
    deps: DepsMut,
    _env: Env,
    info: MessageInfo,
    msg: InstantiateMsg,
) -> Result<Response, ContractError> {
    set_contract_version(deps.storage, CONTRACT_NAME, CONTRACT_VERSION)?;

    // ensure that max_concurrent_flows is non-zero
    if msg.max_concurrent_flows == 0 {
        return Err(ContractError::UnspecifiedConcurrentFlows);
    }

    if msg.max_unbonding_duration < msg.min_unbonding_duration {
        return Err(ContractError::InvalidUnbondingRange {
            min: msg.min_unbonding_duration,
            max: msg.max_unbonding_duration,
        });
    }

    let config = Config {
        owner: deps.api.addr_validate(info.sender.as_str())?,
        fee_collector_addr: deps.api.addr_validate(msg.fee_collector_addr.as_str())?,
        fee_distributor_addr: deps.api.addr_validate(msg.fee_distributor_addr.as_str())?,
        create_flow_fee: msg.create_flow_fee,
        max_concurrent_flows: msg.max_concurrent_flows,
        incentive_code_id: msg.incentive_code_id,
        max_flow_epoch_buffer: msg.max_flow_epoch_buffer,
        min_unbonding_duration: msg.min_unbonding_duration,
        max_unbonding_duration: msg.max_unbonding_duration,
    };

    CONFIG.save(deps.storage, &config)?;

    Ok(Response::default().add_attributes(vec![
        ("action", "instantiate".to_string()),
        ("owner", config.owner.to_string()),
        ("fee_collector_addr", config.fee_collector_addr.to_string()),
        (
            "fee_distributor_addr",
            config.fee_distributor_addr.to_string(),
        ),
        ("create_flow_fee", config.create_flow_fee.to_string()),
        (
            "max_concurrent_flows",
            config.max_concurrent_flows.to_string(),
        ),
        ("incentive_code_id", config.incentive_code_id.to_string()),
        (
            "max_flow_epoch_buffer",
            config.max_flow_epoch_buffer.to_string(),
        ),
        (
            "min_unbonding_duration",
            config.min_unbonding_duration.to_string(),
        ),
        (
            "max_unbonding_duration",
            config.max_unbonding_duration.to_string(),
        ),
    ]))
}

#[cfg_attr(not(feature = "library"), entry_point)]
pub fn execute(
    deps: DepsMut,
    env: Env,
    info: MessageInfo,
    msg: ExecuteMsg,
) -> Result<Response, ContractError> {
    // Only the owner can execute admin-only messages. CreateIncentive is permissionless —
    // anyone can spin up an incentive contract for any LP token. Duplicate creation is blocked
    // by the INCENTIVE_MAPPINGS check inside create_incentive, so permissionless is safe.
    let config: Config = CONFIG.load(deps.storage)?;
    let is_create_incentive = matches!(msg, ExecuteMsg::CreateIncentive { .. });
    if !is_create_incentive && deps.api.addr_validate(info.sender.as_str())? != config.owner {
        return Err(ContractError::Unauthorized {});
    }

    match msg {
        ExecuteMsg::CreateIncentive { lp_asset } => execute::create_incentive(deps, env, lp_asset),
        ExecuteMsg::RemoveIncentive { lp_asset } => {
            // Owner-only (checked above). Clears a stale LP→contract mapping so CreateIncentive
            // can re-register the LP against a new per-pool incentive contract.
            use crate::state::INCENTIVE_MAPPINGS;
            INCENTIVE_MAPPINGS.remove(deps.storage, lp_asset.to_raw(deps.api)?.as_bytes());
            return Ok(Response::default()
                .add_attribute("action", "remove_incentive_mapping")
                .add_attribute("lp_asset", lp_asset.to_string()));
        }
        ExecuteMsg::UpdateConfig {
            owner,
            fee_collector_addr,
            fee_distributor_addr,
            create_flow_fee,
            max_concurrent_flows,
            incentive_code_id,
            max_flow_start_time_buffer,
            min_unbonding_duration,
            max_unbonding_duration,
        } => execute::update_config(
            deps,
            owner,
            fee_collector_addr,
            fee_distributor_addr,
            create_flow_fee,
            max_concurrent_flows,
            incentive_code_id,
            max_flow_start_time_buffer,
            min_unbonding_duration,
            max_unbonding_duration,
        ),
        ExecuteMsg::MigrateIncentives {
            incentive_address,
            code_id,
        } => execute::migrate_incentives(deps, incentive_address, code_id),
    }
}

/// Handles reply messages from submessages sent out by the incentive factory.
#[cfg_attr(not(feature = "library"), entry_point)]
pub fn reply(deps: DepsMut, _env: Env, msg: Reply) -> Result<Response, ContractError> {
    match msg.id {
        CREATE_INCENTIVE_REPLY_ID => {
            reply::create_incentive_reply::create_incentive_reply(deps, msg)
        }
        id => Err(ContractError::UnknownReplyId { id }),
    }
}

/// Handles the queries to the incentive contract.
#[cfg_attr(not(feature = "library"), entry_point)]
pub fn query(deps: Deps, _env: Env, msg: QueryMsg) -> StdResult<Binary> {
    match msg {
        QueryMsg::Config {} => to_json_binary(&queries::get_config(deps)?),
        QueryMsg::Incentive { lp_asset } => {
            to_json_binary(&queries::get_incentive(deps, lp_asset)?)
        }
        QueryMsg::Incentives { start_after, limit } => {
            to_json_binary(&queries::get_incentives(deps, start_after, limit)?)
        }
    }
}

#[cfg(not(tarpaulin_include))]
#[cfg_attr(not(feature = "library"), entry_point)]
pub fn migrate(deps: DepsMut, _env: Env, msg: MigrateMsg) -> Result<Response, ContractError> {
    let version: Version = CONTRACT_VERSION.parse()?;
    let storage_version: Version = get_contract_version(deps.storage)?.version.parse()?;

    if storage_version >= version {
        return Err(MigrateInvalidVersion {
            current_version: storage_version,
            new_version: version,
        });
    }

    // Audit 2026-12-11: migrate used to overwrite the owner with a hard-coded wallet (now
    // compromised). The owner is kept unless the admin names a new one here.
    let mut attrs = vec![("action", "migrate".to_string())];
    if let Some(owner) = msg.owner {
        let owner = deps.api.addr_validate(&owner)?;
        CONFIG.update(deps.storage, |mut c| -> StdResult<_> {
            c.owner = owner.clone();
            Ok(c)
        })?;
        attrs.push(("owner", owner.to_string()));
    }

    set_contract_version(deps.storage, CONTRACT_NAME, CONTRACT_VERSION)?;
    Ok(Response::default().add_attributes(attrs))
}

#[cfg(test)]
mod tests {
    use cosmwasm_std::testing::{mock_dependencies, mock_env, mock_info};
    use cosmwasm_std::{Addr, Uint128};
    use white_whale_std::pool_network::asset::{Asset, AssetInfo};

    use super::*;

    #[test]
    // Audit 2026-12-11 (F-05fb03a7c2): migrate must keep the existing owner.
    fn migrate_keeps_owner() {
        let mut deps = mock_dependencies();
        instantiate(
            deps.as_mut(),
            mock_env(),
            mock_info("realowner", &[]),
            InstantiateMsg {
                fee_collector_addr: "feecollector".to_string(),
                fee_distributor_addr: "feedistributor".to_string(),
                create_flow_fee: Asset {
                    info: AssetInfo::NativeToken {
                        denom: "uwhale".to_string(),
                    },
                    amount: Uint128::new(1_000),
                },
                max_concurrent_flows: 7,
                incentive_code_id: 1,
                max_flow_epoch_buffer: 14,
                min_unbonding_duration: 86400,
                max_unbonding_duration: 259200,
            },
        )
        .unwrap();
        set_contract_version(deps.as_mut().storage, CONTRACT_NAME, "0.0.1").unwrap();

        migrate(deps.as_mut(), mock_env(), MigrateMsg { owner: None }).unwrap();

        assert_eq!(
            CONFIG.load(deps.as_ref().storage).unwrap().owner,
            Addr::unchecked("realowner")
        );

        // the admin can hand the owner role to a new address on migrate
        set_contract_version(deps.as_mut().storage, CONTRACT_NAME, "0.0.1").unwrap();
        migrate(
            deps.as_mut(),
            mock_env(),
            MigrateMsg { owner: Some("coldkey".to_string()) },
        )
        .unwrap();
        assert_eq!(
            CONFIG.load(deps.as_ref().storage).unwrap().owner,
            Addr::unchecked("coldkey")
        );
    }
}
