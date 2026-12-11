use cosmwasm_std::{
    entry_point, to_json_binary, BankMsg, Binary, Coin, Deps, DepsMut, Env, MessageInfo,
    Reply, Response, StdResult, SubMsg, Uint128, WasmMsg,
};
use cw2::set_contract_version;

use crate::error::ContractError;
use crate::msg::{
    ConfigResponse, ExecuteMsg, InstantiateMsg, PoolAsset, PoolAssetInfo, PoolExecuteMsg, QueryMsg,
    SwapOperation,
};
use crate::state::{Config, SwapPipeline, CONFIG, HOP_REPLY_ID, SWAP_PIPELINE};

const CONTRACT_NAME: &str = "dungeon-router";
const CONTRACT_VERSION: &str = env!("CARGO_PKG_VERSION");

const DEFAULT_MAX_OPERATIONS: u32 = 6;

// ── Instantiate ────────────────────────────────────────────────────────────

#[cfg_attr(not(feature = "library"), entry_point)]
pub fn instantiate(
    deps: DepsMut,
    _env: Env,
    info: MessageInfo,
    msg: InstantiateMsg,
) -> Result<Response, ContractError> {
    set_contract_version(deps.storage, CONTRACT_NAME, CONTRACT_VERSION)?;

    let admin = match msg.admin {
        Some(a) => Some(deps.api.addr_validate(&a)?),
        None => Some(info.sender.clone()),
    };
    let max_operations = msg.max_operations.unwrap_or(DEFAULT_MAX_OPERATIONS);

    CONFIG.save(
        deps.storage,
        &Config {
            admin: admin.clone(),
            max_operations,
        },
    )?;

    Ok(Response::new()
        .add_attribute("action", "instantiate")
        .add_attribute("admin", admin.map(|a| a.to_string()).unwrap_or_default())
        .add_attribute("max_operations", max_operations.to_string()))
}

// ── Execute ────────────────────────────────────────────────────────────────

#[cfg_attr(not(feature = "library"), entry_point)]
pub fn execute(
    deps: DepsMut,
    env: Env,
    info: MessageInfo,
    msg: ExecuteMsg,
) -> Result<Response, ContractError> {
    match msg {
        ExecuteMsg::ExecuteSwapOperations {
            operations,
            minimum_receive,
            to,
            max_spread,
        } => execute_swap_operations(deps, env, info, operations, minimum_receive, to, max_spread),
        ExecuteMsg::UpdateConfig {
            max_operations,
            admin,
        } => execute_update_config(deps, info, max_operations, admin),
    }
}

fn execute_swap_operations(
    deps: DepsMut,
    env: Env,
    info: MessageInfo,
    operations: Vec<SwapOperation>,
    minimum_receive: Option<Uint128>,
    to: Option<String>,
    max_spread: Option<String>,
) -> Result<Response, ContractError> {
    let config = CONFIG.load(deps.storage)?;

    // ── Validation ────────────────────────────────────────────────────────
    if operations.is_empty() {
        return Err(ContractError::NoOperations);
    }
    if operations.len() as u32 > config.max_operations {
        return Err(ContractError::TooManyOperations {
            max: config.max_operations,
        });
    }
    // Each hop's offer must match the previous hop's ask. Otherwise the
    // pipeline is incoherent (input to step N would be the wrong denom).
    for i in 1..operations.len() {
        if operations[i].offer_denom != operations[i - 1].ask_denom {
            return Err(ContractError::OperationChainBroken { idx: i });
        }
    }
    // A same-denom hop would mix its own outbound offer into the delta.
    if let Some(idx) = operations.iter().position(|o| o.offer_denom == o.ask_denom) {
        return Err(ContractError::SameDenomHop { idx });
    }

    // Input must be exactly one native coin matching the first operation's offer.
    if info.funds.len() != 1 {
        return Err(ContractError::SingleCoinInputRequired {
            count: info.funds.len(),
        });
    }
    let input = &info.funds[0];
    if input.denom != operations[0].offer_denom {
        return Err(ContractError::InputDenomMismatch {
            got: input.denom.clone(),
            expected: operations[0].offer_denom.clone(),
        });
    }

    let recipient = match to {
        Some(t) => deps.api.addr_validate(&t)?,
        None => info.sender.clone(),
    };

    // Snapshot the first hop's ask-denom balance (pre-existing router funds).
    let ask_baseline = deps
        .querier
        .query_balance(env.contract.address, &operations[0].ask_denom)?
        .amount;

    // ── Save pipeline state so reply handler can pick up ──────────────────
    SWAP_PIPELINE.save(
        deps.storage,
        &SwapPipeline {
            operations: operations.clone(),
            next_op_idx: 1, // we're firing op 0 now; reply will fire op 1
            minimum_receive,
            recipient: recipient.clone(),
            max_spread: max_spread.clone(),
            ask_baseline,
        },
    )?;

    // ── Fire first hop ────────────────────────────────────────────────────
    let first_op = &operations[0];
    let first_pool = deps.api.addr_validate(&first_op.pool_address)?;
    let submsg = build_swap_submsg(
        &first_pool.to_string(),
        &first_op.offer_denom,
        input.amount,
        max_spread.clone(),
    )?;

    Ok(Response::new()
        .add_submessage(submsg)
        .add_attribute("action", "execute_swap_operations")
        .add_attribute("operations_count", operations.len().to_string())
        .add_attribute("sender", info.sender)
        .add_attribute("recipient", recipient)
        .add_attribute("input_denom", &input.denom)
        .add_attribute("input_amount", input.amount))
}

