//! Handler logic for the wBTC mint/burn contract.
//!
//! Every state-changing entry point checks `PAUSED` first. Mint additionally
//! checks: tx not already processed, SPV verifies, depth ≥ min_confs, raw_tx
//! hash matches claimed txid, deposit script paid, cap not exceeded.

use cosmwasm_std::{
    to_json_binary, Addr, Binary, CosmosMsg, Deps, DepsMut, Env, MessageInfo, Order,
    QueryRequest, Response, StdResult, Storage, Timestamp, Uint128, WasmQuery,
};
#[cfg(test)]
use cosmwasm_std::from_json;
use cw2::set_contract_version;
use cw_storage_plus::{Bound, Map};

use crate::btc_address::script_pubkey_for_address;
use crate::btc_tx::parse_tx;
use crate::error::ContractError;
use crate::msg::{
    ConfigResponse, ExecuteMsg, InstantiateMsg, IsFulfilledTxidResponse,
    IsOutpointProcessedResponse, IsTxProcessedResponse, MigrateMsg, QueryMsg,
    RedeemAllowanceEntry, RedeemAllowanceResponse, StatusResponse,
    WithdrawalResponse, WithdrawalsResponse,
};
use crate::state::{
    Config, Withdrawal, WithdrawalStatus, CONFIG, FULFILLED_BTC_TXIDS,
    INCIDENT_WITHDRAWAL_CLEANUP_20260802, MINTED_TODAY_SAT, MINT_DAY_UTC,
    LEGACY_WITHDRAWAL_REPAIR_20260809,
    VAULT_CHANGE_DENYLIST_20260804,
    ONE_SHOT_SURPLUS_RECOVERY_20260725, PAUSED, PAYOUT_COMMITMENTS, PROCESSED_OUTPOINTS,
    PROCESSED_TXS,
    REDEEM_ALLOWANCE, REDEEM_GATED, SECURITY_MIGRATION_COMPLETE, TOTAL_MINTED_SAT, WITHDRAWALS,
    WITHDRAWAL_SEQ, WITHDRAWN_TODAY_SAT, WITHDRAW_DAY_UTC,
};
use crate::tokenfactory::TokenFactoryMsg;

const DEFAULT_PAGE_LIMIT: u32 = 30;
const MAX_PAGE_LIMIT: u32 = 100;
const DEFAULT_MAX_DEPOSIT_SAT: u64 = 5_000_000;
const DEFAULT_MAX_MINT_PER_DAY_SAT: u64 = 10_000_000;
const MIN_MAINNET_CONFIRMATIONS: u32 = 6;
const MIN_MAINNET_WITHDRAWAL_WINDOW_SECS: u64 = 3_600;

// Contract-side blast-radius limits. These cannot be raised by a compromised
// fulfiller or by UpdateConfig; a deliberate audited code migration is
// required. The signer independently enforces the same per-request ceiling.
const MIN_WITHDRAWAL_SAT: u64 = 10_000;
const MAX_WITHDRAWAL_SAT: u64 = 1_000_000;
const MAX_WITHDRAWAL_PER_DAY_SAT: u64 = 2_500_000;

const CONTRACT_NAME: &str = "crates.io:wbtc-mint";
const CONTRACT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Hard ceiling for `max_withdrawal_fee_sat` (F5 / 2026-08-04). Without this,
/// UpdateConfig could set fee ≥ every pending amount and fulfill with paid_to_dest=0.
const MAX_WITHDRAWAL_FEE_HARD_CAP_SAT: u64 = 100_000;

// ── Instantiate ─────────────────────────────────────────────────────────

pub fn instantiate(
    deps: DepsMut,
    env: Env,
    _info: MessageInfo,
    msg: InstantiateMsg,
) -> Result<Response<TokenFactoryMsg>, ContractError> {
    set_contract_version(deps.storage, CONTRACT_NAME, CONTRACT_VERSION)?;

    let admin = deps.api.addr_validate(&msg.admin)?;
    // Fulfiller defaults to admin when not specified.
    let fulfiller = match &msg.fulfiller {
        Some(f) => deps.api.addr_validate(f)?,
        None => admin.clone(),
    };
    let spv_contract = deps.api.addr_validate(&msg.spv_contract)?;
    // Sanity: deposit script must be hex.
    hex::decode(&msg.deposit_script_hex).map_err(|e| {
        ContractError::Std(cosmwasm_std::StdError::generic_err(format!(
            "deposit_script_hex invalid: {}",
            e
        )))
    })?;
    // Sane confirmation requirement: refuse < 1 (would let unconfirmed txs in)
    // and warn on < 6 (the bitcoin-standard "deeply confirmed" depth) — we
    // don't reject < 6 because regtest/testnet need flexibility.
    if msg.min_confirmations == 0
        || (!msg.testnet_mode && msg.min_confirmations < MIN_MAINNET_CONFIRMATIONS)
    {
        return Err(ContractError::Std(cosmwasm_std::StdError::generic_err(
            "min_confirmations must be >= 6",
        )));
    }
    if msg.wbtc_subdenom.is_empty() {
        return Err(ContractError::Std(cosmwasm_std::StdError::generic_err(
            "wbtc_subdenom required",
        )));
    }
    if !msg.testnet_mode && msg.withdrawal_window_secs < MIN_MAINNET_WITHDRAWAL_WINDOW_SECS {
        return Err(ContractError::UnsafeMainnetConfiguration {
            reason: format!(
                "withdrawal_window_secs must be at least {}",
                MIN_MAINNET_WITHDRAWAL_WINDOW_SECS
            ),
        });
    }

    let max_deposit_sat = msg.max_deposit_sat.unwrap_or(DEFAULT_MAX_DEPOSIT_SAT);
    let max_mint_per_day_sat = msg
        .max_mint_per_day_sat
        .unwrap_or(DEFAULT_MAX_MINT_PER_DAY_SAT);
    validate_mint_caps(msg.max_bridged_sat, max_deposit_sat, max_mint_per_day_sat)?;

    CONFIG.save(
        deps.storage,
        &Config {
            admin,
            fulfiller,
            spv_contract,
            deposit_script_hex: msg.deposit_script_hex,
            min_confirmations: msg.min_confirmations,
            testnet_mode: msg.testnet_mode,
            max_bridged_sat: msg.max_bridged_sat,
            max_deposit_sat,
            max_mint_per_day_sat,
            max_withdrawal_fee_sat: enforce_withdrawal_fee_cap(msg.max_withdrawal_fee_sat)?,
            wbtc_subdenom: msg.wbtc_subdenom.clone(),
            withdrawal_window_secs: msg.withdrawal_window_secs,
            guardian: msg
                .guardian
                .as_ref()
                .map(|g| deps.api.addr_validate(g))
                .transpose()?,
        },
    )?;
    PAUSED.save(deps.storage, &false)?;
    TOTAL_MINTED_SAT.save(deps.storage, &0u64)?;
    WITHDRAWAL_SEQ.save(deps.storage, &1u64)?;
    MINT_DAY_UTC.save(deps.storage, &(env.block.time.seconds() / 86_400))?;
    MINTED_TODAY_SAT.save(deps.storage, &0)?;
    SECURITY_MIGRATION_COMPLETE.save(deps.storage, &true)?;

    // Create the tokenfactory denom now; sender (this contract) becomes its
    // admin, authorizing all later mint/burn. dungeon-1 charges no creation fee.
    Ok(Response::new()
        .add_message(CosmosMsg::Custom(TokenFactoryMsg::CreateDenom {
            subdenom: msg.wbtc_subdenom.clone(),
        }))
        .add_attribute("action", "instantiate")
        .add_attribute("admin", _info.sender.to_string())
        .add_attribute("wbtc_full_denom", full_denom(&env, &msg.wbtc_subdenom)))
}

// ── Execute dispatch ────────────────────────────────────────────────────

pub fn execute(
    deps: DepsMut,
    env: Env,
    info: MessageInfo,
    msg: ExecuteMsg,
) -> Result<Response<TokenFactoryMsg>, ContractError> {
    match msg {
        ExecuteMsg::MintFromDeposit {
            ticket_id,
            raw_tx_hex,
            merkle_proof,
            position_bits,
            block_height,
            vout,
            amount_sat,
            recipient,
        } => exec_mint(
            deps,
            env,
            info,
            ticket_id,
            raw_tx_hex,
            merkle_proof,
            position_bits,
            block_height,
            vout,
            amount_sat,
            recipient,
        ),
        ExecuteMsg::BurnForWithdrawal {
            btc_destination_address,
            btc_destination_script_hex,
        } => exec_burn(
            deps,
            env,
            info,
            btc_destination_address,
            btc_destination_script_hex,
        ),
        ExecuteMsg::MarkWithdrawalFulfilled {
            id,
            raw_tx_hex,
            merkle_proof,
            position_bits,
            block_height,
        } => exec_mark_fulfilled(
            deps,
            env,
            id,
            raw_tx_hex,
            merkle_proof,
            position_bits,
            block_height,
        ),
        ExecuteMsg::CommitWithdrawalPayout { id, raw_tx_hex } => {
            exec_commit_payout(deps, env, info, id, raw_tx_hex)
        }
        ExecuteMsg::CancelWithdrawal { id } => exec_cancel_withdrawal(deps, env, info, id),
        ExecuteMsg::FreezeWithdrawal { id } => exec_freeze_withdrawal(deps, env, info, id),
        ExecuteMsg::UnfreezeWithdrawal { id } => exec_unfreeze_withdrawal(deps, info, id),
        ExecuteMsg::RetireUnbacked {} => exec_retire_unbacked(deps, env, info),
        ExecuteMsg::SetRedeemGate {
            enabled,
            allowances,
        } => exec_set_redeem_gate(deps, info, enabled, allowances),
        ExecuteMsg::Pause {} => exec_pause(deps, info, true),
        ExecuteMsg::Unpause {} => exec_pause(deps, info, false),
        ExecuteMsg::UpdateConfig {
            spv_contract,
            deposit_script_hex,
            min_confirmations,
            max_bridged_sat,
            max_deposit_sat,
            max_mint_per_day_sat,
            max_withdrawal_fee_sat,
            admin,
            fulfiller,
            withdrawal_window_secs,
            guardian,
        } => exec_update_config(
            deps,
            info,
            spv_contract,
            deposit_script_hex,
            min_confirmations,
            max_bridged_sat,
            max_deposit_sat,
            max_mint_per_day_sat,
            max_withdrawal_fee_sat,
            admin,
            fulfiller,
            withdrawal_window_secs,
            guardian,
        ),
    }
}

// ── Mint ────────────────────────────────────────────────────────────────

#[allow(clippy::too_many_arguments)]
fn exec_mint(
    deps: DepsMut,
    env: Env,
    info: MessageInfo,
    ticket_id: String,
    raw_tx_hex: String,
    merkle_proof: Vec<String>,
    position_bits: u32,
    block_height: u32,
    vout: u32,
    amount_sat: u64,
    recipient: String,
) -> Result<Response<TokenFactoryMsg>, ContractError> {
    if PAUSED.load(deps.storage)? {
        return Err(ContractError::Paused {});
    }
    let cfg = CONFIG.load(deps.storage)?;

    // AUTHORISATION. This entry point used to ignore its caller entirely, which
    // the 2026-07-25 audit flagged as front-runnable: `recipient` is caller-
    // supplied, so anyone watching Bitcoin could prove someone else's deposit
    // and name themselves. It also let the 2026-08-01 attacker mint directly
    // once they had a forged header. Only the relayer/fulfiller or admin — the
    // parties that legitimately submit deposits — may mint.
    if info.sender != cfg.fulfiller {
        return Err(ContractError::Unauthorized {});
    }
    if ticket_id.is_empty()
        || ticket_id.len() > 128
        || !ticket_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(ContractError::InvalidTicketId {});
    }
    if amount_sat == 0 || amount_sat > cfg.max_deposit_sat {
        return Err(ContractError::DepositCapExceeded {
            amount_sat,
            cap_sat: cfg.max_deposit_sat,
        });
    }

    let recipient = deps.api.addr_validate(&recipient)?;

    // Parse the raw tx — caller can't lie about contents because we hash it
    // and verify against the SPV merkle proof in the next step.
    let raw = hex::decode(raw_tx_hex.trim()).map_err(|e| ContractError::InvalidTx {
        reason: format!("hex decode: {}", e),
    })?;
    let parsed = parse_tx(&raw)?;
    let tx_id_hex = hex::encode(parsed.txid);

    // Idempotency guard: same tx mints exactly once, ever.
    if PROCESSED_TXS.has(deps.storage, tx_id_hex.clone()) {
        return Err(ContractError::TxAlreadyProcessed { tx_id: tx_id_hex });
    }
    if PROCESSED_OUTPOINTS.has(deps.storage, (tx_id_hex.clone(), vout)) {
        return Err(ContractError::OutpointAlreadyProcessed {
            tx_id: tx_id_hex,
            vout,
        });
    }
    // Withdrawal payouts also pay custody change to deposit_script. Never mint
    // from a tx already recorded as fulfilling a withdrawal.
    // Committed (pre-broadcast) payouts are rejected too, so the change of an
    // in-flight withdrawal cannot be minted before MarkWithdrawalFulfilled.
    if FULFILLED_BTC_TXIDS.has(deps.storage, tx_id_hex.clone())
        || PAYOUT_COMMITMENTS.has(deps.storage, tx_id_hex.clone())
    {
        return Err(ContractError::TxAlreadyProcessed { tx_id: tx_id_hex });
    }

    // SPV: confirm tx_id is included in the block at block_height.
    let spv_resp: btc_spv_light_client::msg::VerifyTxInclusionResponse =
        deps.querier.query(&QueryRequest::Wasm(WasmQuery::Smart {
            contract_addr: cfg.spv_contract.to_string(),
            msg: to_json_binary(&btc_spv_light_client::msg::QueryMsg::VerifyTxInclusion {
                tx_id_hex: tx_id_hex.clone(),
                merkle_proof,
                position_bits,
                block_height,
            })?,
        }))?;
    if !spv_resp.valid {
        return Err(ContractError::SpvVerificationFailed {});
    }

    // Confirmation depth gate (defends against shallow reorgs).
    let tip_resp: btc_spv_light_client::msg::ChainTipResponse =
        deps.querier.query(&QueryRequest::Wasm(WasmQuery::Smart {
            contract_addr: cfg.spv_contract.to_string(),
            msg: to_json_binary(&btc_spv_light_client::msg::QueryMsg::ChainTip {})?,
        }))?;
    let depth = tip_resp
        .tip_height
        .saturating_sub(block_height)
        .saturating_add(1);
    if depth < cfg.min_confirmations {
        return Err(ContractError::InsufficientConfirmations {
            tip: tip_resp.tip_height,
            block: block_height,
            actual: depth,
            required: cfg.min_confirmations,
        });
    }

    // Credit EXACTLY ONE output, named by `vout`, and require its value to
    // equal the claimed `amount_sat` exactly.
    //
    // This deliberately does NOT sum matching outputs. Summing meant a tx
    // carrying two deposits was credited wholly to whichever ticket was
    // presented first. Together with the (txid, vout) entry in
    // PROCESSED_OUTPOINTS, one-output-per-mint makes each deposit independently
    // mintable and independently replay-proof.
    let deposit_script = hex::decode(&cfg.deposit_script_hex).map_err(|e| {
        ContractError::Std(cosmwasm_std::StdError::generic_err(format!(
            "deposit_script_hex (stored) invalid: {}",
            e
        )))
    })?;
    let output = parsed
        .outputs
        .get(vout as usize)
        .ok_or(ContractError::OutputIndexOutOfRange { vout })?;
    if output.script_pubkey != deposit_script || output.value_sat != amount_sat {
        return Err(ContractError::DepositOutputMismatch {
            vout,
            expected: amount_sat,
            found: output.value_sat,
        });
    }

    let day = env.block.time.seconds() / 86_400;
    let stored_day = MINT_DAY_UTC.may_load(deps.storage)?.unwrap_or(day);
    let minted_today = if stored_day == day {
        MINTED_TODAY_SAT.may_load(deps.storage)?.unwrap_or(0)
    } else {
        0
    };
    let new_minted_today = minted_today
        .checked_add(amount_sat)
        .ok_or(ContractError::AmountOverflow {})?;
    if new_minted_today > cfg.max_mint_per_day_sat {
        return Err(ContractError::DailyMintCapExceeded {
            minted_today_sat: minted_today,
            amount_sat,
            cap_sat: cfg.max_mint_per_day_sat,
        });
    }

    // Cap check.
    let total = TOTAL_MINTED_SAT.load(deps.storage)?;
    let new_total = total
        .checked_add(amount_sat)
        .ok_or(ContractError::AmountOverflow {})?;
    if new_total > cfg.max_bridged_sat {
        return Err(ContractError::BridgeCapExceeded {
            minted_sat: total,
            amount_sat,
            cap_sat: cfg.max_bridged_sat,
        });
    }

    // Commit state BEFORE the (eventual) tokenfactory mint msg.
    PROCESSED_OUTPOINTS.save(deps.storage, (tx_id_hex.clone(), vout), &())?;
    TOTAL_MINTED_SAT.save(deps.storage, &new_total)?;
    MINT_DAY_UTC.save(deps.storage, &day)?;
    MINTED_TODAY_SAT.save(deps.storage, &new_minted_today)?;
    // Deposit entitlement: always credit the recipient. With redeem_gated on,
    // burn would otherwise reject the freshly minted tokens (no SetRedeemGate
    // round-trip). Always — not only when gated — so enabling the gate later
    // cannot brick holders who deposited while it was off.
    credit_redeem_allowance(deps.storage, &recipient, amount_sat)?;

    // Emits a real TokenFactoryMsg::MintTokens — this contract is the denom
    // admin and issues the tokens itself. State above is committed BEFORE the
    // message so a failed mint reverts the whole tx rather than leaving the
    // outpoint marked processed with nothing minted.
    let denom = full_denom(&env, &cfg.wbtc_subdenom);
    let mint_msg = build_tokenfactory_mint(&denom, amount_sat, recipient.as_str());

    Ok(Response::new()
        .add_message(mint_msg)
        .add_attribute("action", "mint_from_deposit")
        .add_attribute("ticket_id", ticket_id)
        .add_attribute("tx_id", tx_id_hex)
        .add_attribute("vout", vout.to_string())
        .add_attribute("amount_sat", amount_sat.to_string())
        .add_attribute("block_height", block_height.to_string())
        .add_attribute("depth", depth.to_string())
        .add_attribute("recipient", recipient.to_string())
        .add_attribute("denom", denom)
        .add_attribute("total_minted_sat", new_total.to_string())
        .add_attribute("redeem_allowance_credited", amount_sat.to_string()))
}

