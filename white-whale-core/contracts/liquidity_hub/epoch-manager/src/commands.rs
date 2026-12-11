use cosmwasm_std::{Api, DepsMut, Env, MessageInfo, Reply, Response, SubMsg, SubMsgResult};

use white_whale_std::epoch_manager::epoch_manager::EpochConfig;
use white_whale_std::epoch_manager::hooks::EpochChangedHookMsg;

use crate::state::{ADMIN, CONFIG, EPOCH, HOOKS};
use crate::ContractError;

/// Adds a new hook to the contract.
pub fn add_hook(
    deps: DepsMut,
    info: MessageInfo,
    api: &dyn Api,
    contract_addr: &str,
) -> Result<Response, ContractError> {
    Ok(HOOKS.execute_add_hook(&ADMIN, deps, info, api.addr_validate(contract_addr)?)?)
}

pub(crate) fn remove_hook(
    deps: DepsMut,
    info: MessageInfo,
    api: &dyn Api,
    contract_addr: &str,
) -> Result<Response, ContractError> {
    Ok(HOOKS.execute_remove_hook(&ADMIN, deps, info, api.addr_validate(contract_addr)?)?)
}

/// Reply id for epoch hooks.
pub const HOOK_REPLY_ID: u64 = 1;
/// Gas each hook may burn. A hook that errors or runs out is recorded and skipped, so one bad hook
/// can't stop epochs (audit 2026-12-11).
/// ponytail: fixed cap, raise it (or make it config) if a real hook needs more.
pub const HOOK_GAS_LIMIT: u64 = 10_000_000;

/// Creates a new epoch.
pub fn create_epoch(deps: DepsMut, env: Env) -> Result<Response, ContractError> {
    let mut current_epoch = EPOCH.load(deps.storage)?;
    let config = CONFIG.load(deps.storage)?;

    if env
        .block
        .time
        .minus_nanos(current_epoch.start_time.nanos())
        .nanos()
        < config.epoch_config.duration.u64()
    {
        return Err(ContractError::CurrentEpochNotExpired);
    }

    current_epoch.id = current_epoch
        .id
        .checked_add(1u64)
        .ok_or(ContractError::EpochOverflow)?;
    current_epoch.start_time = current_epoch
        .start_time
        .plus_nanos(config.epoch_config.duration.u64());

    EPOCH.save(deps.storage, &current_epoch)?;

    let messages = HOOKS.prepare_hooks(deps.storage, |hook| {
        EpochChangedHookMsg {
            current_epoch: current_epoch.clone(),
        }
        .into_cosmos_msg(hook)
        .map(|msg| SubMsg::reply_on_error(msg, HOOK_REPLY_ID).with_gas_limit(HOOK_GAS_LIMIT))
    })?;

    Ok(Response::default()
        .add_submessages(messages)
        .add_attributes(vec![
            ("action", "create_epoch".to_string()),
            ("current_epoch", current_epoch.to_string()),
        ]))
}

/// Updates the config of the contract.
pub fn update_config(
    mut deps: DepsMut,
    info: &MessageInfo,
    owner: Option<String>,
    epoch_config: Option<EpochConfig>,
) -> Result<Response, ContractError> {
    ADMIN.assert_admin(deps.as_ref(), &info.sender)?;

    if let Some(owner) = owner.clone() {
        let new_admin = deps.api.addr_validate(owner.as_str())?;
        ADMIN.set(deps.branch(), Some(new_admin))?;
    }

    let mut config = CONFIG.load(deps.storage)?;

    if let Some(epoch_config) = epoch_config.clone() {
        config.epoch_config = epoch_config;
        CONFIG.save(deps.storage, &config)?;
    }

    Ok(Response::default().add_attributes(vec![
        ("action", "update_config".to_string()),
        ("owner", owner.unwrap_or_else(|| info.sender.to_string())),
        (
            "epoch_config",
            epoch_config.unwrap_or(config.epoch_config).to_string(),
        ),
    ]))
}

/// Records a failed hook without rolling back the epoch.
pub fn hook_reply(msg: Reply) -> Result<Response, ContractError> {
    match msg.result {
        SubMsgResult::Err(err) => Ok(Response::default().add_attributes(vec![
            ("action", "epoch_hook_failed".to_string()),
            ("error", err),
        ])),
        SubMsgResult::Ok(_) => Ok(Response::default()),
    }
}
