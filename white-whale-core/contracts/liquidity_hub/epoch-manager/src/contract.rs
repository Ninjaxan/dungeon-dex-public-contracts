use cosmwasm_std::{entry_point, to_json_binary, StdError};
use cosmwasm_std::{Binary, Deps, DepsMut, Env, MessageInfo, Reply, Response, StdResult};
use cw2::{get_contract_version, set_contract_version};
use semver::Version;

use white_whale_std::epoch_manager::epoch_manager::{
    Config, ExecuteMsg, InstantiateMsg, MigrateMsg, QueryMsg,
};
use white_whale_std::migrate_guards::check_contract_name;

use crate::error::ContractError;
use crate::state::{ADMIN, CONFIG, EPOCH};
use crate::{commands, queries};

// version info for migration info
const CONTRACT_NAME: &str = "white_whale-epoch-manager";
const CONTRACT_VERSION: &str = env!("CARGO_PKG_VERSION");

#[entry_point]
pub fn instantiate(
    mut deps: DepsMut,
    env: Env,
    info: MessageInfo,
    msg: InstantiateMsg,
) -> Result<Response, ContractError> {
    set_contract_version(deps.storage, CONTRACT_NAME, CONTRACT_VERSION)?;

    // validate start_time for the initial epoch
    if msg.start_epoch.start_time < env.block.time {
        return Err(ContractError::Std(StdError::generic_err(
            "start_time must be in the future",
        )));
    }

    if msg.epoch_config.genesis_epoch.u64() != msg.start_epoch.start_time.nanos() {
        return Err(ContractError::Std(StdError::generic_err(
            "genesis_epoch must be equal to start_epoch.start_time",
        )));
    }

    ADMIN.set(deps.branch(), Some(info.sender))?;
    EPOCH.save(deps.storage, &msg.start_epoch)?;
    CONFIG.save(
        deps.storage,
        &Config {
            epoch_config: msg.epoch_config.clone(),
        },
    )?;
    Ok(Response::default().add_attributes(vec![
        ("action", "instantiate".to_string()),
        ("start_epoch", msg.start_epoch.to_string()),
        ("epoch_config", msg.epoch_config.to_string()),
    ]))
}

#[entry_point]
pub fn execute(
    deps: DepsMut,
    env: Env,
    info: MessageInfo,
    msg: ExecuteMsg,
) -> Result<Response, ContractError> {
    let api = deps.api;
    match msg {
        ExecuteMsg::AddHook { contract_addr } => {
            commands::add_hook(deps, info, api, &contract_addr)
        }
        ExecuteMsg::RemoveHook { contract_addr } => {
            commands::remove_hook(deps, info, api, &contract_addr)
        }
        ExecuteMsg::CreateEpoch {} => commands::create_epoch(deps, env),
        ExecuteMsg::UpdateConfig {
            owner,
            epoch_config,
        } => commands::update_config(deps, &info, owner, epoch_config),
    }
}

#[entry_point]
pub fn reply(_deps: DepsMut, _env: Env, msg: Reply) -> Result<Response, ContractError> {
    match msg.id {
        commands::HOOK_REPLY_ID => commands::hook_reply(msg),
        id => Err(ContractError::Std(StdError::generic_err(format!(
            "unknown reply id {id}"
        )))),
    }
}

#[entry_point]
pub fn query(deps: Deps, _env: Env, msg: QueryMsg) -> StdResult<Binary> {
    match msg {
        QueryMsg::Config {} => Ok(to_json_binary(&queries::query_config(deps)?)?),
        QueryMsg::CurrentEpoch {} => Ok(to_json_binary(&queries::query_current_epoch(deps)?)?),
        QueryMsg::Epoch { id } => Ok(to_json_binary(&queries::query_epoch(deps, id)?)?),
    }
}

#[entry_point]
pub fn migrate(deps: DepsMut, _env: Env, _msg: MigrateMsg) -> Result<Response, ContractError> {
    check_contract_name(deps.storage, CONTRACT_NAME.to_string())?;
    let version: Version = CONTRACT_VERSION.parse()?;
    let storage_version: Version = get_contract_version(deps.storage)?.version.parse()?;

    if storage_version >= version {
        return Err(ContractError::MigrateInvalidVersion {
            current_version: storage_version,
            new_version: version,
        });
    }

    set_contract_version(deps.storage, CONTRACT_NAME, CONTRACT_VERSION)?;

    Ok(Response::default())
}

#[cfg(test)]
mod tests {
    use cosmwasm_std::{Addr, Empty, Timestamp, Uint64};
    use cw_multi_test::{App, ContractWrapper, Executor};
    use white_whale_std::epoch_manager::epoch_manager::{EpochConfig, EpochResponse, EpochV2};

    use super::*;

    fn failing_hook(
        _deps: DepsMut,
        _env: Env,
        _info: MessageInfo,
        _msg: Empty,
    ) -> StdResult<Response> {
        Err(StdError::generic_err("hook always fails"))
    }

    #[test]
    // Audit 2026-12-11 (F-cd34fb3f3b): a failing hook must not block epoch creation.
    fn failing_hook_does_not_block_epochs() {
        let mut app = App::default();
        let admin = Addr::unchecked("admin");
        let manager_code = app.store_code(Box::new(
            ContractWrapper::new(execute, instantiate, query).with_reply(reply),
        ));
        let hook_code = app.store_code(Box::new(ContractWrapper::new(
            failing_hook,
            |_: DepsMut, _: Env, _: MessageInfo, _: Empty| -> StdResult<Response> {
                Ok(Response::default())
            },
            |_: Deps, _: Env, _: Empty| -> StdResult<Binary> { to_json_binary(&()) },
        )));

        let start = app.block_info().time.plus_seconds(10);
        let day = 86_400_000_000_000u64;
        let manager = app
            .instantiate_contract(
                manager_code,
                admin.clone(),
                &InstantiateMsg {
                    start_epoch: EpochV2 {
                        id: 0,
                        start_time: start,
                    },
                    epoch_config: EpochConfig {
                        duration: Uint64::new(day),
                        genesis_epoch: Uint64::new(start.nanos()),
                    },
                },
                &[],
                "epoch-manager",
                None,
            )
            .unwrap();
        let hook = app
            .instantiate_contract(hook_code, admin.clone(), &Empty {}, &[], "hook", None)
            .unwrap();
        app.execute_contract(
            admin.clone(),
            manager.clone(),
            &ExecuteMsg::AddHook {
                contract_addr: hook.to_string(),
            },
            &[],
        )
        .unwrap();

        app.update_block(|b| b.time = Timestamp::from_nanos(start.nanos() + day));
        app.execute_contract(admin, manager.clone(), &ExecuteMsg::CreateEpoch {}, &[])
            .unwrap();

        let epoch: EpochResponse = app
            .wrap()
            .query_wasm_smart(manager, &QueryMsg::CurrentEpoch {})
            .unwrap();
        assert_eq!(epoch.epoch.id, 1);
    }
}