// ── Burn ────────────────────────────────────────────────────────────────

fn exec_burn(
    deps: DepsMut,
    env: Env,
    info: MessageInfo,
    btc_destination_address: String,
    btc_destination_script_hex: String,
) -> Result<Response<TokenFactoryMsg>, ContractError> {
    if PAUSED.load(deps.storage)? {
        return Err(ContractError::Paused {});
    }
    let cfg = CONFIG.load(deps.storage)?;
    let denom = full_denom(&env, &cfg.wbtc_subdenom);

    // Validate funds: exactly one denom matching wBTC, amount > 0.
    if info.funds.len() != 1 || info.funds[0].denom != denom || info.funds[0].amount.is_zero() {
        return Err(ContractError::InvalidBurn {});
    }
    let amount: Uint128 = info.funds[0].amount;
    let amount_sat: u64 = amount
        .u128()
        .try_into()
        .map_err(|_| ContractError::AmountOverflow {})?;

    if !cfg.testnet_mode && !(MIN_WITHDRAWAL_SAT..=MAX_WITHDRAWAL_SAT).contains(&amount_sat) {
        return Err(ContractError::WithdrawalAmountOutOfRange {
            amount_sat,
            min_sat: MIN_WITHDRAWAL_SAT,
            max_sat: MAX_WITHDRAWAL_SAT,
        });
    }

    // Bound aggregate daily outflow independently from mint/supply accounting.
    // Count accepted requests, not fulfilled transactions, and do not refund
    // the bucket on cancellation; otherwise burn/cancel loops reset the limit.
    let day = env.block.time.seconds() / 86_400;
    let stored_day = WITHDRAW_DAY_UTC.may_load(deps.storage)?.unwrap_or(day);
    let withdrawn_today = if stored_day == day {
        WITHDRAWN_TODAY_SAT.may_load(deps.storage)?.unwrap_or(0)
    } else {
        0
    };
    let new_withdrawn_today = withdrawn_today
        .checked_add(amount_sat)
        .ok_or(ContractError::AmountOverflow {})?;
    if !cfg.testnet_mode && new_withdrawn_today > MAX_WITHDRAWAL_PER_DAY_SAT {
        return Err(ContractError::DailyWithdrawalCapExceeded {
            withdrawn_today_sat: withdrawn_today,
            amount_sat,
            cap_sat: MAX_WITHDRAWAL_PER_DAY_SAT,
        });
    }

    // REDEMPTION GATE — see state::REDEEM_ALLOWANCE. When enabled, only
    // addresses with a documented deposit may withdraw, and only up to what
    // they deposited. This is what stops ~17.6M sat of forged claims racing
    // genuine depositors for a 19.5M sat vault.
    let mut allowance_consumed_sat = 0u64;
    if REDEEM_GATED.may_load(deps.storage)?.unwrap_or(false) {
        let allowance = REDEEM_ALLOWANCE
            .may_load(deps.storage, &info.sender)?
            .unwrap_or(0);
        if amount_sat > allowance {
            return Err(ContractError::RedemptionNotAllowed {
                requested: amount_sat,
                allowance,
            });
        }
        REDEEM_ALLOWANCE.save(deps.storage, &info.sender, &(allowance - amount_sat))?;
        allowance_consumed_sat = amount_sat;
    }

    // Parse the real Bitcoin address and derive its canonical scriptPubKey.
    // Production accepts mainnet only; testnet deployments may use any network.
    let canonical_script = script_pubkey_for_address(
        btc_destination_address.trim(),
        !cfg.testnet_mode,
    )
    .map_err(|_| ContractError::InvalidBtcDestination {})?;
    // Both fields must identify the same output. FROST and fulfillment can no
    // longer disagree about where the Bitcoin is sent.
    let script_bytes = hex::decode(btc_destination_script_hex.trim()).map_err(|e| {
        ContractError::InvalidDestinationScript {
            reason: format!("hex: {e}"),
        }
    })?;
    if script_bytes.is_empty() {
        return Err(ContractError::InvalidDestinationScript {
            reason: "empty script".into(),
        });
    }
    if script_bytes != canonical_script {
        return Err(ContractError::DestinationScriptMismatch {});
    }

    // Decrement total_minted (frees cap headroom).
    let total = TOTAL_MINTED_SAT.load(deps.storage)?;
    let new_total = total
        .checked_sub(amount_sat)
        .ok_or(ContractError::CounterUnderflow {
            tracked_sat: total,
            burn_sat: amount_sat,
        })?;
    TOTAL_MINTED_SAT.save(deps.storage, &new_total)?;

    // Record the withdrawal on-chain so the FROST federation has a durable,
    // queryable, idempotent work item — NOT just a fire-and-forget event.
    let id = WITHDRAWAL_SEQ.load(deps.storage)?;
    WITHDRAWAL_SEQ.save(deps.storage, &(id + 1))?;
    let withdrawal = Withdrawal {
        id,
        burner: info.sender.clone(),
        amount_sat,
        btc_destination_address: btc_destination_address.clone(),
        btc_destination_script: btc_destination_script_hex.trim().to_lowercase(),
        requested_at_height: env.block.height,
        status: WithdrawalStatus::Pending,
        btc_txid: None,
        // Catch-window: cannot be fulfilled until now + window. 0 window =
        // None = immediately fulfillable (legacy behaviour).
        unlock_at: if cfg.withdrawal_window_secs > 0 {
            Some(env.block.time.plus_seconds(cfg.withdrawal_window_secs))
        } else {
            None
        },
        payout_txid: None,
        allowance_consumed_sat,
    };
    WITHDRAWALS.save(deps.storage, id, &withdrawal)?;
    WITHDRAW_DAY_UTC.save(deps.storage, &day)?;
    WITHDRAWN_TODAY_SAT.save(deps.storage, &new_withdrawn_today)?;

    // Burn the wBTC the user attached (now held by this contract) via the
    // tokenfactory binding. The withdrawal record above is what the FROST
    // federation fulfills; this destroys the bridged token supply.
    let burn_msg = build_tokenfactory_burn(&denom, amount_sat, env.contract.address.as_str());

    Ok(Response::new()
        .add_message(burn_msg)
        .add_attribute("action", "burn_for_withdrawal")
        .add_attribute("withdrawal_id", id.to_string())
        .add_attribute("burner", info.sender.to_string())
        .add_attribute("amount_sat", amount_sat.to_string())
        .add_attribute("btc_destination_address", btc_destination_address.clone())
        .add_attribute("denom", denom)
        .add_attribute("total_minted_sat", new_total.to_string())
        .add_attribute("withdrawal_request", "queued"))
}

// ── Withdrawal lifecycle (FROST coordinator side) ───────────────────────

/// PERMISSIONLESS + SPV-self-verifying. Anyone may prove a withdrawal was paid
/// by submitting the actual BTC tx + its SPV inclusion proof. The submitter
/// can't lie: we derive the txid, verify inclusion+depth against the SPV light
/// client, and validate the outputs against the recorded withdrawal.
#[allow(clippy::too_many_arguments)]
fn exec_mark_fulfilled(
    deps: DepsMut,
    env: Env,
    id: u64,
    raw_tx_hex: String,
    merkle_proof: Vec<String>,
    position_bits: u32,
    block_height: u32,
) -> Result<Response<TokenFactoryMsg>, ContractError> {
    let cfg = CONFIG.load(deps.storage)?;

    // Load + ensure Pending FIRST (cheap; no SPV needed for these rejections).
    let mut w = WITHDRAWALS
        .may_load(deps.storage, id)?
        .ok_or(ContractError::WithdrawalNotFound { id })?;
    // A frozen withdrawal was challenged — block fulfillment with a precise
    // error (distinct from the generic not-pending) so the relayer/UI is clear.
    if w.status == WithdrawalStatus::Frozen {
        return Err(ContractError::WithdrawalFrozen { id });
    }
    if w.status != WithdrawalStatus::Pending {
        return Err(ContractError::WithdrawalNotPending {
            id,
            status: format!("{:?}", w.status),
        });
    }
    // Catch-window: cannot fulfill until the challenge window has elapsed. This
    // is what makes a freeze meaningful — there is a guaranteed gap between
    // request and payout during which fraud can be stopped before BTC moves.
    if let Some(unlock_at) = w.unlock_at {
        if env.block.time < unlock_at {
            return Err(ContractError::WithdrawalInChallengeWindow {
                id,
                now: env.block.time.seconds(),
                unlock_at: unlock_at.seconds(),
            });
        }
    }

    // Parse the withdrawal tx; derive its txid (hashed + SPV-verified below).
    let raw = hex::decode(raw_tx_hex.trim()).map_err(|e| ContractError::InvalidTx {
        reason: format!("hex decode: {}", e),
    })?;
    let parsed = parse_tx(&raw)?;
    let tx_id_hex = hex::encode(parsed.txid);

    // Only the payout committed before broadcast may settle this request. This
    // kills replay of an older Bitcoin payment with the same address + amount.
    match w.payout_txid.as_deref() {
        None => return Err(ContractError::PayoutNotCommitted { id }),
        Some(c) if c != tx_id_hex => {
            return Err(ContractError::PayoutTxidMismatch { id, txid: tx_id_hex })
        }
        Some(_) => {}
    }

    // A given BTC payment fulfills at most one withdrawal.
    if let Some(other) = FULFILLED_BTC_TXIDS.may_load(deps.storage, tx_id_hex.clone())? {
        return Err(ContractError::BtcTxidAlreadyUsed {
            txid: format!("{} (already used by withdrawal {})", tx_id_hex, other),
        });
    }

    // SPV: the tx must be included + deeply confirmed on Bitcoin.
    let spv_resp: btc_spv_light_client::msg::VerifyTxInclusionResponse =
        deps.querier.query(&QueryRequest::Wasm(WasmQuery::Smart {
            contract_addr: cfg.spv_contract.to_string(),
            msg: to_json_binary(&btc_spv_light_client::msg::QueryMsg::VerifyTxInclusion {
                tx_id_hex: tx_id_hex.clone(),
                merkle_proof,
                position_bits,
                block_height,
            })?,
        }))?;
    if !spv_resp.valid {
        return Err(ContractError::SpvVerificationFailed {});
    }
    let tip_resp: btc_spv_light_client::msg::ChainTipResponse =
        deps.querier.query(&QueryRequest::Wasm(WasmQuery::Smart {
            contract_addr: cfg.spv_contract.to_string(),
            msg: to_json_binary(&btc_spv_light_client::msg::QueryMsg::ChainTip {})?,
        }))?;
    let depth = tip_resp
        .tip_height
        .saturating_sub(block_height)
        .saturating_add(1);
    if depth < cfg.min_confirmations {
        return Err(ContractError::InsufficientConfirmations {
            tip: tip_resp.tip_height,
            block: block_height,
            actual: depth,
            required: cfg.min_confirmations,
        });
    }

    // Validate the outputs: recipient paid the recorded amount (minus ≤ fee),
    // every other output is custody change, NO third-party output.
    let custody_script = hex::decode(&cfg.deposit_script_hex).map_err(|e| {
        ContractError::Std(cosmwasm_std::StdError::generic_err(format!(
            "deposit_script_hex (stored) invalid: {}",
            e
        )))
    })?;
    let dest_script = hex::decode(&w.btc_destination_script).map_err(|e| {
        ContractError::InvalidDestinationScript {
            reason: format!("stored hex: {e}"),
        }
    })?;
    validate_withdrawal_outputs(
        &parsed.outputs,
        &dest_script,
        &custody_script,
        w.amount_sat,
        cfg.max_withdrawal_fee_sat,
    )?;

    // Settle.
    w.status = WithdrawalStatus::Fulfilled;
    w.btc_txid = Some(tx_id_hex.clone());
    WITHDRAWALS.save(deps.storage, id, &w)?;
    FULFILLED_BTC_TXIDS.save(deps.storage, tx_id_hex.clone(), &id)?;
    // Structural remint kill: custody change on this payout looks like a
    // deposit. Mark the whole tx + every custody outpoint unmintable.
    deny_withdrawal_change_as_deposits(
        deps.storage,
        &tx_id_hex,
        &parsed.outputs,
        &custody_script,
    )?;

    Ok(Response::new()
        .add_attribute("action", "mark_withdrawal_fulfilled")
        .add_attribute("withdrawal_id", id.to_string())
        .add_attribute("btc_txid", tx_id_hex)
        .add_attribute("amount_sat", w.amount_sat.to_string())
        .add_attribute("burner", w.burner.to_string()))
}

/// Pre-broadcast payout commitment (audit F-cfa56e1e35 / F-07d21aa5dd /
/// F-bd04ba51fd). The authorized signing workflow registers the exact payout
/// tx BEFORE broadcasting it. Outputs are validated here, so a committed txid
/// is always a well-formed payout of this withdrawal.
///
/// ponytail: one commitment per withdrawal, immutable. A stuck tx that needs an
/// RBF replacement requires a migration; add a guarded re-commit if that bites.
fn exec_commit_payout(
    deps: DepsMut,
    env: Env,
    info: MessageInfo,
    id: u64,
    raw_tx_hex: String,
) -> Result<Response<TokenFactoryMsg>, ContractError> {
    let cfg = CONFIG.load(deps.storage)?;
    if info.sender != cfg.fulfiller && info.sender != cfg.admin {
        return Err(ContractError::Unauthorized {});
    }
    let mut w = WITHDRAWALS
        .may_load(deps.storage, id)?
        .ok_or(ContractError::WithdrawalNotFound { id })?;
    if w.status != WithdrawalStatus::Pending {
        return Err(ContractError::WithdrawalNotPending {
            id,
            status: format!("{:?}", w.status),
        });
    }
    // Only after the challenge window: from then on the request can no longer
    // be frozen or cancelled, so a commitment never outlives its withdrawal.
    if let Some(unlock_at) = w.unlock_at {
        if env.block.time < unlock_at {
            return Err(ContractError::WithdrawalInChallengeWindow {
                id,
                now: env.block.time.seconds(),
                unlock_at: unlock_at.seconds(),
            });
        }
    }
    if w.payout_txid.is_some() {
        return Err(ContractError::PayoutAlreadyCommitted { id });
    }
    let raw = hex::decode(raw_tx_hex.trim()).map_err(|e| ContractError::InvalidTx {
        reason: format!("hex decode: {}", e),
    })?;
    let parsed = parse_tx(&raw)?;
    let tx_id_hex = hex::encode(parsed.txid);
    if FULFILLED_BTC_TXIDS.has(deps.storage, tx_id_hex.clone())
        || PAYOUT_COMMITMENTS.has(deps.storage, tx_id_hex.clone())
    {
        return Err(ContractError::BtcTxidAlreadyUsed { txid: tx_id_hex });
    }
    let custody_script = hex::decode(&cfg.deposit_script_hex).map_err(|e| {
        ContractError::Std(cosmwasm_std::StdError::generic_err(format!(
            "deposit_script_hex (stored) invalid: {}",
            e
        )))
    })?;
    let dest_script = hex::decode(&w.btc_destination_script).map_err(|e| {
        ContractError::InvalidDestinationScript {
            reason: format!("stored hex: {e}"),
        }
    })?;
    validate_withdrawal_outputs(
        &parsed.outputs,
        &dest_script,
        &custody_script,
        w.amount_sat,
        cfg.max_withdrawal_fee_sat,
    )?;

    w.payout_txid = Some(tx_id_hex.clone());
    WITHDRAWALS.save(deps.storage, id, &w)?;
    PAYOUT_COMMITMENTS.save(deps.storage, tx_id_hex.clone(), &id)?;
    deny_withdrawal_change_as_deposits(deps.storage, &tx_id_hex, &parsed.outputs, &custody_script)?;

    Ok(Response::new()
        .add_attribute("action", "commit_withdrawal_payout")
        .add_attribute("withdrawal_id", id.to_string())
        .add_attribute("btc_txid", tx_id_hex))
}

/// Withdrawal change returns to `custody_script` — the same script mint treats
/// as a deposit. Mark the payout tx and every custody output processed so
/// change cannot be reminted. Callers must already have validated outputs.

/// Credit deposit-backed redemption entitlement. Mint always credits so a later
/// SetRedeemGate(true) cannot brick honest holders. Cancel credits only when
/// the gate was on (mirroring burn's consume). Saturating add: never reduce an
/// admin-raised allowance.
fn credit_redeem_allowance(
    storage: &mut dyn Storage,
    addr: &Addr,
    amount_sat: u64,
) -> Result<(), ContractError> {
    let current = REDEEM_ALLOWANCE.may_load(storage, addr)?.unwrap_or(0);
    REDEEM_ALLOWANCE.save(storage, addr, &current.saturating_add(amount_sat))?;
    Ok(())
}

fn deny_withdrawal_change_as_deposits(
    storage: &mut dyn Storage,
    tx_id_hex: &str,
    outputs: &[crate::btc_tx::TxOutput],
    custody_script: &[u8],
) -> Result<(), ContractError> {
    PROCESSED_TXS.save(storage, tx_id_hex.to_string(), &())?;
    for (i, out) in outputs.iter().enumerate() {
        if out.script_pubkey.as_slice() == custody_script {
            PROCESSED_OUTPOINTS.save(storage, (tx_id_hex.to_string(), i as u32), &())?;
        }
    }
    Ok(())
}

/// Validate a withdrawal tx's outputs against the recorded withdrawal:
///   - sum paid to `dest_script` must be in `[amount - max_fee, amount]`
///   - EVERY other output must pay `custody_script` (change back to the vault)
///   - any output to a third script ⇒ reject (value leaving custody to a
///     non-recipient is theft dressed as a fulfillment)
///
/// This is the security-critical invariant — exhaustively unit-tested.
fn validate_withdrawal_outputs(
    outputs: &[crate::btc_tx::TxOutput],
    dest_script: &[u8],
    custody_script: &[u8],
    amount_sat: u64,
    max_fee_sat: u64,
) -> Result<(), ContractError> {
    let mut paid_to_dest: u64 = 0;
    for out in outputs {
        if out.script_pubkey.as_slice() == dest_script {
            paid_to_dest = paid_to_dest
                .checked_add(out.value_sat)
                .ok_or(ContractError::AmountOverflow {})?;
        } else if out.script_pubkey.as_slice() == custody_script {
            // change back to custody — allowed
        } else {
            return Err(ContractError::OutputToUnknownScript {});
        }
    }
    // F5: never allow an all-custody consolidation (or fee ≥ amount) to burn a
    // user's claim while paying them nothing.
    if paid_to_dest == 0 {
        return Err(ContractError::WithdrawalZeroPayout {});
    }
    let min_pay = amount_sat.saturating_sub(max_fee_sat).max(1);
    if paid_to_dest < min_pay || paid_to_dest > amount_sat {
        return Err(ContractError::WithdrawalAmountMismatch {
            paid: paid_to_dest,
            expected: amount_sat,
            max_fee: max_fee_sat,
        });
    }
    Ok(())
}