fn execute_update_config(
    deps: DepsMut,
    info: MessageInfo,
    max_operations: Option<u32>,
    admin: Option<String>,
) -> Result<Response, ContractError> {
    let mut config = CONFIG.load(deps.storage)?;
    let current_admin = config.admin.as_ref().ok_or(ContractError::Unauthorized)?;
    if &info.sender != current_admin {
        return Err(ContractError::Unauthorized);
    }
    if let Some(m) = max_operations {
        config.max_operations = m;
    }
    if let Some(a) = admin {
        config.admin = Some(deps.api.addr_validate(&a)?);
    }
    CONFIG.save(deps.storage, &config)?;
    Ok(Response::new()
        .add_attribute("action", "update_config")
        .add_attribute("admin", config.admin.map(|a| a.to_string()).unwrap_or_default())
        .add_attribute("max_operations", config.max_operations.to_string()))
}

// ── Reply (chains each subsequent hop) ─────────────────────────────────────

#[cfg_attr(not(feature = "library"), entry_point)]
pub fn reply(deps: DepsMut, env: Env, msg: Reply) -> Result<Response, ContractError> {
    if msg.id != HOP_REPLY_ID {
        return Err(ContractError::UnexpectedReply { id: msg.id });
    }
    let mut pipeline = SWAP_PIPELINE
        .may_load(deps.storage)?
        .ok_or(ContractError::ReplyStateMissing)?;

    // The hop that JUST FINISHED produced `balance_now - baseline` of
    // `prev_op.ask_denom`. Only that delta moves on (audit F-50f52b45dd): any
    // balance the router already held stays put.
    let prev_idx = (pipeline.next_op_idx as usize).saturating_sub(1);
    let prev_op = pipeline.operations[prev_idx].clone();
    let intermediate_balance = deps
        .querier
        .query_balance(env.contract.address.clone(), &prev_op.ask_denom)?;
    let intermediate_amount = intermediate_balance.amount.checked_sub(pipeline.ask_baseline)?;

    // ── Pipeline complete? ────────────────────────────────────────────────
    if (pipeline.next_op_idx as usize) >= pipeline.operations.len() {
        // Last hop finished. Enforce minimum_receive + send to recipient.
        if let Some(min) = pipeline.minimum_receive {
            if intermediate_amount < min {
                return Err(ContractError::MinimumReceiveNotMet {
                    received: intermediate_amount.to_string(),
                    minimum: min.to_string(),
                });
            }
        }
        SWAP_PIPELINE.remove(deps.storage);

        // Send only this pipeline's output, never the router's whole balance.
        let send_msg = BankMsg::Send {
            to_address: pipeline.recipient.to_string(),
            amount: vec![Coin {
                denom: prev_op.ask_denom.clone(),
                amount: intermediate_amount,
            }],
        };
        return Ok(Response::new()
            .add_message(send_msg)
            .add_attribute("action", "pipeline_complete")
            .add_attribute("final_denom", &prev_op.ask_denom)
            .add_attribute("final_amount", intermediate_amount)
            .add_attribute("recipient", pipeline.recipient));
    }

    // ── Fire next hop ─────────────────────────────────────────────────────
    let next_op = pipeline.operations[pipeline.next_op_idx as usize].clone();
    pipeline.next_op_idx += 1;
    // Baseline for the next hop. Its offer denom (this hop's ask) differs from
    // its ask denom, so the outbound offer never touches this balance.
    pipeline.ask_baseline = deps
        .querier
        .query_balance(env.contract.address.clone(), &next_op.ask_denom)?
        .amount;
    SWAP_PIPELINE.save(deps.storage, &pipeline)?;

    let submsg = build_swap_submsg(
        &next_op.pool_address,
        &next_op.offer_denom,
        intermediate_amount,
        pipeline.max_spread.clone(),
    )?;

    Ok(Response::new()
        .add_submessage(submsg)
        .add_attribute("action", "next_hop")
        .add_attribute("hop_idx", (pipeline.next_op_idx - 1).to_string())
        .add_attribute("pool", &next_op.pool_address)
        .add_attribute("offer", &next_op.offer_denom)
        .add_attribute("ask", &next_op.ask_denom)
        .add_attribute("amount", intermediate_amount))
}

fn build_swap_submsg(
    pool_address: &str,
    offer_denom: &str,
    amount: Uint128,
    max_spread: Option<String>,
) -> Result<SubMsg, ContractError> {
    let swap_msg = PoolExecuteMsg::Swap {
        offer_asset: PoolAsset {
            info: PoolAssetInfo::NativeToken {
                denom: offer_denom.to_string(),
            },
            amount,
        },
        belief_price: None,
        max_spread,
        to: None,
    };
    let wasm_msg = WasmMsg::Execute {
        contract_addr: pool_address.to_string(),
        msg: to_json_binary(&swap_msg)?,
        funds: vec![Coin {
            denom: offer_denom.to_string(),
            amount,
        }],
    };
    Ok(SubMsg::reply_on_success(wasm_msg, HOP_REPLY_ID))
}

// ── Query ──────────────────────────────────────────────────────────────────

#[cfg_attr(not(feature = "library"), entry_point)]
pub fn query(deps: Deps, _env: Env, msg: QueryMsg) -> StdResult<Binary> {
    match msg {
        QueryMsg::Config {} => to_json_binary(&query_config(deps)?),
    }
}

fn query_config(deps: Deps) -> StdResult<ConfigResponse> {
    let c = CONFIG.load(deps.storage)?;
    Ok(ConfigResponse {
        admin: c.admin.map(|a| a.to_string()),
        max_operations: c.max_operations,
    })
}