fn enforce_withdrawal_fee_cap(fee: u64) -> Result<u64, ContractError> {
    if fee > MAX_WITHDRAWAL_FEE_HARD_CAP_SAT {
        return Err(ContractError::WithdrawalFeeCapExceeded {
            fee,
            cap: MAX_WITHDRAWAL_FEE_HARD_CAP_SAT,
        });
    }
    Ok(fee)
}

fn exec_cancel_withdrawal(
    deps: DepsMut,
    env: Env,
    info: MessageInfo,
    id: u64,
) -> Result<Response<TokenFactoryMsg>, ContractError> {
    let cfg = CONFIG.load(deps.storage)?;
    if info.sender != cfg.admin {
        return Err(ContractError::Unauthorized {});
    }
    let mut w = WITHDRAWALS
        .may_load(deps.storage, id)?
        .ok_or(ContractError::WithdrawalNotFound { id })?;
    // Cancel is valid on Pending OR Frozen (the resolution path for a frozen,
    // confirmed-fraudulent withdrawal → refund the burner + restore cap).
    if w.status != WithdrawalStatus::Pending && w.status != WithdrawalStatus::Frozen {
        return Err(ContractError::WithdrawalNotPending {
            id,
            status: format!("{:?}", w.status),
        });
    }

    // Frozen means the guardian stopped the request before it became signable.
    // A still-Pending request may be refunded only before its unlock deadline.
    // At/after unlock a threshold-signed Bitcoin transaction may already exist,
    // so reminting would create a BTC + wBTC double claim.
    if w.status == WithdrawalStatus::Pending {
        let unlock_at = w.unlock_at.ok_or(ContractError::WithdrawalCancellationClosed {
            id,
            now: env.block.time.seconds(),
            unlock_at: 0,
        })?;
        if env.block.time >= unlock_at {
            return Err(ContractError::WithdrawalCancellationClosed {
                id,
                now: env.block.time.seconds(),
                unlock_at: unlock_at.seconds(),
            });
        }
    }

    // Restore the cap headroom the burn freed (the BTC was never sent out) and
    // re-mint the burner's wBTC — the response below emits a real
    // TokenFactoryMsg::MintTokens back to `w.burner`, so a cancel makes them
    // whole rather than leaving them owed.
    //
    // Also give back the redemption entitlement that exec_burn consumed when
    // REDEEM_GATED is on. Without this the burner gets their tokens back but
    // cannot burn them again — made whole in tokens, silently locked out in
    // allowance (audit F7). Saturating: an allowance raised by the admin since
    // the burn must never be reduced by a refund.
    // Restore exactly what the burn consumed (recorded on the withdrawal), never
    // inferred from the gate's CURRENT state (audit F-5a3040bb1d).
    if w.allowance_consumed_sat > 0 {
        credit_redeem_allowance(deps.storage, &w.burner, w.allowance_consumed_sat)?;
    }
    let total = TOTAL_MINTED_SAT.load(deps.storage)?;
    let new_total = total
        .checked_add(w.amount_sat)
        .ok_or(ContractError::AmountOverflow {})?;
    if new_total > cfg.max_bridged_sat {
        return Err(ContractError::BridgeCapExceeded {
            minted_sat: total,
            amount_sat: w.amount_sat,
            cap_sat: cfg.max_bridged_sat,
        });
    }
    TOTAL_MINTED_SAT.save(deps.storage, &new_total)?;

    w.status = WithdrawalStatus::Cancelled;
    WITHDRAWALS.save(deps.storage, id, &w)?;

    let denom = full_denom(&env, &cfg.wbtc_subdenom);
    Ok(Response::new()
        .add_message(build_tokenfactory_mint(
            &denom,
            w.amount_sat,
            w.burner.as_str(),
        ))
        .add_attribute("action", "cancel_withdrawal")
        .add_attribute("withdrawal_id", id.to_string())
        .add_attribute("refund_to", w.burner.to_string())
        .add_attribute("refund_sat", w.amount_sat.to_string())
        .add_attribute("total_minted_sat", new_total.to_string()))
}

// ── Catch-window: freeze / unfreeze ─────────────────────────────────────

/// Freeze authority = `admin` OR `config.guardian`. Returns Unauthorized
/// otherwise.
fn assert_freeze_authority(cfg: &Config, sender: &cosmwasm_std::Addr) -> Result<(), ContractError> {
    let ok = *sender == cfg.admin || cfg.guardian.as_ref().is_some_and(|g| g == sender);
    if ok {
        Ok(())
    } else {
        Err(ContractError::Unauthorized {})
    }
}

/// Freeze a Pending withdrawal during its challenge window. Idempotent-safe:
/// only a Pending withdrawal can be frozen (already-fulfilled/cancelled reject).
fn exec_freeze_withdrawal(
    deps: DepsMut,
    env: Env,
    info: MessageInfo,
    id: u64,
) -> Result<Response<TokenFactoryMsg>, ContractError> {
    let cfg = CONFIG.load(deps.storage)?;
    assert_freeze_authority(&cfg, &info.sender)?;

    let mut w = WITHDRAWALS
        .may_load(deps.storage, id)?
        .ok_or(ContractError::WithdrawalNotFound { id })?;
    if w.status != WithdrawalStatus::Pending {
        return Err(ContractError::WithdrawalNotPending {
            id,
            status: format!("{:?}", w.status),
        });
    }
    let unlock_at = w.unlock_at.ok_or(ContractError::WithdrawalFreezeWindowClosed {
        id,
        now: env.block.time.seconds(),
        unlock_at: 0,
    })?;
    if env.block.time >= unlock_at {
        return Err(ContractError::WithdrawalFreezeWindowClosed {
            id,
            now: env.block.time.seconds(),
            unlock_at: unlock_at.seconds(),
        });
    }
    w.status = WithdrawalStatus::Frozen;
    WITHDRAWALS.save(deps.storage, id, &w)?;
    Ok(Response::new()
        .add_attribute("action", "freeze_withdrawal")
        .add_attribute("withdrawal_id", id.to_string())
        .add_attribute("by", info.sender.to_string()))
}

/// Lift a freeze (false alarm) → back to Pending. The original `unlock_at` is
/// preserved, so freezing does NOT reset/extend the window.
fn exec_unfreeze_withdrawal(
    deps: DepsMut,
    info: MessageInfo,
    id: u64,
) -> Result<Response<TokenFactoryMsg>, ContractError> {
    let cfg = CONFIG.load(deps.storage)?;
    // The guardian is intentionally freeze-only. A compromised watcher can
    // stop value flow but cannot clear its own challenge and release BTC.
    if info.sender != cfg.admin {
        return Err(ContractError::Unauthorized {});
    }

    let mut w = WITHDRAWALS
        .may_load(deps.storage, id)?
        .ok_or(ContractError::WithdrawalNotFound { id })?;
    if w.status != WithdrawalStatus::Frozen {
        return Err(ContractError::WithdrawalNotPending {
            id,
            status: format!("{:?}", w.status),
        });
    }
    w.status = WithdrawalStatus::Pending;
    WITHDRAWALS.save(deps.storage, id, &w)?;
    Ok(Response::new()
        .add_attribute("action", "unfreeze_withdrawal")
        .add_attribute("withdrawal_id", id.to_string())
        .add_attribute("by", info.sender.to_string()))
}

// ── Admin: pause + config ───────────────────────────────────────────────

/// Burn wBTC with NO withdrawal leg. See `ExecuteMsg::RetireUnbacked`.
/// Intentionally NOT gated on PAUSED — cleaning up counterfeit supply must be
/// possible during the halt that the counterfeit caused.
fn exec_retire_unbacked(
    deps: DepsMut,
    env: Env,
    info: MessageInfo,
) -> Result<Response<TokenFactoryMsg>, ContractError> {
    let cfg = CONFIG.load(deps.storage)?;
    if info.sender != cfg.admin {
        return Err(ContractError::Unauthorized {});
    }
    let denom = full_denom(&env, &cfg.wbtc_subdenom);
    if info.funds.len() != 1 || info.funds[0].denom != denom || info.funds[0].amount.is_zero() {
        return Err(ContractError::InvalidBurn {});
    }
    let amount_sat: u64 = info.funds[0]
        .amount
        .u128()
        .try_into()
        .map_err(|_| ContractError::AmountOverflow {})?;

    // Free the cap counter by the same amount we destroy, so retiring
    // counterfeit doesn't permanently consume honest bridge headroom.
    let total = TOTAL_MINTED_SAT.load(deps.storage)?;
    let new_total = total
        .checked_sub(amount_sat)
        .ok_or(ContractError::CounterUnderflow {
            tracked_sat: total,
            burn_sat: amount_sat,
        })?;
    TOTAL_MINTED_SAT.save(deps.storage, &new_total)?;

    Ok(Response::new()
        .add_message(build_tokenfactory_burn(
            &denom,
            amount_sat,
            env.contract.address.as_str(),
        ))
        .add_attribute("action", "retire_unbacked")
        .add_attribute("burned_sat", amount_sat.to_string())
        .add_attribute("total_minted_sat", new_total.to_string()))
}

fn exec_pause(
    deps: DepsMut,
    info: MessageInfo,
    paused: bool,
) -> Result<Response<TokenFactoryMsg>, ContractError> {
    let cfg = CONFIG.load(deps.storage)?;
    // The fulfiller may trigger the circuit breaker but only the admin can
    // reopen value flow.
    if !(info.sender == cfg.admin || (paused && info.sender == cfg.fulfiller)) {
        return Err(ContractError::Unauthorized {});
    }
    if !paused
        && !SECURITY_MIGRATION_COMPLETE
            .may_load(deps.storage)?
            .unwrap_or(false)
    {
        return Err(ContractError::SecurityMigrationIncomplete {});
    }
    if !paused && !cfg.testnet_mode {
        if cfg.withdrawal_window_secs < MIN_MAINNET_WITHDRAWAL_WINDOW_SECS {
            return Err(ContractError::UnsafeMainnetConfiguration {
                reason: format!(
                    "withdrawal_window_secs must be at least {}",
                    MIN_MAINNET_WITHDRAWAL_WINDOW_SECS
                ),
            });
        }
        if cfg.admin == cfg.fulfiller {
            return Err(ContractError::UnsafeMainnetConfiguration {
                reason: "admin and fulfiller must be different addresses".into(),
            });
        }
        // Soft-open posture: mainnet must stay redeem-gated while live.
        // Otherwise forged / unbacked wBTC can race honest holders for vault BTC.
        if !REDEEM_GATED.may_load(deps.storage)?.unwrap_or(false) {
            return Err(ContractError::UnsafeMainnetConfiguration {
                reason: "redeem_gated must be true before unpausing mainnet".into(),
            });
        }
    }
    PAUSED.save(deps.storage, &paused)?;
    Ok(Response::new()
        .add_attribute("action", if paused { "pause" } else { "unpause" })
        .add_attribute("admin", info.sender.to_string()))
}

#[allow(clippy::too_many_arguments)]
fn exec_update_config(
    deps: DepsMut,
    info: MessageInfo,
    spv_contract: Option<String>,
    deposit_script_hex: Option<String>,
    min_confirmations: Option<u32>,
    max_bridged_sat: Option<u64>,
    max_deposit_sat: Option<u64>,
    max_mint_per_day_sat: Option<u64>,
    max_withdrawal_fee_sat: Option<u64>,
    admin: Option<String>,
    fulfiller: Option<String>,
    withdrawal_window_secs: Option<u64>,
    guardian: Option<String>,
) -> Result<Response<TokenFactoryMsg>, ContractError> {
    let mut cfg = CONFIG.load(deps.storage)?;
    if info.sender != cfg.admin {
        return Err(ContractError::Unauthorized {});
    }
    if !PAUSED.load(deps.storage)? {
        return Err(ContractError::ConfigUpdateRequiresPause {});
    }
    if let Some(f) = fulfiller {
        cfg.fulfiller = deps.api.addr_validate(&f)?;
    }
    if let Some(s) = spv_contract {
        cfg.spv_contract = deps.api.addr_validate(&s)?;
    }
    if let Some(s) = deposit_script_hex {
        hex::decode(&s).map_err(|e| {
            ContractError::Std(cosmwasm_std::StdError::generic_err(format!(
                "deposit_script_hex invalid: {}",
                e
            )))
        })?;
        cfg.deposit_script_hex = s;
    }
    if let Some(c) = min_confirmations {
        if c == 0 || (!cfg.testnet_mode && c < MIN_MAINNET_CONFIRMATIONS) {
            return Err(ContractError::Std(cosmwasm_std::StdError::generic_err(
                "min_confirmations must be >= 6",
            )));
        }
        cfg.min_confirmations = c;
    }
    if let Some(m) = max_bridged_sat {
        let total = TOTAL_MINTED_SAT.load(deps.storage)?;
        if m < total {
            return Err(ContractError::BridgeCapExceeded {
                minted_sat: total,
                amount_sat: 0,
                cap_sat: m,
            });
        }
        cfg.max_bridged_sat = m;
    }
    if let Some(m) = max_deposit_sat {
        cfg.max_deposit_sat = m;
    }
    if let Some(m) = max_mint_per_day_sat {
        cfg.max_mint_per_day_sat = m;
    }
    validate_mint_caps(
        cfg.max_bridged_sat,
        cfg.max_deposit_sat,
        cfg.max_mint_per_day_sat,
    )?;
    if let Some(f) = max_withdrawal_fee_sat {
        cfg.max_withdrawal_fee_sat = enforce_withdrawal_fee_cap(f)?;
    }
    if let Some(a) = admin {
        cfg.admin = deps.api.addr_validate(&a)?;
    }
    if let Some(w) = withdrawal_window_secs {
        if !cfg.testnet_mode && w < MIN_MAINNET_WITHDRAWAL_WINDOW_SECS {
            return Err(ContractError::UnsafeMainnetConfiguration {
                reason: format!(
                    "withdrawal_window_secs must be at least {}",
                    MIN_MAINNET_WITHDRAWAL_WINDOW_SECS
                ),
            });
        }
        cfg.withdrawal_window_secs = w;
    }
    if let Some(g) = guardian {
        // Empty string clears the guardian back to admin-only freeze.
        cfg.guardian = if g.trim().is_empty() {
            None
        } else {
            Some(deps.api.addr_validate(&g)?)
        };
    }
    CONFIG.save(deps.storage, &cfg)?;
    Ok(Response::new().add_attribute("action", "update_config"))
}

fn validate_mint_caps(
    max_bridged_sat: u64,
    max_deposit_sat: u64,
    max_mint_per_day_sat: u64,
) -> Result<(), ContractError> {
    if max_bridged_sat == 0
        || max_deposit_sat == 0
        || max_mint_per_day_sat == 0
        || max_deposit_sat > max_bridged_sat
        || max_mint_per_day_sat > max_bridged_sat
    {
        return Err(ContractError::Std(cosmwasm_std::StdError::generic_err(
            "mint caps must be non-zero and no greater than max_bridged_sat",
        )));
    }
    Ok(())
}

// ── Query ───────────────────────────────────────────────────────────────

pub fn query(deps: Deps, env: Env, msg: QueryMsg) -> StdResult<Binary> {
    match msg {
        QueryMsg::Config {} => to_json_binary(&query_config(deps, env)?),
        QueryMsg::Status {} => to_json_binary(&query_status(deps)?),
        QueryMsg::RedeemAllowance { address } => {
            to_json_binary(&query_redeem_allowance(deps, address)?)
        }
        QueryMsg::IsTxProcessed { tx_id_hex } => to_json_binary(&IsTxProcessedResponse {
            processed: PROCESSED_TXS.has(deps.storage, tx_id_hex),
        }),
        QueryMsg::IsOutpointProcessed { tx_id_hex, vout } => {
            to_json_binary(&IsOutpointProcessedResponse {
                processed: PROCESSED_TXS.has(deps.storage, tx_id_hex.clone())
                    || PROCESSED_OUTPOINTS.has(deps.storage, (tx_id_hex, vout)),
            })
        }
        QueryMsg::IsFulfilledTxid { btc_txid } => {
            let withdrawal_id = FULFILLED_BTC_TXIDS.may_load(deps.storage, btc_txid.clone())?;
            to_json_binary(&IsFulfilledTxidResponse {
                fulfilled: withdrawal_id.is_some(),
                withdrawal_id,
                committed_withdrawal_id: PAYOUT_COMMITMENTS.may_load(deps.storage, btc_txid)?,
            })
        }
        QueryMsg::Withdrawal { id } => to_json_binary(&WithdrawalResponse {
            withdrawal: WITHDRAWALS.may_load(deps.storage, id)?,
        }),
        QueryMsg::PendingWithdrawals { start_after, limit } => {
            to_json_binary(&query_withdrawals(
                deps,
                start_after,
                limit,
                true,
                env.block.time,
            )?)
        }
        QueryMsg::AllWithdrawals { start_after, limit } => {
            to_json_binary(&query_withdrawals(
                deps,
                start_after,
                limit,
                false,
                env.block.time,
            )?)
        }
    }
}

fn query_withdrawals(
    deps: Deps,
    start_after: Option<u64>,
    limit: Option<u32>,
    pending_only: bool,
    now: Timestamp,
) -> StdResult<WithdrawalsResponse> {
    let limit = limit.unwrap_or(DEFAULT_PAGE_LIMIT).min(MAX_PAGE_LIMIT) as usize;
    let min = start_after.map(Bound::exclusive);
    let withdrawals: Vec<Withdrawal> = WITHDRAWALS
        .range(deps.storage, min, None, Order::Ascending)
        .filter_map(|r| r.ok().map(|(_, w)| w))
        .filter(|w| {
            !pending_only
                || (w.status == WithdrawalStatus::Pending
                    && w.unlock_at.map(|unlock_at| now >= unlock_at).unwrap_or(true))
        })
        .take(limit)
        .collect();
    Ok(WithdrawalsResponse { withdrawals })
}

fn query_config(deps: Deps, env: Env) -> StdResult<ConfigResponse> {
    let cfg = CONFIG.load(deps.storage)?;
    Ok(ConfigResponse {
        admin: cfg.admin.into_string(),
        fulfiller: cfg.fulfiller.into_string(),
        spv_contract: cfg.spv_contract.into_string(),
        deposit_script_hex: cfg.deposit_script_hex,
        min_confirmations: cfg.min_confirmations,
        testnet_mode: cfg.testnet_mode,
        max_bridged_sat: cfg.max_bridged_sat,
        max_deposit_sat: cfg.max_deposit_sat,
        max_mint_per_day_sat: cfg.max_mint_per_day_sat,
        max_withdrawal_fee_sat: cfg.max_withdrawal_fee_sat,
        wbtc_subdenom: cfg.wbtc_subdenom.clone(),
        wbtc_full_denom: full_denom(&env, &cfg.wbtc_subdenom),
    })
}

fn query_status(deps: Deps) -> StdResult<StatusResponse> {
    let cfg = CONFIG.load(deps.storage)?;
    let paused = PAUSED.load(deps.storage)?;
    let total = TOTAL_MINTED_SAT.load(deps.storage)?;
    let remaining = cfg.max_bridged_sat.saturating_sub(total);
    let mint_day_utc = MINT_DAY_UTC.may_load(deps.storage)?.unwrap_or(0);
    let minted_today_sat = MINTED_TODAY_SAT.may_load(deps.storage)?.unwrap_or(0);
    let withdraw_day_utc = WITHDRAW_DAY_UTC.may_load(deps.storage)?.unwrap_or(0);
    let withdrawn_today_sat = WITHDRAWN_TODAY_SAT.may_load(deps.storage)?.unwrap_or(0);
    Ok(StatusResponse {
        paused,
        total_minted_sat: total,
        max_bridged_sat: cfg.max_bridged_sat,
        remaining_capacity_sat: remaining,
        minted_today_sat,
        mint_day_utc,
        security_migration_complete: SECURITY_MIGRATION_COMPLETE
            .may_load(deps.storage)?
            .unwrap_or(false),
        redeem_gated: REDEEM_GATED.may_load(deps.storage)?.unwrap_or(false),
        min_withdrawal_sat: MIN_WITHDRAWAL_SAT,
        max_withdrawal_sat: MAX_WITHDRAWAL_SAT,
        max_withdrawal_per_day_sat: MAX_WITHDRAWAL_PER_DAY_SAT,
        withdrawn_today_sat,
        withdraw_day_utc,
    })
}

fn query_redeem_allowance(deps: Deps, address: String) -> StdResult<RedeemAllowanceResponse> {
    let addr = deps.api.addr_validate(&address)?;
    let redeem_gated = REDEEM_GATED.may_load(deps.storage)?.unwrap_or(false);
    let allowance_sat = REDEEM_ALLOWANCE
        .may_load(deps.storage, &addr)?
        .unwrap_or(0);
    Ok(RedeemAllowanceResponse {
        address: addr.into_string(),
        redeem_gated,
        allowance_sat,
    })
}

fn exec_set_redeem_gate(
    deps: DepsMut,
    info: MessageInfo,
    enabled: bool,
    allowances: Vec<RedeemAllowanceEntry>,
) -> Result<Response<TokenFactoryMsg>, ContractError> {
    let cfg = CONFIG.load(deps.storage)?;
    if info.sender != cfg.admin {
        return Err(ContractError::Unauthorized {});
    }
    // Disabling the gate while unpaused reopens the forged-wBTC vs vault race.
    // Pause first, then disable — and mainnet Unpause still requires the gate
    // back on, so leaving soft-open needs an explicit later upgrade.
    if !enabled && !PAUSED.load(deps.storage)? {
        return Err(ContractError::ConfigUpdateRequiresPause {});
    }
    for entry in allowances {
        let addr = deps.api.addr_validate(&entry.address)?;
        if entry.allowance_sat == 0 {
            REDEEM_ALLOWANCE.remove(deps.storage, &addr);
        } else {
            REDEEM_ALLOWANCE.save(deps.storage, &addr, &entry.allowance_sat)?;
        }
    }
    REDEEM_GATED.save(deps.storage, &enabled)?;
    Ok(Response::new()
        .add_attribute("action", "set_redeem_gate")
        .add_attribute("enabled", enabled.to_string())
        .add_attribute("admin", info.sender.to_string()))
}

// NOTE: `exec_admin_recovery_mint` was REMOVED 2026-06-26 — it was an
// admin-only unbacked-mint backdoor (printed wBTC with no BTC deposit, no
// `total_minted` change). The only ongoing mint path is the SPV-verified
// `MintFromDeposit`. The migrate-gated surplus recovery below is NOT a
// reintroduction of that open ExecuteMsg path: both MigrateMsg fields must
// be set, the amount is hard-capped, and a storage latch makes it one-shot.

/// Absolute ceiling for the Option A surplus recovery (2026-07-25 audit).
/// Live vault surplus was 57,247 sat; refuse any larger migrate mint.
const ONE_SHOT_SURPLUS_RECOVERY_MAX_SAT: u64 = 57_247;

const INCIDENT_ATTACKER: &str = "dungeon1navfpzthnwes9g5xmgpwykdayukjavl8w6pehe";
const INCIDENT_DESTINATION_SCRIPT: &str = "00140672f1f7e74fc4d0695f1c05634ac6efbba499b2";
const INCIDENT_PAID_WITHDRAWAL_ID: u64 = 7;
const INCIDENT_PAID_WITHDRAWAL_AMOUNT_SAT: u64 = 5_000;
const INCIDENT_VOID_WITHDRAWAL_ID: u64 = 8;
const INCIDENT_VOID_WITHDRAWAL_AMOUNT_SAT: u64 = 19_537_171;
// Explorer/display (big-endian) txid of the real Bitcoin payment for withdrawal 7.
// The contract stores the internal (little-endian) byte order below.
// Kept as a named constant so unit tests can assert display↔internal reversal.
#[allow(dead_code)]
const INCIDENT_PAID_TXID_DISPLAY: &str =
    "8e100725e9ef9d80f9ba571c9fde9b76011423f62eedf158f3b2d7902cce9256";
// Internal byte order, matching parse_tx() and FULFILLED_BTC_TXIDS keys.
const INCIDENT_PAID_TXID_INTERNAL: &str =
    "5692ce2c90d7b2f358f1ed2ef6231401769bde9f1c57baf9809defe92507108e";
// Corrupt constant previously shipped (transposed mid-bytes vs display↔internal).
// Live FULFILLED_BTC_TXIDS keyed this fake hex; the real payment remained unused.
const INCIDENT_PAID_TXID_CORRUPT_INTERNAL: &str =
    "5692ce2c90d7b2f358d1ee623f211460b7f9dec9c157baf9809defe92507108e";

/// Withdrawal-payout txs (internal byte order) whose vault-change outputs were
/// still `processed: false` on 2026-08-04 — free-mintable as "deposits" because
/// mint only checks that an output pays the vault script, not coin origin.
/// Change amounts: 2_644_828 + 2_544_328 + 2_337_679 + 2_489_587 = 10_016_422 sat.
const VAULT_CHANGE_DENYLIST_TXIDS: &[&str] = &[
    INCIDENT_PAID_TXID_INTERNAL, // withdrawal 7 (REAL payment, not the corrupt constant)
    "1611beb95023cadd5bcba253c93a0fbca5e504ced7a5ad300773952b37dd648b", // withdrawal 9
    "109187abda1ddc8134575218111045de4f0d8264810037aedd968721470d5bb8", // withdrawal 10
    "ec1e276381cbb851503194891f4787217c56ae0ccc359193628c85a5013bc286", // withdrawal 11
];
/// On each denylisted payout, vout0 is the recipient; vout1 is vault change.
const VAULT_CHANGE_VOUT: u32 = 1;

// ── Migrate ─────────────────────────────────────────────────────────────

pub fn migrate(
    deps: DepsMut,
    env: Env,
    msg: MigrateMsg,
) -> Result<Response<TokenFactoryMsg>, ContractError> {
    set_contract_version(deps.storage, CONTRACT_NAME, CONTRACT_VERSION)?;
    // Every security migration lands paused, even if an operator forgot to
    // halt first. Reopening always requires a separate admin transaction.
    PAUSED.save(deps.storage, &true)?;
    // All new fields are `#[serde(default)]`, so the OLD stored Config (which
    // predates them) deserializes losslessly — `total_minted_sat`,
    // `processed_txs`, the withdrawal queue and the tokenfactory denom admin are
    // untouched. We only fill in the new catch-window fields below.
    let mut cfg = CONFIG.load(deps.storage)?;

    // Canonicalize the sole pre-script queue record. Its old JSON cannot be
    // deserialized by current queries, which made the fulfiller retry/log it
    // forever. Match every security-relevant field before rewriting; any drift
    // aborts the migration instead of guessing.
    if !LEGACY_WITHDRAWAL_REPAIR_20260809
        .may_load(deps.storage)?
        .unwrap_or(false)
    {
        #[derive(serde::Deserialize, serde::Serialize)]
        struct LegacyWithdrawal {
            id: u64,
            burner: Addr,
            amount_sat: u64,
            btc_destination_address: String,
            requested_at_height: u64,
            status: WithdrawalStatus,
            btc_txid: Option<String>,
        }
        const LEGACY_WITHDRAWALS: Map<u64, LegacyWithdrawal> = Map::new("withdrawals");
        if WITHDRAWALS.may_load(deps.storage, 1).is_err() {
            let old = LEGACY_WITHDRAWALS.load(deps.storage, 1)?;
            let expected_burner = deps
                .api
                .addr_validate("dungeon13x4pynlp86prhcmtns742kgsgu7pjtzj72eycc")?;
            if old.id != 1
                || old.burner != expected_burner
                || old.amount_sat != 81_731
                || old.btc_destination_address != "34rPVXemWemaNkErgvk1F2SWhFKwP2byDr"
                || old.requested_at_height != 16_622_845
                || old.status != WithdrawalStatus::Cancelled
                || old.btc_txid.is_some()
            {
                return Err(ContractError::Std(cosmwasm_std::StdError::generic_err(
                    "legacy withdrawal 1 does not match the audited cancelled record",
                )));
            }
            let script = script_pubkey_for_address(&old.btc_destination_address, true)
                .map_err(|_| ContractError::InvalidBtcDestination {})?;
            WITHDRAWALS.save(
                deps.storage,
                1,
                &Withdrawal {
                    id: old.id,
                    burner: old.burner,
                    amount_sat: old.amount_sat,
                    btc_destination_address: old.btc_destination_address,
                    btc_destination_script: hex::encode(script),
                    requested_at_height: old.requested_at_height,
                    status: old.status,
                    btc_txid: old.btc_txid,
                    unlock_at: None,
                    payout_txid: None,
                    allowance_consumed_sat: 0,
                },
            )?;
        }
        LEGACY_WITHDRAWAL_REPAIR_20260809.save(deps.storage, &true)?;
    }

    // Backfill the pre-existing `max_withdrawal_fee_sat` (older Config = 0).
    if cfg.max_withdrawal_fee_sat == 0 {
        cfg.max_withdrawal_fee_sat = 25_000;
    }
    // F5: clamp any previously unbounded fee down to the hard cap on migrate.
    if cfg.max_withdrawal_fee_sat > MAX_WITHDRAWAL_FEE_HARD_CAP_SAT {
        cfg.max_withdrawal_fee_sat = MAX_WITHDRAWAL_FEE_HARD_CAP_SAT;
    }
    if !cfg.testnet_mode {
        cfg.min_confirmations = cfg.min_confirmations.max(MIN_MAINNET_CONFIRMATIONS);
    }
    cfg.max_deposit_sat = msg.max_deposit_sat.unwrap_or({
        if cfg.max_deposit_sat == 0 {
            DEFAULT_MAX_DEPOSIT_SAT
        } else {
            cfg.max_deposit_sat
        }
    });
    cfg.max_mint_per_day_sat = msg.max_mint_per_day_sat.unwrap_or({
        if cfg.max_mint_per_day_sat == 0 {
            DEFAULT_MAX_MINT_PER_DAY_SAT
        } else {
            cfg.max_mint_per_day_sat
        }
    });
    validate_mint_caps(
        cfg.max_bridged_sat,
        cfg.max_deposit_sat,
        cfg.max_mint_per_day_sat,
    )?;

    // Catch-window: set the challenge window. Prefer the explicit MigrateMsg
    // value; otherwise default to 24h if it was never set (0). A live admin can
    // retune later via UpdateConfig. We do NOT shrink an already-set window
    // here unless the MigrateMsg explicitly asks.
    match msg.withdrawal_window_secs {
        Some(secs) => cfg.withdrawal_window_secs = secs,
        None if cfg.withdrawal_window_secs == 0 => cfg.withdrawal_window_secs = 86_400,
        None => {}
    }
    if !cfg.testnet_mode && cfg.withdrawal_window_secs < MIN_MAINNET_WITHDRAWAL_WINDOW_SECS {
        return Err(ContractError::UnsafeMainnetConfiguration {
            reason: format!(
                "withdrawal_window_secs must be at least {}",
                MIN_MAINNET_WITHDRAWAL_WINDOW_SECS
            ),
        });
    }

    // Freeze authority: set from MigrateMsg if provided; else leave as-is
    // (admin-only freeze when unset).
    if let Some(g) = msg.guardian {
        cfg.guardian = if g.trim().is_empty() {
            None
        } else {
            Some(deps.api.addr_validate(&g)?)
        };
    }

    CONFIG.save(deps.storage, &cfg)?;
    let day = env.block.time.seconds() / 86_400;
    let stored_day = MINT_DAY_UTC.may_load(deps.storage)?.unwrap_or(day);
    let minted_today = if stored_day == day {
        MINTED_TODAY_SAT.may_load(deps.storage)?.unwrap_or(0)
    } else {
        0
    };
    MINT_DAY_UTC.save(deps.storage, &day)?;
    MINTED_TODAY_SAT.save(deps.storage, &minted_today)?;
    SECURITY_MIGRATION_COMPLETE.save(deps.storage, &true)?;

    let mut resp = Response::new()
        .add_attribute("action", "migrate")
        .add_attribute("version", CONTRACT_VERSION)
        .add_attribute(
            "max_withdrawal_fee_sat",
            cfg.max_withdrawal_fee_sat.to_string(),
        )
        .add_attribute("min_confirmations", cfg.min_confirmations.to_string())
        .add_attribute("max_deposit_sat", cfg.max_deposit_sat.to_string())
        .add_attribute("max_mint_per_day_sat", cfg.max_mint_per_day_sat.to_string())
        .add_attribute("security_migration_complete", "true")
        .add_attribute(
            "withdrawal_window_secs",
            cfg.withdrawal_window_secs.to_string(),
        )
        .add_attribute(
            "guardian",
            cfg.guardian
                .as_ref()
                .map(|g| g.to_string())
                .unwrap_or_else(|| "admin-only".into()),
        );

    // One-shot surplus recovery — only when BOTH migrate fields are set.
    // One-shot 2026-08-02 incident settlement. Both attacker withdrawals were
    // frozen on-chain before this migration. ID 7 was already paid on Bitcoin;
    // ID 8 is counterfeit and unpaid. Their wBTC was burned at request time, so
    // this changes statuses only — never supply or total_minted.
    if msg.resolve_exploit_withdrawals_20260802 {
        let already = INCIDENT_WITHDRAWAL_CLEANUP_20260802
            .may_load(deps.storage)?
            .unwrap_or(false);
        if already {
            resp = resp.add_attribute("incident_withdrawal_cleanup_20260802", "already_done");
        } else {
            let attacker = deps.api.addr_validate(INCIDENT_ATTACKER)?;
            let mut paid = WITHDRAWALS
                .may_load(deps.storage, INCIDENT_PAID_WITHDRAWAL_ID)?
                .ok_or(ContractError::WithdrawalNotFound {
                    id: INCIDENT_PAID_WITHDRAWAL_ID,
                })?;
            let mut counterfeit = WITHDRAWALS
                .may_load(deps.storage, INCIDENT_VOID_WITHDRAWAL_ID)?
                .ok_or(ContractError::WithdrawalNotFound {
                    id: INCIDENT_VOID_WITHDRAWAL_ID,
                })?;

            let paid_matches = paid.burner == attacker
                && paid.amount_sat == INCIDENT_PAID_WITHDRAWAL_AMOUNT_SAT
                && paid.btc_destination_script == INCIDENT_DESTINATION_SCRIPT
                && paid.status == WithdrawalStatus::Frozen;
            let counterfeit_matches = counterfeit.burner == attacker
                && counterfeit.amount_sat == INCIDENT_VOID_WITHDRAWAL_AMOUNT_SAT
                && counterfeit.btc_destination_script == INCIDENT_DESTINATION_SCRIPT
                && counterfeit.status == WithdrawalStatus::Frozen;
            if !paid_matches || !counterfeit_matches {
                return Err(ContractError::Std(cosmwasm_std::StdError::generic_err(
                    "incident withdrawal records do not exactly match frozen attacker claims 7 and 8",
                )));
            }
            if let Some(other) = FULFILLED_BTC_TXIDS
                .may_load(deps.storage, INCIDENT_PAID_TXID_INTERNAL.to_string())?
            {
                if other != INCIDENT_PAID_WITHDRAWAL_ID {
                    return Err(ContractError::BtcTxidAlreadyUsed {
                        txid: format!(
                            "{} (already used by withdrawal {})",
                            INCIDENT_PAID_TXID_INTERNAL, other
                        ),
                    });
                }
            }

            paid.status = WithdrawalStatus::Fulfilled;
            paid.btc_txid = Some(INCIDENT_PAID_TXID_INTERNAL.to_string());
            counterfeit.status = WithdrawalStatus::Voided;
            counterfeit.btc_txid = None;
            WITHDRAWALS.save(deps.storage, INCIDENT_PAID_WITHDRAWAL_ID, &paid)?;
            WITHDRAWALS.save(deps.storage, INCIDENT_VOID_WITHDRAWAL_ID, &counterfeit)?;
            FULFILLED_BTC_TXIDS.save(
                deps.storage,
                INCIDENT_PAID_TXID_INTERNAL.to_string(),
                &INCIDENT_PAID_WITHDRAWAL_ID,
            )?;
            INCIDENT_WITHDRAWAL_CLEANUP_20260802.save(deps.storage, &true)?;

            resp = resp
                .add_attribute("incident_withdrawal_cleanup_20260802", "completed")
                .add_attribute(
                    "paid_withdrawal_id",
                    INCIDENT_PAID_WITHDRAWAL_ID.to_string(),
                )
                .add_attribute("paid_btc_txid", INCIDENT_PAID_TXID_INTERNAL)
                .add_attribute(
                    "voided_withdrawal_id",
                    INCIDENT_VOID_WITHDRAWAL_ID.to_string(),
                )
                .add_attribute(
                    "voided_amount_sat",
                    INCIDENT_VOID_WITHDRAWAL_AMOUNT_SAT.to_string(),
                )
                .add_attribute("refund_or_remint", "none")
                .add_attribute("total_minted_change", "0");
        }
    }

    // One-shot 2026-08-04 vault-change remint kill + incident txid correction.
    // Withdrawal change returns to the same script mint treats as a deposit, so
    // unpaid change outs on fulfilled payouts were free-mintable. Seed them into
    // PROCESSED_TXS / PROCESSED_OUTPOINTS. Also move FULFILLED_BTC_TXIDS from the
    // corrupted constant onto the real payment so that real tx cannot settle a
    // different future withdrawal.
    if msg.seed_vault_change_denylist_20260804 {
        let already = VAULT_CHANGE_DENYLIST_20260804
            .may_load(deps.storage)?
            .unwrap_or(false);
        if already {
            resp = resp.add_attribute("vault_change_denylist_20260804", "already_done");
        } else {
            for txid in VAULT_CHANGE_DENYLIST_TXIDS {
                PROCESSED_TXS.save(deps.storage, (*txid).to_string(), &())?;
                PROCESSED_OUTPOINTS.save(
                    deps.storage,
                    ((*txid).to_string(), VAULT_CHANGE_VOUT),
                    &(),
                )?;
            }

            // Correct corrupted incident paid-txid mapping (withdrawal 7).
            if let Some(other) = FULFILLED_BTC_TXIDS
                .may_load(deps.storage, INCIDENT_PAID_TXID_CORRUPT_INTERNAL.to_string())?
            {
                if other == INCIDENT_PAID_WITHDRAWAL_ID {
                    FULFILLED_BTC_TXIDS
                        .remove(deps.storage, INCIDENT_PAID_TXID_CORRUPT_INTERNAL.to_string());
                }
            }
            if let Some(other) = FULFILLED_BTC_TXIDS
                .may_load(deps.storage, INCIDENT_PAID_TXID_INTERNAL.to_string())?
            {
                if other != INCIDENT_PAID_WITHDRAWAL_ID {
                    return Err(ContractError::BtcTxidAlreadyUsed {
                        txid: format!(
                            "{} (already used by withdrawal {})",
                            INCIDENT_PAID_TXID_INTERNAL, other
                        ),
                    });
                }
            } else {
                FULFILLED_BTC_TXIDS.save(
                    deps.storage,
                    INCIDENT_PAID_TXID_INTERNAL.to_string(),
                    &INCIDENT_PAID_WITHDRAWAL_ID,
                )?;
            }
            if let Some(mut paid) =
                WITHDRAWALS.may_load(deps.storage, INCIDENT_PAID_WITHDRAWAL_ID)?
            {
                if paid.status == WithdrawalStatus::Fulfilled {
                    paid.btc_txid = Some(INCIDENT_PAID_TXID_INTERNAL.to_string());
                    WITHDRAWALS.save(deps.storage, INCIDENT_PAID_WITHDRAWAL_ID, &paid)?;
                }
            }

            VAULT_CHANGE_DENYLIST_20260804.save(deps.storage, &true)?;
            resp = resp
                .add_attribute("vault_change_denylist_20260804", "completed")
                .add_attribute(
                    "denylisted_tx_count",
                    VAULT_CHANGE_DENYLIST_TXIDS.len().to_string(),
                )
                .add_attribute("corrected_incident_paid_txid", INCIDENT_PAID_TXID_INTERNAL)
                .add_attribute("total_minted_change", "0");
        }
    }

    match (
        msg.recovery_mint_amount_sat,
        msg.recovery_mint_recipient.as_deref(),
    ) {
        (None, None) | (None, Some(_)) | (Some(_), None) => {
            // Incomplete / absent → no mint. (Partial pairs are ignored so a
            // typo can't half-trigger; operator must pass both.)
            if msg.recovery_mint_amount_sat.is_some() || msg.recovery_mint_recipient.is_some() {
                resp = resp.add_attribute("one_shot_recovery", "ignored_incomplete");
            }
        }
        (Some(amount_sat), Some(recipient_raw)) => {
            let already = ONE_SHOT_SURPLUS_RECOVERY_20260725
                .may_load(deps.storage)?
                .unwrap_or(false);
            if already {
                resp = resp.add_attribute("one_shot_recovery", "already_done");
            } else if amount_sat == 0 || amount_sat > ONE_SHOT_SURPLUS_RECOVERY_MAX_SAT {
                return Err(ContractError::Std(cosmwasm_std::StdError::generic_err(
                    format!(
                        "recovery_mint_amount_sat must be in 1..={ONE_SHOT_SURPLUS_RECOVERY_MAX_SAT}, got {amount_sat}"
                    ),
                )));
            } else {
                let recipient = deps.api.addr_validate(recipient_raw)?;
                let total = TOTAL_MINTED_SAT.load(deps.storage)?;
                let new_total = total
                    .checked_add(amount_sat)
                    .ok_or(ContractError::AmountOverflow {})?;
                if new_total > cfg.max_bridged_sat {
                    return Err(ContractError::BridgeCapExceeded {
                        minted_sat: total,
                        amount_sat,
                        cap_sat: cfg.max_bridged_sat,
                    });
                }
                TOTAL_MINTED_SAT.save(deps.storage, &new_total)?;
                ONE_SHOT_SURPLUS_RECOVERY_20260725.save(deps.storage, &true)?;

                let denom = full_denom(&env, &cfg.wbtc_subdenom);
                let mint_msg = build_tokenfactory_mint(&denom, amount_sat, recipient.as_str());
                resp = resp
                    .add_message(mint_msg)
                    .add_attribute("one_shot_recovery", "surplus_20260725")
                    .add_attribute("recovery_amount_sat", amount_sat.to_string())
                    .add_attribute("recovery_recipient", recipient.to_string())
                    .add_attribute("recovery_note", "option_a_vault_surplus_only");
            }
        }
    }

    Ok(resp)
}

// ── tokenfactory helpers ────────────────────────────────────────────────
//
// Encoding raw `MsgMint`/`MsgBurn` for `osmosis.tokenfactory.v1beta1` so this
// works on dungeon-1 (which uses the same module). Using `CosmosMsg::Stargate`
// keeps us off any chain-specific wrapper crate.

fn full_denom(env: &Env, subdenom: &str) -> String {
    format!("factory/{}/{}", env.contract.address, subdenom)
}

/// Mint `amount_sat` of `full_denom` straight to `recipient` via the
/// Strangelove tokenfactory custom binding. The chain uses THIS contract as the
/// message sender (= denom admin), which is what authorizes the mint.
fn build_tokenfactory_mint(
    full_denom: &str,
    amount_sat: u64,
    recipient: &str,
) -> CosmosMsg<TokenFactoryMsg> {
    CosmosMsg::Custom(TokenFactoryMsg::MintTokens {
        denom: full_denom.to_string(),
        amount: Uint128::from(amount_sat),
        mint_to_address: recipient.to_string(),
    })
}

/// Burn `amount_sat` of `full_denom` from `burn_from` (always this contract —
/// it holds the funds the user attached to the burn). Contract is denom admin.
fn build_tokenfactory_burn(
    full_denom: &str,
    amount_sat: u64,
    burn_from: &str,
) -> CosmosMsg<TokenFactoryMsg> {
    CosmosMsg::Custom(TokenFactoryMsg::BurnTokens {
        denom: full_denom.to_string(),
        amount: Uint128::from(amount_sat),
        burn_from_address: burn_from.to_string(),
    })
}

// ── Tests ───────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use cosmwasm_std::testing::{mock_dependencies, mock_env, mock_info};
    use cosmwasm_std::Coin;

    fn base_init() -> InstantiateMsg {
        InstantiateMsg {
            admin: "admin".into(),
            fulfiller: None,
            spv_contract: "spv".into(),
            // 22 bytes = real P2WPKH script length (0014 + 20-byte hash). Just zeros for test.
            deposit_script_hex: "00140000000000000000000000000000000000000000".into(),
            min_confirmations: 6,
            testnet_mode: true,
            max_bridged_sat: 10_000_000, // 0.1 BTC
            max_deposit_sat: None,
            max_mint_per_day_sat: None,
            max_withdrawal_fee_sat: 1_000,
            wbtc_subdenom: "wbtc".into(),
            withdrawal_window_secs: 0, // default off; window-specific tests opt in
            guardian: None,
        }
    }

    // A valid P2WPKH-shaped destination scriptPubKey (hex) for burn tests.
    const DEST_SCRIPT: &str = "0014e0c878e123f5a6ceb23716bdae578ce7c859a16d";

    #[test]
    fn instantiate_sets_state() {
        let mut deps = mock_dependencies();
        let info = mock_info("admin", &[]);
        let res = instantiate(deps.as_mut(), mock_env(), info, base_init()).unwrap();
        assert!(res.attributes.iter().any(|a| a.key == "wbtc_full_denom"));
        assert!(!PAUSED.load(deps.as_ref().storage).unwrap());
        assert_eq!(TOTAL_MINTED_SAT.load(deps.as_ref().storage).unwrap(), 0);
    }

    #[test]
    fn mainnet_requires_nonzero_challenge_window() {
        let mut deps = mock_dependencies();
        let mut msg = base_init();
        msg.testnet_mode = false;
        msg.withdrawal_window_secs = 0;
        let res = instantiate(deps.as_mut(), mock_env(), mock_info("admin", &[]), msg);
        assert!(matches!(
            res,
            Err(ContractError::UnsafeMainnetConfiguration { .. })
        ));
    }

    #[test]
    fn mainnet_unpause_requires_separate_fulfiller() {
        let mut deps = mock_dependencies();
        let mut msg = base_init();
        msg.testnet_mode = false;
        msg.withdrawal_window_secs = 28_800;
        instantiate(deps.as_mut(), mock_env(), mock_info("admin", &[]), msg).unwrap();
        exec_pause(deps.as_mut(), mock_info("admin", &[]), true).unwrap();

        let blocked = exec_pause(deps.as_mut(), mock_info("admin", &[]), false);
        assert!(matches!(
            blocked,
            Err(ContractError::UnsafeMainnetConfiguration { .. })
        ));

        exec_update_config(
            deps.as_mut(),
            mock_info("admin", &[]),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            Some("relayer".into()),
            None,
            None,
        )
        .unwrap();
        // Soft-open: mainnet unpause requires redeem_gated.
        execute(
            deps.as_mut(),
            mock_env(),
            mock_info("admin", &[]),
            ExecuteMsg::SetRedeemGate {
                enabled: true,
                allowances: vec![],
            },
        )
        .unwrap();
        exec_pause(deps.as_mut(), mock_info("admin", &[]), false).unwrap();
        assert!(!PAUSED.load(deps.as_ref().storage).unwrap());
    }

    #[test]
    fn mainnet_unpause_requires_redeem_gated() {
        let mut deps = mock_dependencies();
        let mut msg = base_init();
        msg.testnet_mode = false;
        msg.withdrawal_window_secs = 28_800;
        msg.fulfiller = Some("relayer".into());
        instantiate(deps.as_mut(), mock_env(), mock_info("admin", &[]), msg).unwrap();
        exec_pause(deps.as_mut(), mock_info("admin", &[]), true).unwrap();

        let blocked = exec_pause(deps.as_mut(), mock_info("admin", &[]), false);
        assert!(matches!(
            blocked,
            Err(ContractError::UnsafeMainnetConfiguration { .. })
        ));

        execute(
            deps.as_mut(),
            mock_env(),
            mock_info("admin", &[]),
            ExecuteMsg::SetRedeemGate {
                enabled: true,
                allowances: vec![],
            },
        )
        .unwrap();
        exec_pause(deps.as_mut(), mock_info("admin", &[]), false).unwrap();
    }

    #[test]
    fn set_redeem_gate_disable_requires_pause() {
        let mut deps = mock_dependencies();
        instantiate(
            deps.as_mut(),
            mock_env(),
            mock_info("admin", &[]),
            base_init(),
        )
        .unwrap();
        execute(
            deps.as_mut(),
            mock_env(),
            mock_info("admin", &[]),
            ExecuteMsg::SetRedeemGate {
                enabled: true,
                allowances: vec![],
            },
        )
        .unwrap();

        let live_disable = execute(
            deps.as_mut(),
            mock_env(),
            mock_info("admin", &[]),
            ExecuteMsg::SetRedeemGate {
                enabled: false,
                allowances: vec![],
            },
        );
        assert!(matches!(
            live_disable,
            Err(ContractError::ConfigUpdateRequiresPause {})
        ));

        exec_pause(deps.as_mut(), mock_info("admin", &[]), true).unwrap();
        execute(
            deps.as_mut(),
            mock_env(),
            mock_info("admin", &[]),
            ExecuteMsg::SetRedeemGate {
                enabled: false,
                allowances: vec![],
            },
        )
        .unwrap();
        assert!(!REDEEM_GATED.load(deps.as_ref().storage).unwrap());
    }

    #[test]
    fn pause_blocks_mint_and_burn() {
        let mut deps = mock_dependencies();
        instantiate(
            deps.as_mut(),
            mock_env(),
            mock_info("admin", &[]),
            base_init(),
        )
        .unwrap();

        // pause as admin
        let res = exec_pause(deps.as_mut(), mock_info("admin", &[]), true).unwrap();
        assert!(res
            .attributes
            .iter()
            .any(|a| a.key == "action" && a.value == "pause"));
        assert!(PAUSED.load(deps.as_ref().storage).unwrap());

        // mint while paused → Paused error
        let mint = ExecuteMsg::MintFromDeposit {
            ticket_id: "ticket-paused".into(),
            raw_tx_hex: "00".into(),
            merkle_proof: vec![],
            position_bits: 0,
            block_height: 1,
            vout: 0,
            amount_sat: 1,
            recipient: "alice".into(),
        };
        let res = execute(deps.as_mut(), mock_env(), mock_info("anyone", &[]), mint);
        assert!(matches!(res, Err(ContractError::Paused {})));

        // burn while paused → Paused error
        let env = mock_env();
        let denom = full_denom(&env, "wbtc");
        let info = mock_info(
            "alice",
            &[Coin {
                denom,
                amount: Uint128::from(1000u128),
            }],
        );
        let burn = ExecuteMsg::BurnForWithdrawal {
            btc_destination_address: "bc1qxxxxxxxxxxxxx".into(),
            btc_destination_script_hex: DEST_SCRIPT.into(),
        };
        let res = execute(deps.as_mut(), env, info, burn);
        assert!(matches!(res, Err(ContractError::Paused {})));
    }

    #[test]
    fn set_redeem_gate_enables_and_seeds_allowances() {
        let mut deps = mock_dependencies();
        instantiate(
            deps.as_mut(),
            mock_env(),
            mock_info("admin", &[]),
            base_init(),
        )
        .unwrap();

        // Gate off by default — status reports false.
        let status: StatusResponse =
            from_json(query(deps.as_ref(), mock_env(), QueryMsg::Status {}).unwrap()).unwrap();
        assert!(!status.redeem_gated);

        // Non-admin cannot enable.
        let bad = execute(
            deps.as_mut(),
            mock_env(),
            mock_info("eve", &[]),
            ExecuteMsg::SetRedeemGate {
                enabled: true,
                allowances: vec![],
            },
        );
        assert!(matches!(bad, Err(ContractError::Unauthorized {})));

        // Admin enables + seeds alice.
        execute(
            deps.as_mut(),
            mock_env(),
            mock_info("admin", &[]),
            ExecuteMsg::SetRedeemGate {
                enabled: true,
                allowances: vec![RedeemAllowanceEntry {
                    address: "alice".into(),
                    allowance_sat: 50_000,
                }],
            },
        )
        .unwrap();

        let status: StatusResponse =
            from_json(query(deps.as_ref(), mock_env(), QueryMsg::Status {}).unwrap()).unwrap();
        assert!(status.redeem_gated);

        let allowance: RedeemAllowanceResponse = from_json(
            query(
                deps.as_ref(),
                mock_env(),
                QueryMsg::RedeemAllowance {
                    address: "alice".into(),
                },
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(allowance.allowance_sat, 50_000);
        assert!(allowance.redeem_gated);

        // Burn above allowance fails (DEST/DEST_SCRIPT pair is the known-good fixture).
        TOTAL_MINTED_SAT
            .save(deps.as_mut().storage, &100_000)
            .unwrap();
        let env = mock_env();
        let denom = full_denom(&env, "wbtc");
        let over = exec_burn(
            deps.as_mut(),
            env.clone(),
            mock_info(
                "alice",
                &[Coin {
                    denom: denom.clone(),
                    amount: Uint128::from(60_000u128),
                }],
            ),
            DEST.into(),
            DEST_SCRIPT.into(),
        );
        assert!(matches!(
            over,
            Err(ContractError::RedemptionNotAllowed { .. })
        ));

        // Within allowance succeeds and decrements entitlement.
        exec_burn(
            deps.as_mut(),
            env,
            mock_info(
                "alice",
                &[Coin {
                    denom,
                    amount: Uint128::from(40_000u128),
                }],
            ),
            DEST.into(),
            DEST_SCRIPT.into(),
        )
        .unwrap();
        let left = REDEEM_ALLOWANCE
            .load(deps.as_ref().storage, &Addr::unchecked("alice"))
            .unwrap();
        assert_eq!(left, 10_000);
    }

    #[test]
    fn pause_requires_admin() {
        let mut deps = mock_dependencies();
        instantiate(
            deps.as_mut(),
            mock_env(),
            mock_info("admin", &[]),
            base_init(),
        )
        .unwrap();
        let res = exec_pause(deps.as_mut(), mock_info("not-admin", &[]), true);
        assert!(matches!(res, Err(ContractError::Unauthorized {})));
    }

    #[test]
    fn update_config_requires_admin() {
        let mut deps = mock_dependencies();
        instantiate(
            deps.as_mut(),
            mock_env(),
            mock_info("admin", &[]),
            base_init(),
        )
        .unwrap();
        let res = exec_update_config(
            deps.as_mut(),
            mock_info("not-admin", &[]),
            None,
            None,
            None,
            Some(99_999),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        );
        assert!(matches!(res, Err(ContractError::Unauthorized {})));
    }

    #[test]
    fn admin_can_lift_cap() {
        let mut deps = mock_dependencies();
        instantiate(
            deps.as_mut(),
            mock_env(),
            mock_info("admin", &[]),
            base_init(),
        )
        .unwrap();
        exec_pause(deps.as_mut(), mock_info("admin", &[]), true).unwrap();
        exec_update_config(
            deps.as_mut(),
            mock_info("admin", &[]),
            None,
            None,
            None,
            Some(99_999_999),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        assert_eq!(
            CONFIG.load(deps.as_ref().storage).unwrap().max_bridged_sat,
            99_999_999
        );
    }

    #[test]
    fn burn_rejects_wrong_denom() {
        let mut deps = mock_dependencies();
        instantiate(
            deps.as_mut(),
            mock_env(),
            mock_info("admin", &[]),
            base_init(),
        )
        .unwrap();
        let info = mock_info(
            "alice",
            &[Coin {
                denom: "udgn".into(),
                amount: Uint128::from(100u128),
            }],
        );
        let res = exec_burn(
            deps.as_mut(),
            mock_env(),
            info,
            "bc1qxxxxxxxxxxxxxx".into(),
            DEST_SCRIPT.into(),
        );
        assert!(matches!(res, Err(ContractError::InvalidBurn {})));
    }

    #[test]
    fn burn_rejects_invalid_btc_address() {
        let mut deps = mock_dependencies();
        instantiate(
            deps.as_mut(),
            mock_env(),
            mock_info("admin", &[]),
            base_init(),
        )
        .unwrap();
        let env = mock_env();
        let denom = full_denom(&env, "wbtc");
        let info = mock_info(
            "alice",
            &[Coin {
                denom,
                amount: Uint128::from(1000u128),
            }],
        );
        // Wrong-prefix string
        let res = exec_burn(
            deps.as_mut(),
            env.clone(),
            info.clone(),
            "ethaddress".into(),
            DEST_SCRIPT.into(),
        );
        assert!(matches!(res, Err(ContractError::InvalidBtcDestination {})));
        // Too short
        let res = exec_burn(deps.as_mut(), env, info, "bc1q".into(), DEST_SCRIPT.into());
        assert!(matches!(res, Err(ContractError::InvalidBtcDestination {})));
    }

    #[test]
    fn burn_rejects_address_script_mismatch() {
        let mut deps = mock_dependencies();
        instantiate(
            deps.as_mut(),
            mock_env(),
            mock_info("admin", &[]),
            base_init(),
        )
        .unwrap();
        let env = mock_env();
        let info = mock_info(
            "alice",
            &[Coin {
                denom: full_denom(&env, "wbtc"),
                amount: Uint128::from(1000u128),
            }],
        );
        let res = exec_burn(
            deps.as_mut(),
            env,
            info,
            DEST.into(),
            "00140000000000000000000000000000000000000000".into(),
        );
        assert!(matches!(res, Err(ContractError::DestinationScriptMismatch {})));
    }

    #[test]
    fn mint_with_unknown_tx_proceeds_to_spv_query() {
        // We can't easily mock a WasmQuery to the SPV contract here without
        // a multi-test setup. Confirm the error path stops at parse_tx
        // validity for a malformed tx.
        let mut deps = mock_dependencies();
        instantiate(
            deps.as_mut(),
            mock_env(),
            mock_info("admin", &[]),
            base_init(),
        )
        .unwrap();
        let mint = ExecuteMsg::MintFromDeposit {
            ticket_id: "ticket-malformed".into(),
            raw_tx_hex: "deadbeef".into(), // way too short, parse_tx rejects
            merkle_proof: vec![],
            position_bits: 0,
            block_height: 1,
            vout: 0,
            amount_sat: 1,
            recipient: "alice".into(),
        };
        // Sender must be the fulfiller/admin now — mint is no longer open to
        // any caller (2026-08-01). base_init sets admin = "admin".
        let res = execute(deps.as_mut(), mock_env(), mock_info("admin", &[]), mint);
        assert!(matches!(res, Err(ContractError::InvalidTx { .. })));
    }

    /// The 2026-07-25 audit flagged MintFromDeposit as front-runnable: it
    /// ignored `info` entirely while taking a caller-supplied `recipient`, so
    /// anyone watching Bitcoin could claim someone else's deposit. It also let
    /// the 2026-08-01 attacker mint directly off a forged header. Both close here.
    #[test]
    fn mint_rejects_unauthorized_caller() {
        let mut deps = mock_dependencies();
        let mut init = base_init();
        init.fulfiller = Some("fulfiller".into());
        instantiate(
            deps.as_mut(),
            mock_env(),
            mock_info("admin", &[]),
            init,
        )
        .unwrap();
        let mint = ExecuteMsg::MintFromDeposit {
            ticket_id: "ticket-unauthorized".into(),
            raw_tx_hex: "deadbeef".into(),
            merkle_proof: vec![],
            position_bits: 0,
            block_height: 1,
            vout: 0,
            amount_sat: 1,
            recipient: "mallory".into(),
        };
        let res = execute(deps.as_mut(), mock_env(), mock_info("mallory", &[]), mint);
        assert!(
            matches!(res, Err(ContractError::Unauthorized {})),
            "a stranger must be rejected BEFORE any tx parsing, got {:?}",
            res,
        );

        let admin_attempt = ExecuteMsg::MintFromDeposit {
            ticket_id: "ticket-admin-not-minter".into(),
            raw_tx_hex: "deadbeef".into(),
            merkle_proof: vec![],
            position_bits: 0,
            block_height: 1,
            vout: 0,
            amount_sat: 1,
            recipient: "admin".into(),
        };
        assert!(matches!(
            execute(
                deps.as_mut(),
                mock_env(),
                mock_info("admin", &[]),
                admin_attempt,
            ),
            Err(ContractError::Unauthorized {})
        ));
    }

    #[test]
    fn full_denom_format() {
        let env = mock_env();
        let denom = full_denom(&env, "wbtc");
        assert!(denom.starts_with("factory/"));
        assert!(denom.ends_with("/wbtc"));
    }

    // ── Withdrawal queue ─────────────────────────────────────────────────

    const DEST: &str = "bc1qury83cfr7knvav3hz676u4uvuly9ngtd6khnde";

    fn do_burn_result(
        deps: DepsMut,
        who: &str,
        amount_sat: u128,
    ) -> Result<Response<TokenFactoryMsg>, ContractError> {
        let env = mock_env();
        let denom = full_denom(&env, "wbtc");
        let current = TOTAL_MINTED_SAT.load(deps.storage).unwrap();
        if current < amount_sat as u64 {
            TOTAL_MINTED_SAT
                .save(deps.storage, &(amount_sat as u64))
                .unwrap();
        }
        let info = mock_info(
            who,
            &[Coin {
                denom,
                amount: Uint128::from(amount_sat),
            }],
        );
        exec_burn(deps, env, info, DEST.into(), DEST_SCRIPT.into())
    }

    /// Burn `amount_sat` of wBTC as `who`, returns the new withdrawal id.
    fn do_burn(deps: DepsMut, who: &str, amount_sat: u128) -> u64 {
        let res = do_burn_result(deps, who, amount_sat).unwrap();
        res.attributes
            .iter()
            .find(|a| a.key == "withdrawal_id")
            .unwrap()
            .value
            .parse()
            .unwrap()
    }

    #[test]
    fn burn_records_pending_withdrawal() {
        let mut deps = mock_dependencies();
        init_with_window(deps.as_mut());
        let id = do_burn(deps.as_mut(), "alice", 5000);
        assert_eq!(id, 1);
        let w = WITHDRAWALS.load(deps.as_ref().storage, 1).unwrap();
        assert_eq!(w.status, WithdrawalStatus::Pending);
        assert_eq!(w.amount_sat, 5000);
        assert_eq!(w.burner.as_str(), "alice");
        assert_eq!(w.btc_destination_address, DEST);
        assert!(w.btc_txid.is_none());
        // Next burn gets id 2.
        assert_eq!(do_burn(deps.as_mut(), "bob", 1000), 2);
        // Pending query returns both.
        let pend = query_withdrawals(
            deps.as_ref(),
            None,
            None,
            true,
            mock_env().block.time.plus_seconds(86_401),
        )
        .unwrap();
        assert_eq!(pend.withdrawals.len(), 2);
    }

    #[test]
    fn mainnet_withdrawals_enforce_per_request_and_daily_caps() {
        let mut deps = mock_dependencies();
        let mut msg = base_init();
        msg.testnet_mode = false;
        msg.fulfiller = Some("fulfiller".into());
        msg.withdrawal_window_secs = 28_800;
        instantiate(deps.as_mut(), mock_env(), mock_info("admin", &[]), msg).unwrap();

        assert!(matches!(
            do_burn_result(deps.as_mut(), "alice", MIN_WITHDRAWAL_SAT as u128 - 1),
            Err(ContractError::WithdrawalAmountOutOfRange { .. })
        ));
        assert!(matches!(
            do_burn_result(deps.as_mut(), "alice", MAX_WITHDRAWAL_SAT as u128 + 1),
            Err(ContractError::WithdrawalAmountOutOfRange { .. })
        ));

        do_burn(deps.as_mut(), "alice", 1_000_000);
        do_burn(deps.as_mut(), "alice", 1_000_000);
        do_burn(deps.as_mut(), "alice", 500_000);
        assert!(matches!(
            do_burn_result(deps.as_mut(), "alice", 10_000),
            Err(ContractError::DailyWithdrawalCapExceeded { .. })
        ));
        assert_eq!(
            WITHDRAWN_TODAY_SAT.load(deps.as_ref().storage).unwrap(),
            MAX_WITHDRAWAL_PER_DAY_SAT
        );
    }

    #[test]
    fn mark_fulfilled_rejects_unknown_and_resolved() {
        // Pre-SPV rejections — these return before any SPV query, so they're
        // unit-testable. (The full SPV-verified happy path is an integration test.)
        let mut deps = mock_dependencies();
        init_with_window(deps.as_mut());
        let id = do_burn(deps.as_mut(), "alice", 5000);

        // Unknown id → WithdrawalNotFound (checked before parsing the tx).
        let res = exec_mark_fulfilled(deps.as_mut(), mock_env(), 999, "00".into(), vec![], 0, 1);
        assert!(matches!(res, Err(ContractError::WithdrawalNotFound { .. })));

        // Cancel it, then a non-Pending withdrawal can't be fulfilled.
        exec_cancel_withdrawal(deps.as_mut(), mock_env(), mock_info("admin", &[]), id).unwrap();
        let res = exec_mark_fulfilled(deps.as_mut(), mock_env(), id, "00".into(), vec![], 0, 1);
        assert!(matches!(
            res,
            Err(ContractError::WithdrawalNotPending { .. })
        ));
    }

    // ── validate_withdrawal_outputs: the security-critical invariant ──
    // (recipient paid amount−≤fee; every other output is custody change; NO
    // third-party output). The hardest thing to get right, so it's exhaustive.
    fn txout(value_sat: u64, script_hex: &str) -> crate::btc_tx::TxOutput {
        crate::btc_tx::TxOutput {
            value_sat,
            script_pubkey: hex::decode(script_hex).unwrap(),
        }
    }
    const CUSTODY: &str = "5120aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const RECIP: &str = "0014bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    #[test]
    fn outputs_exact_pay_plus_change_ok() {
        let (d, c) = (hex::decode(RECIP).unwrap(), hex::decode(CUSTODY).unwrap());
        validate_withdrawal_outputs(
            &[txout(5000, RECIP), txout(3000, CUSTODY)],
            &d,
            &c,
            5000,
            1000,
        )
        .unwrap();
    }
    #[test]
    fn outputs_fee_deducted_within_bound_ok() {
        let (d, c) = (hex::decode(RECIP).unwrap(), hex::decode(CUSTODY).unwrap());
        // recipient gets amount − 800 (fee), within the 1000 bound
        validate_withdrawal_outputs(
            &[txout(4200, RECIP), txout(1000, CUSTODY)],
            &d,
            &c,
            5000,
            1000,
        )
        .unwrap();
    }
    #[test]
    fn outputs_underpaid_rejected() {
        let (d, c) = (hex::decode(RECIP).unwrap(), hex::decode(CUSTODY).unwrap());
        let res = validate_withdrawal_outputs(&[txout(3000, RECIP)], &d, &c, 5000, 1000);
        assert!(matches!(
            res,
            Err(ContractError::WithdrawalAmountMismatch { .. })
        ));
    }
    #[test]
    fn outputs_zero_pay_rejected_even_when_fee_covers_amount() {
        let (d, c) = (hex::decode(RECIP).unwrap(), hex::decode(CUSTODY).unwrap());
        // All value returned to custody; fee bound equals amount → old code
        // accepted paid_to_dest=0. F5 forbids it.
        let res = validate_withdrawal_outputs(&[txout(5000, CUSTODY)], &d, &c, 5000, 5000);
        assert!(matches!(res, Err(ContractError::WithdrawalZeroPayout {})));
    }
    #[test]
    fn outputs_overpaid_rejected() {
        let (d, c) = (hex::decode(RECIP).unwrap(), hex::decode(CUSTODY).unwrap());
        let res = validate_withdrawal_outputs(&[txout(6000, RECIP)], &d, &c, 5000, 1000);
        assert!(matches!(
            res,
            Err(ContractError::WithdrawalAmountMismatch { .. })
        ));
    }
    #[test]
    fn outputs_third_party_rejected() {
        let (d, c) = (hex::decode(RECIP).unwrap(), hex::decode(CUSTODY).unwrap());
        let thief = "0014cccccccccccccccccccccccccccccccccccccccc";
        // recipient paid correctly, but an output siphons to a third address → theft
        let res = validate_withdrawal_outputs(
            &[txout(5000, RECIP), txout(100, thief)],
            &d,
            &c,
            5000,
            1000,
        );
        assert!(matches!(res, Err(ContractError::OutputToUnknownScript {})));
    }

    /// The whole reason RetireUnbacked exists: burning counterfeit wBTC must
    /// NOT create a claim on real vault BTC the way BurnForWithdrawal does.
    /// If a withdrawal ever appears here, retiring the 2026-08-01 forged supply
    /// would drain honest depositors' Bitcoin instead of cleaning up.
    #[test]
    fn retire_unbacked_burns_without_creating_a_withdrawal() {
        let mut deps = mock_dependencies();
        let env = mock_env();
        instantiate(
            deps.as_mut(),
            env.clone(),
            mock_info("admin", &[]),
            base_init(),
        )
        .unwrap();
        let denom = full_denom(&env, "wbtc");
        TOTAL_MINTED_SAT
            .save(deps.as_mut().storage, &9_000u64)
            .unwrap();

        let info = mock_info(
            "admin",
            &[Coin {
                denom: denom.clone(),
                amount: Uint128::from(4000u128),
            }],
        );
        let res = exec_retire_unbacked(deps.as_mut(), env.clone(), info).unwrap();

        assert_eq!(
            res.messages.len(),
            1,
            "should emit exactly one msg: the burn"
        );
        match &res.messages[0].msg {
            CosmosMsg::Custom(TokenFactoryMsg::BurnTokens {
                denom: d,
                amount,
                burn_from_address,
            }) => {
                assert_eq!(d, &denom);
                assert_eq!(*amount, Uint128::from(4000u128));
                assert_eq!(burn_from_address, env.contract.address.as_str());
            }
            other => panic!("expected BurnTokens, got {:?}", other),
        }
        // No withdrawal was queued — nothing can later claim vault BTC for this.
        assert!(
            WITHDRAWALS
                .range(deps.as_ref().storage, None, None, Order::Ascending)
                .next()
                .is_none(),
            "retire must NOT queue a withdrawal",
        );
        // Cap headroom is returned.
        assert_eq!(TOTAL_MINTED_SAT.load(deps.as_ref().storage).unwrap(), 5_000);
    }

    #[test]
    fn retire_unbacked_is_admin_only() {
        let mut deps = mock_dependencies();
        let env = mock_env();
        instantiate(
            deps.as_mut(),
            env.clone(),
            mock_info("admin", &[]),
            base_init(),
        )
        .unwrap();
        let denom = full_denom(&env, "wbtc");
        TOTAL_MINTED_SAT
            .save(deps.as_mut().storage, &9_000u64)
            .unwrap();
        let info = mock_info(
            "mallory",
            &[Coin {
                denom,
                amount: Uint128::from(4000u128),
            }],
        );
        assert!(matches!(
            exec_retire_unbacked(deps.as_mut(), env, info),
            Err(ContractError::Unauthorized {})
        ));
    }

    #[test]
    fn retire_unbacked_works_while_paused() {
        let mut deps = mock_dependencies();
        let env = mock_env();
        instantiate(
            deps.as_mut(),
            env.clone(),
            mock_info("admin", &[]),
            base_init(),
        )
        .unwrap();
        PAUSED.save(deps.as_mut().storage, &true).unwrap();
        let denom = full_denom(&env, "wbtc");
        TOTAL_MINTED_SAT
            .save(deps.as_mut().storage, &9_000u64)
            .unwrap();
        let info = mock_info(
            "admin",
            &[Coin {
                denom,
                amount: Uint128::from(4000u128),
            }],
        );
        exec_retire_unbacked(deps.as_mut(), env, info)
            .expect("cleanup must be possible during the halt the counterfeit caused");
    }

    #[test]
    fn instantiate_emits_create_denom() {
        let mut deps = mock_dependencies();
        let res = instantiate(
            deps.as_mut(),
            mock_env(),
            mock_info("admin", &[]),
            base_init(),
        )
        .unwrap();
        assert_eq!(res.messages.len(), 1, "instantiate should create the denom");
        match &res.messages[0].msg {
            CosmosMsg::Custom(TokenFactoryMsg::CreateDenom { subdenom }) => {
                assert_eq!(subdenom, "wbtc");
            }
            other => panic!("expected CreateDenom, got {:?}", other),
        }
    }

    #[test]
    fn burn_emits_tokenfactory_burn_from_contract() {
        let mut deps = mock_dependencies();
        let env = mock_env();
        instantiate(
            deps.as_mut(),
            env.clone(),
            mock_info("admin", &[]),
            base_init(),
        )
        .unwrap();
        let denom = full_denom(&env, "wbtc");
        TOTAL_MINTED_SAT
            .save(deps.as_mut().storage, &5000u64)
            .unwrap();
        let info = mock_info(
            "alice",
            &[Coin {
                denom: denom.clone(),
                amount: Uint128::from(5000u128),
            }],
        );
        let res = exec_burn(
            deps.as_mut(),
            env.clone(),
            info,
            DEST.into(),
            DEST_SCRIPT.into(),
        )
        .unwrap();
        assert_eq!(
            res.messages.len(),
            1,
            "burn should emit exactly one burn msg"
        );
        match &res.messages[0].msg {
            CosmosMsg::Custom(TokenFactoryMsg::BurnTokens {
                denom: d,
                amount,
                burn_from_address,
            }) => {
                assert_eq!(d, &denom);
                assert_eq!(*amount, Uint128::from(5000u128));
                // Burns from the contract's own balance (it holds the attached funds).
                assert_eq!(burn_from_address, env.contract.address.as_str());
            }
            other => panic!("expected BurnTokens, got {:?}", other),
        }
    }

    #[test]
    fn cancel_restores_cap_and_blocks_refulfill() {
        let mut deps = mock_dependencies();
        init_with_window(deps.as_mut());
        // Seed total_minted so the burn's checked_sub has headroom to free.
        TOTAL_MINTED_SAT
            .save(deps.as_mut().storage, &10_000u64)
            .unwrap();
        let id = do_burn(deps.as_mut(), "alice", 5000);
        assert_eq!(TOTAL_MINTED_SAT.load(deps.as_ref().storage).unwrap(), 5_000);

        // Non-admin cannot cancel.
        assert!(matches!(
            exec_cancel_withdrawal(deps.as_mut(), mock_env(), mock_info("rando", &[]), id),
            Err(ContractError::Unauthorized {})
        ));

        exec_cancel_withdrawal(deps.as_mut(), mock_env(), mock_info("admin", &[]), id).unwrap();
        let w = WITHDRAWALS.load(deps.as_ref().storage, id).unwrap();
        assert_eq!(w.status, WithdrawalStatus::Cancelled);
        // Cap headroom restored.
        assert_eq!(
            TOTAL_MINTED_SAT.load(deps.as_ref().storage).unwrap(),
            10_000
        );
        // A cancelled withdrawal can't then be fulfilled.
        assert!(matches!(
            exec_mark_fulfilled(deps.as_mut(), mock_env(), id, "00".into(), vec![], 0, 1),
            Err(ContractError::WithdrawalNotPending { .. })
        ));
    }

    // ── Catch-window + freeze tests ─────────────────────────────────────
    use cosmwasm_std::Timestamp;

    /// Instantiate with a 24h challenge window + a guardian "watcher".
    fn init_with_window(deps: cosmwasm_std::DepsMut) {
        let mut msg = base_init();
        msg.withdrawal_window_secs = 86_400;
        msg.guardian = Some("watcher".into());
        instantiate(deps, mock_env(), mock_info("admin", &[]), msg).unwrap();
    }

    #[test]
    fn burn_stamps_unlock_at_when_window_set() {
        let mut deps = mock_dependencies();
        init_with_window(deps.as_mut());
        let id = do_burn(deps.as_mut(), "alice", 5000);
        let w = WITHDRAWALS.load(deps.as_ref().storage, id).unwrap();
        let expected = mock_env().block.time.plus_seconds(86_400);
        assert_eq!(w.unlock_at, Some(expected));
    }

    #[test]
    fn pending_query_withholds_challenge_window_until_unlock() {
        let mut deps = mock_dependencies();
        init_with_window(deps.as_mut());
        let id = do_burn(deps.as_mut(), "alice", 5000);

        // Signers consume PendingWithdrawals, so a request must be invisible
        // until the challenge window expires. Auditors can still see it via
        // AllWithdrawals during the window.
        let now = mock_env().block.time;
        let pending = query_withdrawals(deps.as_ref(), None, None, true, now).unwrap();
        assert!(pending.withdrawals.is_empty());

        let all = query_withdrawals(deps.as_ref(), None, None, false, now).unwrap();
        assert_eq!(all.withdrawals.len(), 1);
        assert_eq!(all.withdrawals[0].id, id);

        let after_unlock = now.plus_seconds(86_401);
        let pending =
            query_withdrawals(deps.as_ref(), None, None, true, after_unlock).unwrap();
        assert_eq!(pending.withdrawals.len(), 1);
        assert_eq!(pending.withdrawals[0].id, id);

        exec_freeze_withdrawal(deps.as_mut(), mock_env(), mock_info("watcher", &[]), id).unwrap();
        let pending =
            query_withdrawals(deps.as_ref(), None, None, true, after_unlock).unwrap();
        assert!(pending.withdrawals.is_empty());
    }

    #[test]
    fn mark_fulfilled_rejected_inside_window() {
        // With a window set, fulfillment is blocked until unlock_at — before any
        // SPV work, so it's the first gate a relayer hits.
        let mut deps = mock_dependencies();
        init_with_window(deps.as_mut());
        let id = do_burn(deps.as_mut(), "alice", 5000);
        // env still at request time → inside the window.
        let res = exec_mark_fulfilled(deps.as_mut(), mock_env(), id, "00".into(), vec![], 0, 1);
        assert!(matches!(
            res,
            Err(ContractError::WithdrawalInChallengeWindow { .. })
        ));
    }

    #[test]
    fn mark_fulfilled_passes_window_after_unlock() {
        // After the window elapses, the window gate is cleared and we fall
        // through to the normal tx-parse path (malformed "00" → InvalidTx),
        // proving the window no longer blocks.
        let mut deps = mock_dependencies();
        init_with_window(deps.as_mut());
        let id = do_burn(deps.as_mut(), "alice", 5000);
        let mut env = mock_env();
        env.block.time = env.block.time.plus_seconds(86_401);
        let res = exec_mark_fulfilled(deps.as_mut(), env, id, "00".into(), vec![], 0, 1);
        assert!(!matches!(
            res,
            Err(ContractError::WithdrawalInChallengeWindow { .. })
        ));
    }

    #[test]
    fn guardian_and_admin_can_freeze_others_cannot() {
        let mut deps = mock_dependencies();
        init_with_window(deps.as_mut());
        let id = do_burn(deps.as_mut(), "alice", 5000);

        // Rando cannot freeze.
        assert!(matches!(
            exec_freeze_withdrawal(deps.as_mut(), mock_env(), mock_info("rando", &[]), id),
            Err(ContractError::Unauthorized {})
        ));
        // Guardian can.
        exec_freeze_withdrawal(deps.as_mut(), mock_env(), mock_info("watcher", &[]), id).unwrap();
        assert_eq!(
            WITHDRAWALS.load(deps.as_ref().storage, id).unwrap().status,
            WithdrawalStatus::Frozen
        );
    }

    #[test]
    fn frozen_withdrawal_cannot_be_fulfilled_even_after_window() {
        let mut deps = mock_dependencies();
        init_with_window(deps.as_mut());
        let id = do_burn(deps.as_mut(), "alice", 5000);
        exec_freeze_withdrawal(deps.as_mut(), mock_env(), mock_info("admin", &[]), id).unwrap();
        // Past the window, a frozen withdrawal still rejects with WithdrawalFrozen.
        let mut env = mock_env();
        env.block.time = env.block.time.plus_seconds(86_401);
        let res = exec_mark_fulfilled(deps.as_mut(), env, id, "00".into(), vec![], 0, 1);
        assert!(matches!(res, Err(ContractError::WithdrawalFrozen { .. })));
    }

    #[test]
    fn unfreeze_restores_pending_and_preserves_unlock_at() {
        let mut deps = mock_dependencies();
        init_with_window(deps.as_mut());
        let id = do_burn(deps.as_mut(), "alice", 5000);
        let unlock0 = WITHDRAWALS
            .load(deps.as_ref().storage, id)
            .unwrap()
            .unlock_at;
        exec_freeze_withdrawal(deps.as_mut(), mock_env(), mock_info("watcher", &[]), id).unwrap();
        assert!(matches!(
            exec_unfreeze_withdrawal(deps.as_mut(), mock_info("watcher", &[]), id),
            Err(ContractError::Unauthorized {})
        ));
        exec_unfreeze_withdrawal(deps.as_mut(), mock_info("admin", &[]), id).unwrap();
        let w = WITHDRAWALS.load(deps.as_ref().storage, id).unwrap();
        assert_eq!(w.status, WithdrawalStatus::Pending);
        assert_eq!(
            w.unlock_at, unlock0,
            "unfreeze must not reset/extend the window"
        );
    }

    #[test]
    fn frozen_withdrawal_can_be_cancelled_and_restores_cap() {
        let mut deps = mock_dependencies();
        init_with_window(deps.as_mut());
        TOTAL_MINTED_SAT
            .save(deps.as_mut().storage, &10_000u64)
            .unwrap();
        let id = do_burn(deps.as_mut(), "alice", 5000);
        assert_eq!(TOTAL_MINTED_SAT.load(deps.as_ref().storage).unwrap(), 5_000);
        exec_freeze_withdrawal(deps.as_mut(), mock_env(), mock_info("watcher", &[]), id).unwrap();
        // Cancel resolves a frozen (confirmed-fraud) withdrawal → refund + cap back.
        exec_cancel_withdrawal(deps.as_mut(), mock_env(), mock_info("admin", &[]), id).unwrap();
        assert_eq!(
            WITHDRAWALS.load(deps.as_ref().storage, id).unwrap().status,
            WithdrawalStatus::Cancelled
        );
        assert_eq!(
            TOTAL_MINTED_SAT.load(deps.as_ref().storage).unwrap(),
            10_000
        );
    }

    #[test]
    fn pending_withdrawal_cannot_be_cancelled_after_unlock() {
        let mut deps = mock_dependencies();
        init_with_window(deps.as_mut());
        let id = do_burn(deps.as_mut(), "alice", 5000);
        let mut after_unlock = mock_env();
        after_unlock.block.time = after_unlock.block.time.plus_seconds(86_400);
        let res = exec_cancel_withdrawal(
            deps.as_mut(),
            after_unlock,
            mock_info("admin", &[]),
            id,
        );
        assert!(matches!(
            res,
            Err(ContractError::WithdrawalCancellationClosed { .. })
        ));
        assert_eq!(
            WITHDRAWALS.load(deps.as_ref().storage, id).unwrap().status,
            WithdrawalStatus::Pending
        );
    }

    #[test]
    fn pending_withdrawal_cannot_be_frozen_after_unlock() {
        let mut deps = mock_dependencies();
        init_with_window(deps.as_mut());
        let id = do_burn(deps.as_mut(), "alice", 5000);
        let mut after_unlock = mock_env();
        after_unlock.block.time = after_unlock.block.time.plus_seconds(86_400);
        let res = exec_freeze_withdrawal(
            deps.as_mut(),
            after_unlock,
            mock_info("watcher", &[]),
            id,
        );
        assert!(matches!(
            res,
            Err(ContractError::WithdrawalFreezeWindowClosed { .. })
        ));
    }

    #[test]
    fn migrate_backfills_window_and_guardian() {
        // Simulate a pre-window instance: instantiate with window 0 / no guardian
        // (legacy), seed some accounting, then migrate and assert the new fields
        // are set WITHOUT disturbing total_minted / processed_txs.
        let mut deps = mock_dependencies();
        instantiate(
            deps.as_mut(),
            mock_env(),
            mock_info("admin", &[]),
            base_init(),
        )
        .unwrap();
        TOTAL_MINTED_SAT
            .save(deps.as_mut().storage, &1_442_413u64)
            .unwrap();
        PROCESSED_TXS
            .save(deps.as_mut().storage, "deadbeef".into(), &())
            .unwrap();

        let msg = MigrateMsg {
            withdrawal_window_secs: None,
            guardian: Some("watcher".into()),
            recovery_mint_amount_sat: None,
            recovery_mint_recipient: None,
            resolve_exploit_withdrawals_20260802: false,
            seed_vault_change_denylist_20260804: false,
            max_deposit_sat: None,
            max_mint_per_day_sat: None,
        };
        migrate(deps.as_mut(), mock_env(), msg).unwrap();

        let cfg = CONFIG.load(deps.as_ref().storage).unwrap();
        assert_eq!(
            cfg.withdrawal_window_secs, 86_400,
            "defaults to 24h when unset"
        );
        assert_eq!(cfg.guardian, Some(cosmwasm_std::Addr::unchecked("watcher")));
        // Accounting + idempotency untouched by the migrate.
        assert_eq!(
            TOTAL_MINTED_SAT.load(deps.as_ref().storage).unwrap(),
            1_442_413
        );
        assert!(PROCESSED_TXS.has(deps.as_ref().storage, "deadbeef".into()));
        // Silence unused-import warning for Timestamp on some toolchains.
        let _ = Timestamp::from_seconds(0);
    }

    #[test]
    fn migrate_canonicalizes_exact_legacy_withdrawal_one() {
        #[derive(serde::Deserialize, serde::Serialize)]
        struct LegacyWithdrawal {
            id: u64,
            burner: Addr,
            amount_sat: u64,
            btc_destination_address: String,
            requested_at_height: u64,
            status: WithdrawalStatus,
            btc_txid: Option<String>,
        }
        const LEGACY: Map<u64, LegacyWithdrawal> = Map::new("withdrawals");

        let mut deps = mock_dependencies();
        instantiate(
            deps.as_mut(),
            mock_env(),
            mock_info("admin", &[]),
            base_init(),
        )
        .unwrap();
        LEGACY
            .save(
                deps.as_mut().storage,
                1,
                &LegacyWithdrawal {
                    id: 1,
                    burner: Addr::unchecked(
                        "dungeon13x4pynlp86prhcmtns742kgsgu7pjtzj72eycc",
                    ),
                    amount_sat: 81_731,
                    btc_destination_address: "34rPVXemWemaNkErgvk1F2SWhFKwP2byDr".into(),
                    requested_at_height: 16_622_845,
                    status: WithdrawalStatus::Cancelled,
                    btc_txid: None,
                },
            )
            .unwrap();
        assert!(WITHDRAWALS.load(deps.as_ref().storage, 1).is_err());

        migrate(
            deps.as_mut(),
            mock_env(),
            MigrateMsg {
                withdrawal_window_secs: None,
                guardian: None,
                recovery_mint_amount_sat: None,
                recovery_mint_recipient: None,
                resolve_exploit_withdrawals_20260802: false,
                seed_vault_change_denylist_20260804: false,
                max_deposit_sat: None,
                max_mint_per_day_sat: None,
            },
        )
        .unwrap();

        let repaired = WITHDRAWALS.load(deps.as_ref().storage, 1).unwrap();
        assert_eq!(repaired.status, WithdrawalStatus::Cancelled);
        assert_eq!(
            repaired.btc_destination_script,
            "a91422ae202b930427e3940961533d1d80a987ab069f87"
        );
        assert!(LEGACY_WITHDRAWAL_REPAIR_20260809
            .load(deps.as_ref().storage)
            .unwrap());
    }

    #[test]
    fn migrate_preserves_same_day_mint_counter() {
        let mut deps = mock_dependencies();
        instantiate(
            deps.as_mut(),
            mock_env(),
            mock_info("admin", &[]),
            base_init(),
        )
        .unwrap();
        let day = mock_env().block.time.seconds() / 86_400;
        MINT_DAY_UTC.save(deps.as_mut().storage, &day).unwrap();
        MINTED_TODAY_SAT
            .save(deps.as_mut().storage, &4_200_000)
            .unwrap();

        migrate(
            deps.as_mut(),
            mock_env(),
            MigrateMsg {
                withdrawal_window_secs: None,
                guardian: None,
                recovery_mint_amount_sat: None,
                recovery_mint_recipient: None,
                resolve_exploit_withdrawals_20260802: false,
                seed_vault_change_denylist_20260804: false,
                max_deposit_sat: None,
                max_mint_per_day_sat: None,
            },
        )
        .unwrap();

        assert_eq!(MINT_DAY_UTC.load(deps.as_ref().storage).unwrap(), day);
        assert_eq!(
            MINTED_TODAY_SAT.load(deps.as_ref().storage).unwrap(),
            4_200_000
        );
    }

    #[test]
    fn migrate_one_shot_surplus_recovery_mints_once_and_latches() {
        let mut deps = mock_dependencies();
        let mut init = base_init();
        init.max_bridged_sat = 100_000_000; // match live mainnet cap
        instantiate(deps.as_mut(), mock_env(), mock_info("admin", &[]), init).unwrap();
        TOTAL_MINTED_SAT
            .save(deps.as_mut().storage, &18_689_629u64)
            .unwrap();

        let msg = MigrateMsg {
            withdrawal_window_secs: Some(28_800),
            guardian: None,
            recovery_mint_amount_sat: Some(57_247),
            recovery_mint_recipient: Some("lee-recovery".into()),
            resolve_exploit_withdrawals_20260802: false,
            seed_vault_change_denylist_20260804: false,
            max_deposit_sat: None,
            max_mint_per_day_sat: None,
        };
        let res = migrate(deps.as_mut(), mock_env(), msg).unwrap();
        assert!(
            res.messages.len() == 1,
            "must emit exactly one tokenfactory mint"
        );
        assert_eq!(
            TOTAL_MINTED_SAT.load(deps.as_ref().storage).unwrap(),
            18_746_876
        );
        assert!(ONE_SHOT_SURPLUS_RECOVERY_20260725
            .load(deps.as_ref().storage)
            .unwrap());

        // Second migrate with the same recovery fields must NOT mint again.
        let msg2 = MigrateMsg {
            withdrawal_window_secs: None,
            guardian: None,
            recovery_mint_amount_sat: Some(57_247),
            recovery_mint_recipient: Some("lee-recovery".into()),
            resolve_exploit_withdrawals_20260802: false,
            seed_vault_change_denylist_20260804: false,
            max_deposit_sat: None,
            max_mint_per_day_sat: None,
        };
        let res2 = migrate(deps.as_mut(), mock_env(), msg2).unwrap();
        assert!(res2.messages.is_empty());
        assert_eq!(
            TOTAL_MINTED_SAT.load(deps.as_ref().storage).unwrap(),
            18_746_876
        );
    }

    #[test]
    fn migrate_rejects_recovery_above_surplus_cap() {
        let mut deps = mock_dependencies();
        instantiate(
            deps.as_mut(),
            mock_env(),
            mock_info("admin", &[]),
            base_init(),
        )
        .unwrap();
        let msg = MigrateMsg {
            withdrawal_window_secs: None,
            guardian: None,
            recovery_mint_amount_sat: Some(57_248),
            recovery_mint_recipient: Some("lee-recovery".into()),
            resolve_exploit_withdrawals_20260802: false,
            seed_vault_change_denylist_20260804: false,
            max_deposit_sat: None,
            max_mint_per_day_sat: None,
        };
        assert!(migrate(deps.as_mut(), mock_env(), msg).is_err());
    }

    #[test]
    fn migrate_resolves_only_exact_frozen_exploit_withdrawals_without_supply_change() {
        let mut deps = mock_dependencies();
        instantiate(
            deps.as_mut(),
            mock_env(),
            mock_info("admin", &[]),
            base_init(),
        )
        .unwrap();
        TOTAL_MINTED_SAT
            .save(deps.as_mut().storage, &37_206_035u64)
            .unwrap();

        let attacker = cosmwasm_std::Addr::unchecked(INCIDENT_ATTACKER);
        let common = |id: u64, amount_sat: u64| Withdrawal {
            id,
            burner: attacker.clone(),
            amount_sat,
            btc_destination_address: "bc1qee0ral8flzdq62lrszkxjkxa7a6fxdjcqwh6tm".into(),
            btc_destination_script: INCIDENT_DESTINATION_SCRIPT.into(),
            requested_at_height: 18_451_457,
            status: WithdrawalStatus::Frozen,
            btc_txid: None,
            unlock_at: None,
            payout_txid: None,
            allowance_consumed_sat: 0,
        };
        WITHDRAWALS
            .save(
                deps.as_mut().storage,
                INCIDENT_PAID_WITHDRAWAL_ID,
                &common(
                    INCIDENT_PAID_WITHDRAWAL_ID,
                    INCIDENT_PAID_WITHDRAWAL_AMOUNT_SAT,
                ),
            )
            .unwrap();
        WITHDRAWALS
            .save(
                deps.as_mut().storage,
                INCIDENT_VOID_WITHDRAWAL_ID,
                &common(
                    INCIDENT_VOID_WITHDRAWAL_ID,
                    INCIDENT_VOID_WITHDRAWAL_AMOUNT_SAT,
                ),
            )
            .unwrap();

        let msg = MigrateMsg {
            withdrawal_window_secs: None,
            guardian: None,
            recovery_mint_amount_sat: None,
            recovery_mint_recipient: None,
            resolve_exploit_withdrawals_20260802: true,
            seed_vault_change_denylist_20260804: false,
            max_deposit_sat: None,
            max_mint_per_day_sat: None,
        };
        let res = migrate(deps.as_mut(), mock_env(), msg).unwrap();
        assert!(
            res.messages.is_empty(),
            "cleanup must never mint, burn, or send funds"
        );
        assert_eq!(
            TOTAL_MINTED_SAT.load(deps.as_ref().storage).unwrap(),
            37_206_035,
            "the withdrawal burns already changed supply/accounting"
        );

        let paid = WITHDRAWALS
            .load(deps.as_ref().storage, INCIDENT_PAID_WITHDRAWAL_ID)
            .unwrap();
        assert_eq!(paid.status, WithdrawalStatus::Fulfilled);
        assert_eq!(paid.btc_txid.as_deref(), Some(INCIDENT_PAID_TXID_INTERNAL));
        let voided = WITHDRAWALS
            .load(deps.as_ref().storage, INCIDENT_VOID_WITHDRAWAL_ID)
            .unwrap();
        assert_eq!(voided.status, WithdrawalStatus::Voided);
        assert_eq!(voided.btc_txid, None);
        assert_eq!(
            FULFILLED_BTC_TXIDS
                .load(
                    deps.as_ref().storage,
                    INCIDENT_PAID_TXID_INTERNAL.to_string()
                )
                .unwrap(),
            INCIDENT_PAID_WITHDRAWAL_ID
        );
        assert!(INCIDENT_WITHDRAWAL_CLEANUP_20260802
            .load(deps.as_ref().storage)
            .unwrap());

        let second = MigrateMsg {
            withdrawal_window_secs: None,
            guardian: None,
            recovery_mint_amount_sat: None,
            recovery_mint_recipient: None,
            resolve_exploit_withdrawals_20260802: true,
            seed_vault_change_denylist_20260804: false,
            max_deposit_sat: None,
            max_mint_per_day_sat: None,
        };
        let res2 = migrate(deps.as_mut(), mock_env(), second).unwrap();
        assert!(res2.messages.is_empty());
        assert!(res2.attributes.iter().any(|a| {
            a.key == "incident_withdrawal_cleanup_20260802" && a.value == "already_done"
        }));
    }

    #[test]
    fn credit_redeem_allowance_saturates_and_stacks() {
        let mut deps = mock_dependencies();
        let alice = Addr::unchecked("alice");
        credit_redeem_allowance(deps.as_mut().storage, &alice, 10_000).unwrap();
        credit_redeem_allowance(deps.as_mut().storage, &alice, 5_000).unwrap();
        assert_eq!(
            REDEEM_ALLOWANCE
                .load(deps.as_ref().storage, &alice)
                .unwrap(),
            15_000
        );
    }

    #[test]
    fn cancel_restores_redeem_allowance_when_gated() {
        let mut deps = mock_dependencies();
        init_with_window(deps.as_mut());
        REDEEM_GATED.save(deps.as_mut().storage, &true).unwrap();
        credit_redeem_allowance(
            deps.as_mut().storage,
            &Addr::unchecked("alice"),
            5_000,
        )
        .unwrap();
        let id = do_burn(deps.as_mut(), "alice", 5000);
        assert_eq!(
            REDEEM_ALLOWANCE
                .may_load(deps.as_ref().storage, &Addr::unchecked("alice"))
                .unwrap()
                .unwrap_or(0),
            0,
            "burn must consume allowance under the gate"
        );
        exec_cancel_withdrawal(deps.as_mut(), mock_env(), mock_info("admin", &[]), id).unwrap();
        assert_eq!(
            REDEEM_ALLOWANCE
                .load(deps.as_ref().storage, &Addr::unchecked("alice"))
                .unwrap(),
            5_000,
            "cancel must restore the consumed entitlement"
        );
    }

    #[test]
    fn deny_withdrawal_change_marks_tx_and_custody_outpoints() {
        let mut deps = mock_dependencies();
        let custody = hex::decode(CUSTODY).unwrap();
        let recip = hex::decode(RECIP).unwrap();
        let outs = [
            crate::btc_tx::TxOutput {
                value_sat: 5000,
                script_pubkey: recip,
            },
            crate::btc_tx::TxOutput {
                value_sat: 3000,
                script_pubkey: custody.clone(),
            },
        ];
        deny_withdrawal_change_as_deposits(
            deps.as_mut().storage,
            "deadbeef",
            &outs,
            &custody,
        )
        .unwrap();
        assert!(PROCESSED_TXS.has(deps.as_ref().storage, "deadbeef".into()));
        assert!(!PROCESSED_OUTPOINTS.has(deps.as_ref().storage, ("deadbeef".into(), 0)));
        assert!(PROCESSED_OUTPOINTS.has(deps.as_ref().storage, ("deadbeef".into(), 1)));
    }

    #[test]
    fn mint_rejects_fulfilled_withdrawal_payout_txid() {
        let mut deps = mock_dependencies();
        instantiate(
            deps.as_mut(),
            mock_env(),
            mock_info("admin", &[]),
            base_init(),
        )
        .unwrap();
        // Minimal parseable legacy tx from btc_tx unit tests.
        let raw_hex = "010000000100000000000000000000000000000000000000000000000000000000000000000000000000ffffffff0139300000000000000000000000";
        let parsed = parse_tx(&hex::decode(raw_hex).unwrap()).unwrap();
        let tx_id = hex::encode(parsed.txid);
        FULFILLED_BTC_TXIDS
            .save(deps.as_mut().storage, tx_id.clone(), &7u64)
            .unwrap();
        let mint = ExecuteMsg::MintFromDeposit {
            ticket_id: "ticket-fulfilled-payout".into(),
            raw_tx_hex: raw_hex.into(),
            merkle_proof: vec![],
            position_bits: 0,
            block_height: 1,
            vout: 0,
            amount_sat: 12345,
            recipient: "alice".into(),
        };
        let res = execute(deps.as_mut(), mock_env(), mock_info("admin", &[]), mint);
        assert!(
            matches!(res, Err(ContractError::TxAlreadyProcessed { .. })),
            "fulfilled payout must be unmintable, got {:?}",
            res,
        );
    }

    /// The incident paid-txid constant must be the byte-reversal of the
    /// explorer/display hex in the comment. A one-line mismatch previously
    /// marked a fake hex "used" while the real Bitcoin payment stayed free.
    #[test]
    fn incident_paid_txid_matches_display_byte_reversal() {
        let display = hex::decode(INCIDENT_PAID_TXID_DISPLAY).expect("display hex");
        assert_eq!(display.len(), 32);
        let mut internal = display;
        internal.reverse();
        assert_eq!(
            hex::encode(&internal),
            INCIDENT_PAID_TXID_INTERNAL,
            "INCIDENT_PAID_TXID_INTERNAL must equal reverse(INCIDENT_PAID_TXID_DISPLAY)"
        );
        assert_ne!(
            INCIDENT_PAID_TXID_INTERNAL, INCIDENT_PAID_TXID_CORRUPT_INTERNAL,
            "corrupt sentinel must stay distinct from the real constant"
        );
    }

    #[test]
    fn migrate_seeds_vault_change_denylist_and_corrects_incident_txid() {
        let mut deps = mock_dependencies();
        instantiate(
            deps.as_mut(),
            mock_env(),
            mock_info("admin", &[]),
            base_init(),
        )
        .unwrap();

        // Simulate live: corrupt hex marked fulfilled for wd7; real payment free.
        FULFILLED_BTC_TXIDS
            .save(
                deps.as_mut().storage,
                INCIDENT_PAID_TXID_CORRUPT_INTERNAL.to_string(),
                &INCIDENT_PAID_WITHDRAWAL_ID,
            )
            .unwrap();
        WITHDRAWALS
            .save(
                deps.as_mut().storage,
                INCIDENT_PAID_WITHDRAWAL_ID,
                &Withdrawal {
                    id: INCIDENT_PAID_WITHDRAWAL_ID,
                    burner: cosmwasm_std::Addr::unchecked(INCIDENT_ATTACKER),
                    amount_sat: INCIDENT_PAID_WITHDRAWAL_AMOUNT_SAT,
                    btc_destination_address: "bc1qee0ral8flzdq62lrszkxjkxa7a6fxdjcqwh6tm".into(),
                    btc_destination_script: INCIDENT_DESTINATION_SCRIPT.into(),
                    requested_at_height: 1,
                    status: WithdrawalStatus::Fulfilled,
                    btc_txid: Some(INCIDENT_PAID_TXID_CORRUPT_INTERNAL.to_string()),
                    unlock_at: None,
                    payout_txid: None,
                    allowance_consumed_sat: 0,
                },
            )
            .unwrap();

        let msg = MigrateMsg {
            withdrawal_window_secs: None,
            guardian: None,
            recovery_mint_amount_sat: None,
            recovery_mint_recipient: None,
            resolve_exploit_withdrawals_20260802: false,
            seed_vault_change_denylist_20260804: true,
            max_deposit_sat: None,
            max_mint_per_day_sat: None,
        };
        let res = migrate(deps.as_mut(), mock_env(), msg).unwrap();
        assert!(res.attributes.iter().any(|a| {
            a.key == "vault_change_denylist_20260804" && a.value == "completed"
        }));

        for txid in VAULT_CHANGE_DENYLIST_TXIDS {
            assert!(
                PROCESSED_TXS.has(deps.as_ref().storage, (*txid).to_string()),
                "missing PROCESSED_TXS for {txid}"
            );
            assert!(
                PROCESSED_OUTPOINTS.has(
                    deps.as_ref().storage,
                    ((*txid).to_string(), VAULT_CHANGE_VOUT)
                ),
                "missing change outpoint for {txid}"
            );
        }
        assert!(!FULFILLED_BTC_TXIDS.has(
            deps.as_ref().storage,
            INCIDENT_PAID_TXID_CORRUPT_INTERNAL.to_string()
        ));
        assert_eq!(
            FULFILLED_BTC_TXIDS
                .load(
                    deps.as_ref().storage,
                    INCIDENT_PAID_TXID_INTERNAL.to_string()
                )
                .unwrap(),
            INCIDENT_PAID_WITHDRAWAL_ID
        );
        let paid = WITHDRAWALS
            .load(deps.as_ref().storage, INCIDENT_PAID_WITHDRAWAL_ID)
            .unwrap();
        assert_eq!(paid.btc_txid.as_deref(), Some(INCIDENT_PAID_TXID_INTERNAL));
        assert!(VAULT_CHANGE_DENYLIST_20260804
            .load(deps.as_ref().storage)
            .unwrap());

        // Second migrate is a no-op latch.
        let second = MigrateMsg {
            withdrawal_window_secs: None,
            guardian: None,
            recovery_mint_amount_sat: None,
            recovery_mint_recipient: None,
            resolve_exploit_withdrawals_20260802: false,
            seed_vault_change_denylist_20260804: true,
            max_deposit_sat: None,
            max_mint_per_day_sat: None,
        };
        let res2 = migrate(deps.as_mut(), mock_env(), second).unwrap();
        assert!(res2.attributes.iter().any(|a| {
            a.key == "vault_change_denylist_20260804" && a.value == "already_done"
        }));
    }

    // ── Audit 2026-12-11: pre-broadcast payout commitment ───────────────
    const BASE_CUSTODY: &str = "00140000000000000000000000000000000000000000";

    /// Legacy tx: one input `prev`, outputs (value, script_hex).
    fn payout_tx(prev: u8, outs: &[(u64, &str)]) -> String {
        let mut v = vec![1u8, 0, 0, 0, 1];
        v.extend_from_slice(&[prev; 32]);
        v.extend_from_slice(&0u32.to_le_bytes());
        v.push(0);
        v.extend_from_slice(&[0xff; 4]);
        v.push(outs.len() as u8);
        for (val, spk) in outs {
            let spk = hex::decode(spk).unwrap();
            v.extend_from_slice(&val.to_le_bytes());
            v.push(spk.len() as u8);
            v.extend_from_slice(&spk);
        }
        v.extend_from_slice(&[0; 4]);
        hex::encode(v)
    }

    fn commit(deps: DepsMut, env: Env, id: u64, tx: &str) -> Result<Response<TokenFactoryMsg>, ContractError> {
        execute(
            deps,
            env,
            mock_info("admin", &[]),
            ExecuteMsg::CommitWithdrawalPayout { id, raw_tx_hex: tx.into() },
        )
    }

    #[test]
    fn committed_payout_change_cannot_be_minted() {
        let mut deps = mock_dependencies();
        instantiate(deps.as_mut(), mock_env(), mock_info("admin", &[]), base_init()).unwrap();
        let id = do_burn(deps.as_mut(), "alice", 5000);
        let tx = payout_tx(0x01, &[(5000, DEST_SCRIPT), (40_000, BASE_CUSTODY)]);
        commit(deps.as_mut(), mock_env(), id, &tx).unwrap();
        // Before any MarkWithdrawalFulfilled, the change output is unmintable.
        let mint = ExecuteMsg::MintFromDeposit {
            ticket_id: "t".into(),
            raw_tx_hex: tx,
            merkle_proof: vec![],
            position_bits: 0,
            block_height: 1,
            vout: 1,
            amount_sat: 40_000,
            recipient: "mallory".into(),
        };
        let res = execute(deps.as_mut(), mock_env(), mock_info("admin", &[]), mint);
        assert!(matches!(res, Err(ContractError::TxAlreadyProcessed { .. })), "{res:?}");
    }

    #[test]
    fn commit_rejects_invalid_outputs_and_double_commit() {
        let mut deps = mock_dependencies();
        instantiate(deps.as_mut(), mock_env(), mock_info("admin", &[]), base_init()).unwrap();
        let id = do_burn(deps.as_mut(), "alice", 5000);
        let theft = payout_tx(0x01, &[(5000, DEST_SCRIPT), (40_000, RECIP)]);
        assert!(matches!(
            commit(deps.as_mut(), mock_env(), id, &theft),
            Err(ContractError::OutputToUnknownScript {})
        ));
        assert!(matches!(
            execute(
                deps.as_mut(),
                mock_env(),
                mock_info("rando", &[]),
                ExecuteMsg::CommitWithdrawalPayout {
                    id,
                    raw_tx_hex: payout_tx(0x01, &[(5000, DEST_SCRIPT)]),
                },
            ),
            Err(ContractError::Unauthorized {})
        ));
        commit(deps.as_mut(), mock_env(), id, &payout_tx(0x01, &[(5000, DEST_SCRIPT)])).unwrap();
        assert!(matches!(
            commit(deps.as_mut(), mock_env(), id, &payout_tx(0x02, &[(5000, DEST_SCRIPT)])),
            Err(ContractError::PayoutAlreadyCommitted { .. })
        ));
    }

    #[test]
    fn fulfillment_only_accepts_the_committed_txid() {
        let mut deps = mock_dependencies();
        instantiate(deps.as_mut(), mock_env(), mock_info("admin", &[]), base_init()).unwrap();
        let id = do_burn(deps.as_mut(), "alice", 5000);
        // A historical payment to the same address + amount cannot settle it.
        let historical = payout_tx(0x09, &[(5000, DEST_SCRIPT)]);
        assert!(matches!(
            exec_mark_fulfilled(deps.as_mut(), mock_env(), id, historical.clone(), vec![], 0, 1),
            Err(ContractError::PayoutNotCommitted { .. })
        ));
        commit(deps.as_mut(), mock_env(), id, &payout_tx(0x01, &[(5000, DEST_SCRIPT)])).unwrap();
        assert!(matches!(
            exec_mark_fulfilled(deps.as_mut(), mock_env(), id, historical, vec![], 0, 1),
            Err(ContractError::PayoutTxidMismatch { .. })
        ));
    }

    #[test]
    fn cancel_restores_only_the_allowance_the_burn_consumed() {
        let mut deps = mock_dependencies();
        init_with_window(deps.as_mut());
        // Burn while ungated (consumes nothing), then the gate turns on.
        let id = do_burn(deps.as_mut(), "mallory", 5000);
        REDEEM_GATED.save(deps.as_mut().storage, &true).unwrap();
        exec_cancel_withdrawal(deps.as_mut(), mock_env(), mock_info("admin", &[]), id).unwrap();
        assert_eq!(
            REDEEM_ALLOWANCE
                .may_load(deps.as_ref().storage, &Addr::unchecked("mallory"))
                .unwrap()
                .unwrap_or(0),
            0,
            "a pre-gate burn must not turn into a gated claim on cancel"
        );
    }
}
