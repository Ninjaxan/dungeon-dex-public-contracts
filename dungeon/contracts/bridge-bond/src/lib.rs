//! bridge-bond — the Level-3 economic-security tier for the Dungeon BTC bridge.
//!
//! Federation members lock a $DGN bond. The amount of BTC the bridge may custody
//! is capped at a conservative fraction of the bond's USD value, so theft is
//! economically irrational. This increment implements bond / unbond / cap; the
//! permissionless fraud-proof + collective slash + victim claim is the next
//! increment.

pub mod btc_tx;
pub mod error;
pub mod msg;
pub mod state;

pub use crate::error::ContractError;

use cosmwasm_std::{
    coins, entry_point, Addr, BankMsg, Binary, Deps, DepsMut, Env, MessageInfo, Order, QuerierWrapper,
    Response, StdResult, Uint128, Uint256,
};
use cosmwasm_std::to_json_binary;
use cw2::set_contract_version;

use crate::msg::{
    CapResponse, ConfigResponse, ExecuteMsg, InstantiateMsg, MemberBondResponse, MembersResponse,
    MigrateMsg, QueryMsg, SlashInfoResponse, StatusResponse, WbtcIsFulfilledResponse,
    WbtcMintConfigResponse, WbtcMintQuery, WbtcStatusResponse,
};
use crate::state::{
    Config, Prices, SlashInfo, UnbondEntry, BONDS, CONFIG, MEMBERS, PRICES, SLASHED, SLASH_INFO,
    TOTAL_BOND, TOTAL_UNBONDING, UNBONDING,
};

const CONTRACT_NAME: &str = "crates.io:bridge-bond";
const CONTRACT_VERSION: &str = env!("CARGO_PKG_VERSION");

#[entry_point]
pub fn instantiate(
    deps: DepsMut,
    env: Env,
    _info: MessageInfo,
    msg: InstantiateMsg,
) -> Result<Response, ContractError> {
    set_contract_version(deps.storage, CONTRACT_NAME, CONTRACT_VERSION)?;
    if msg.cap_ratio_bps > 10_000 || msg.bounty_bps > 10_000 {
        return Err(ContractError::InvalidBps {});
    }
    let admin = deps.api.addr_validate(&msg.admin)?;
    CONFIG.save(deps.storage, &Config {
        admin,
        denom: msg.denom,
        cap_ratio_bps: msg.cap_ratio_bps,
        unbond_period_secs: msg.unbond_period_secs,
        bounty_bps: msg.bounty_bps,
        bounty_cap_sat: msg.bounty_cap_sat,
        price_staleness_secs: msg.price_staleness_secs,
        wbtc_mint: deps.api.addr_validate(&msg.wbtc_mint)?,
        spv_contract: deps.api.addr_validate(&msg.spv_contract)?,
    })?;
    PRICES.save(deps.storage, &Prices {
        dgn_price_usd_e6: msg.dgn_price_usd_e6,
        btc_price_usd: msg.btc_price_usd,
        updated_at: env.block.time.seconds(),
    })?;
    for m in &msg.members {
        MEMBERS.save(deps.storage, &deps.api.addr_validate(m)?, &())?;
    }
    TOTAL_BOND.save(deps.storage, &Uint128::zero())?;
    TOTAL_UNBONDING.save(deps.storage, &Uint128::zero())?;
    SLASHED.save(deps.storage, &false)?;
    Ok(Response::new().add_attribute("action", "instantiate").add_attribute("admin", msg.admin))
}

#[entry_point]
pub fn execute(
    deps: DepsMut,
    env: Env,
    info: MessageInfo,
    msg: ExecuteMsg,
) -> Result<Response, ContractError> {
    match msg {
        ExecuteMsg::Bond {} => exec_bond(deps, info),
        ExecuteMsg::RequestUnbond { amount } => exec_request_unbond(deps, env, info, amount),
        ExecuteMsg::WithdrawBond {} => exec_withdraw(deps, env, info),
        ExecuteMsg::UpdatePrices { dgn_price_usd_e6, btc_price_usd } =>
            exec_update_prices(deps, env, info, dgn_price_usd_e6, btc_price_usd),
        ExecuteMsg::UpdateConfig {
            admin, cap_ratio_bps, unbond_period_secs, bounty_bps, bounty_cap_sat,
            price_staleness_secs, add_members, remove_members,
        } => exec_update_config(deps, info, admin, cap_ratio_bps, unbond_period_secs, bounty_bps,
            bounty_cap_sat, price_staleness_secs, add_members, remove_members),
        ExecuteMsg::SubmitFraudProof {
            spending_tx_hex, spending_merkle_proof, spending_position_bits, spending_block_height,
            input_index, prevout_tx_hex, prevout_merkle_proof, prevout_position_bits,
            prevout_block_height,
        } => exec_submit_fraud_proof(
            deps, env, info, spending_tx_hex, spending_merkle_proof, spending_position_bits,
            spending_block_height, input_index, prevout_tx_hex, prevout_merkle_proof,
            prevout_position_bits, prevout_block_height,
        ),
    }
}

fn not_slashed(deps: &DepsMut) -> Result<(), ContractError> {
    if SLASHED.load(deps.storage)? {
        return Err(ContractError::Slashed {});
    }
    Ok(())
}

/// Permissionless fraud proof (spec §5.2). Anyone can prove the federation
/// moved a CUSTODY utxo in a confirmed BTC tx that is NOT a recorded fulfilled
/// withdrawal. If proven, the bond is slashed (frozen) and the submitter earns
/// the bounty. This is the teeth behind the economic cap — it makes theft cost
/// the federation its $DGN.
///
/// Verification chain (all must hold):
///   1. `spending_tx` is SPV-confirmed (included + ≥ min_conf deep).
///   2. `prevout_tx` is the tx that `spending_tx.inputs[input_index]` references
///      (its txid matches the input's prev_txid) AND is itself SPV-confirmed.
///   3. The consumed output `prevout_tx.outputs[prev_vout]` pays the CUSTODY
///      scriptPubKey — i.e. the input genuinely spends bridge custody.
///   4. `spending_tx`'s txid is NOT in wbtc-mint's fulfilled-withdrawal set —
///      i.e. this custody move was NOT an authorized user redemption.
#[allow(clippy::too_many_arguments)]
fn exec_submit_fraud_proof(
    deps: DepsMut,
    env: Env,
    info: MessageInfo,
    spending_tx_hex: String,
    spending_merkle_proof: Vec<String>,
    spending_position_bits: u32,
    spending_block_height: u32,
    input_index: u32,
    prevout_tx_hex: String,
    prevout_merkle_proof: Vec<String>,
    prevout_position_bits: u32,
    prevout_block_height: u32,
) -> Result<Response, ContractError> {
    // Idempotent: once slashed, the federation is already frozen.
    if SLASHED.load(deps.storage)? {
        return Err(ContractError::AlreadySlashed {});
    }
    let cfg = CONFIG.load(deps.storage)?;

    // Custody scriptPubKey + confirmation depth come from wbtc-mint (single
    // source of truth — the same script deposits are watched against).
    let wcfg: WbtcMintConfigResponse = deps
        .querier
        .query_wasm_smart(cfg.wbtc_mint.to_string(), &WbtcMintQuery::Config {})?;
    let custody_script = hex::decode(&wcfg.deposit_script_hex)
        .map_err(|e| ContractError::BadCustodyScript { reason: e.to_string() })?;
    let min_conf = wcfg.min_confirmations;

    // (1) Parse + SPV-verify the spending tx.
    let spending_raw = hex::decode(spending_tx_hex.trim())
        .map_err(|e| ContractError::InvalidTx { reason: format!("spending hex: {e}") })?;
    let spending = btc_tx::parse_tx(&spending_raw)?;
    let spending_txid_hex = hex::encode(spending.txid);
    spv_verify(
        deps.querier, &cfg.spv_contract, &spending_txid_hex, spending_merkle_proof,
        spending_position_bits, spending_block_height, min_conf, "spending",
    )?;

    // (2) The named input + its referenced prevout.
    let inp = spending.inputs.get(input_index as usize).ok_or(
        ContractError::InputIndexOutOfBounds { idx: input_index, n_inputs: spending.inputs.len() },
    )?;
    let prevout_raw = hex::decode(prevout_tx_hex.trim())
        .map_err(|e| ContractError::InvalidTx { reason: format!("prevout hex: {e}") })?;
    let prevout = btc_tx::parse_tx(&prevout_raw)?;
    if prevout.txid != inp.prev_txid {
        return Err(ContractError::PrevoutMismatch {});
    }
    let prevout_txid_hex = hex::encode(prevout.txid);
    spv_verify(
        deps.querier, &cfg.spv_contract, &prevout_txid_hex, prevout_merkle_proof,
        prevout_position_bits, prevout_block_height, min_conf, "prevout",
    )?;

    // (3) The consumed output must pay the custody scriptPubKey.
    let consumed = prevout.outputs.get(inp.prev_vout as usize).ok_or(
        ContractError::VoutOutOfBounds { vout: inp.prev_vout, n_outputs: prevout.outputs.len() },
    )?;
    if consumed.script_pubkey != custody_script {
        return Err(ContractError::NotCustodyInput {});
    }

    // (4) The spend must NOT be an authorized withdrawal payout: either already
    // fulfilled, or committed by the signing workflow BEFORE broadcast. The
    // commitment closes the race where an observer submits a legitimate payout
    // here before MarkWithdrawalFulfilled lands.
    let ful: WbtcIsFulfilledResponse = deps.querier.query_wasm_smart(
        cfg.wbtc_mint.to_string(),
        &WbtcMintQuery::IsFulfilledTxid { btc_txid: spending_txid_hex.clone() },
    )?;
    if ful.fulfilled || ful.committed_withdrawal_id.is_some() {
        return Err(ContractError::NotFraud {});
    }

    // ── Fraud proven → slash ────────────────────────────────────────────────
    // Unbonding funds are still locked and frozen by the slash, so they count.
    let total = TOTAL_BOND.load(deps.storage)?
        + TOTAL_UNBONDING.may_load(deps.storage)?.unwrap_or_default();
    let bounty = bounty_for(&cfg, total);
    SLASHED.save(deps.storage, &true)?;
    SLASH_INFO.save(deps.storage, &SlashInfo {
        fraud_btc_txid: spending_txid_hex.clone(),
        spending_block_height,
        submitter: info.sender.clone(),
        slashed_total: total,
        bounty_paid: bounty,
        slashed_at: env.block.time.seconds(),
    })?;

    let mut resp = Response::new()
        .add_attribute("action", "submit_fraud_proof")
        .add_attribute("result", "SLASHED")
        .add_attribute("fraud_btc_txid", spending_txid_hex)
        .add_attribute("submitter", info.sender.to_string())
        .add_attribute("slashed_total", total.to_string())
        .add_attribute("bounty", bounty.to_string());
    if !bounty.is_zero() {
        resp = resp.add_message(BankMsg::Send {
            to_address: info.sender.to_string(),
            amount: coins(bounty.u128(), &cfg.denom),
        });
    }
    Ok(resp)
}

/// Bounty = `bounty_bps` of the total bond, capped at `bounty_cap_sat` (in the
/// bond denom's base units) and never exceeding the bond itself. The remainder
/// of the slashed bond stays frozen as the victim-compensation pool.
fn bounty_for(cfg: &Config, total: Uint128) -> Uint128 {
    let raw = total.multiply_ratio(cfg.bounty_bps as u128, 10_000u128);
    raw.min(Uint128::from(cfg.bounty_cap_sat)).min(total)
}

/// SPV check via the light client: `tx_id_hex` must be included in a known
/// block AND that block must be ≥ `min_conf` deep. Errors otherwise.
#[allow(clippy::too_many_arguments)]
fn spv_verify(
    querier: QuerierWrapper,
    spv: &Addr,
    tx_id_hex: &str,
    merkle_proof: Vec<String>,
    position_bits: u32,
    block_height: u32,
    min_conf: u32,
    which: &str,
) -> Result<(), ContractError> {
    let resp: btc_spv_light_client::msg::VerifyTxInclusionResponse = querier.query_wasm_smart(
        spv.to_string(),
        &btc_spv_light_client::msg::QueryMsg::VerifyTxInclusion {
            tx_id_hex: tx_id_hex.to_string(),
            merkle_proof,
            position_bits,
            block_height,
        },
    )?;
    if !resp.valid {
        return Err(ContractError::SpvInvalid { which: which.into() });
    }
    let tip: btc_spv_light_client::msg::ChainTipResponse = querier
        .query_wasm_smart(spv.to_string(), &btc_spv_light_client::msg::QueryMsg::ChainTip {})?;
    let depth = tip.tip_height.saturating_sub(block_height).saturating_add(1);
    if depth < min_conf {
        return Err(ContractError::InsufficientConfirmations {
            which: which.into(), actual: depth, required: min_conf,
        });
    }
    Ok(())
}

fn exec_bond(deps: DepsMut, info: MessageInfo) -> Result<Response, ContractError> {
    not_slashed(&deps)?;
    let cfg = CONFIG.load(deps.storage)?;
    if !MEMBERS.has(deps.storage, &info.sender) {
        return Err(ContractError::NotMember {});
    }
    if info.funds.len() != 1 || info.funds[0].denom != cfg.denom || info.funds[0].amount.is_zero() {
        return Err(ContractError::InvalidBond {});
    }
    let amount = info.funds[0].amount;
    let bonded = BONDS.may_load(deps.storage, &info.sender)?.unwrap_or_default();
    BONDS.save(deps.storage, &info.sender, &(bonded + amount))?;
    TOTAL_BOND.update(deps.storage, |t| -> StdResult<_> { Ok(t + amount) })?;
    Ok(Response::new()
        .add_attribute("action", "bond")
        .add_attribute("member", info.sender.to_string())
        .add_attribute("amount", amount.to_string()))
}

fn exec_request_unbond(
    deps: DepsMut,
    env: Env,
    info: MessageInfo,
    amount: Uint128,
) -> Result<Response, ContractError> {
    not_slashed(&deps)?;
    let cfg = CONFIG.load(deps.storage)?;
    let bonded = BONDS.may_load(deps.storage, &info.sender)?.unwrap_or_default();
    if amount.is_zero() || amount > bonded {
        return Err(ContractError::InsufficientBond { have: bonded, requested: amount });
    }
    // Active bond drops immediately (stops counting toward the cap); the funds
    // stay locked + slashable until the unbond period elapses.
    BONDS.save(deps.storage, &info.sender, &(bonded - amount))?;
    TOTAL_BOND.update(deps.storage, |t| -> StdResult<_> { Ok(t - amount) })?;
    let release_at = env.block.time.seconds() + cfg.unbond_period_secs;
    let mut entries = UNBONDING.may_load(deps.storage, &info.sender)?.unwrap_or_default();
    entries.push(UnbondEntry { amount, release_at });
    UNBONDING.save(deps.storage, &info.sender, &entries)?;
    TOTAL_UNBONDING.update(deps.storage, |t| -> StdResult<_> { Ok(t + amount) })?;
    Ok(Response::new()
        .add_attribute("action", "request_unbond")
        .add_attribute("member", info.sender.to_string())
        .add_attribute("amount", amount.to_string())
        .add_attribute("release_at", release_at.to_string()))
}

fn exec_withdraw(deps: DepsMut, env: Env, info: MessageInfo) -> Result<Response, ContractError> {
    not_slashed(&deps)?;
    let cfg = CONFIG.load(deps.storage)?;
    let now = env.block.time.seconds();
    let entries = UNBONDING.may_load(deps.storage, &info.sender)?.unwrap_or_default();
    let mut matured = Uint128::zero();
    let mut remaining = Vec::new();
    for e in entries {
        if e.release_at <= now {
            matured += e.amount;
        } else {
            remaining.push(e);
        }
    }
    if matured.is_zero() {
        return Err(ContractError::NothingMatured {});
    }
    // Collateral leaves only while the bridge's exposure is still covered by the
    // cap the REMAINING active bond supports (audit F-eb87e3a4dd). Stale prices
    // give a 0 cap, so withdrawals hold until prices are fresh or exposure is 0.
    let status: WbtcStatusResponse = deps
        .querier
        .query_wasm_smart(cfg.wbtc_mint.to_string(), &WbtcMintQuery::Status {})?;
    let (cap_sat, _) = compute_cap_sat(
        &cfg, &PRICES.load(deps.storage)?, TOTAL_BOND.load(deps.storage)?, now,
    );
    if status.total_minted_sat > cap_sat {
        return Err(ContractError::ExposureExceedsCap {
            exposure_sat: status.total_minted_sat, cap_sat,
        });
    }
    UNBONDING.save(deps.storage, &info.sender, &remaining)?;
    TOTAL_UNBONDING.update(deps.storage, |t| -> StdResult<_> { Ok(t.checked_sub(matured)?) })?;
    Ok(Response::new()
        .add_message(BankMsg::Send {
            to_address: info.sender.to_string(),
            amount: coins(matured.u128(), &cfg.denom),
        })
        .add_attribute("action", "withdraw_bond")
        .add_attribute("member", info.sender.to_string())
        .add_attribute("amount", matured.to_string()))
}

fn exec_update_prices(
    deps: DepsMut,
    env: Env,
    info: MessageInfo,
    dgn_price_usd_e6: Uint128,
    btc_price_usd: Uint128,
) -> Result<Response, ContractError> {
    let cfg = CONFIG.load(deps.storage)?;
    if info.sender != cfg.admin {
        return Err(ContractError::Unauthorized {});
    }
    PRICES.save(deps.storage, &Prices {
        dgn_price_usd_e6,
        btc_price_usd,
        updated_at: env.block.time.seconds(),
    })?;
    Ok(Response::new().add_attribute("action", "update_prices"))
}

#[allow(clippy::too_many_arguments)]
fn exec_update_config(
    deps: DepsMut,
    info: MessageInfo,
    admin: Option<String>,
    cap_ratio_bps: Option<u16>,
    unbond_period_secs: Option<u64>,
    bounty_bps: Option<u16>,
    bounty_cap_sat: Option<u64>,
    price_staleness_secs: Option<u64>,
    add_members: Option<Vec<String>>,
    remove_members: Option<Vec<String>>,
) -> Result<Response, ContractError> {
    let mut cfg = CONFIG.load(deps.storage)?;
    if info.sender != cfg.admin {
        return Err(ContractError::Unauthorized {});
    }
    if let Some(a) = admin { cfg.admin = deps.api.addr_validate(&a)?; }
    if let Some(b) = cap_ratio_bps { if b > 10_000 { return Err(ContractError::InvalidBps {}); } cfg.cap_ratio_bps = b; }
    if let Some(u) = unbond_period_secs { cfg.unbond_period_secs = u; }
    if let Some(b) = bounty_bps { if b > 10_000 { return Err(ContractError::InvalidBps {}); } cfg.bounty_bps = b; }
    if let Some(c) = bounty_cap_sat { cfg.bounty_cap_sat = c; }
    if let Some(s) = price_staleness_secs { cfg.price_staleness_secs = s; }
    CONFIG.save(deps.storage, &cfg)?;
    if let Some(add) = add_members {
        for m in add { MEMBERS.save(deps.storage, &deps.api.addr_validate(&m)?, &())?; }
    }
    if let Some(rm) = remove_members {
        for m in rm { MEMBERS.remove(deps.storage, &deps.api.addr_validate(&m)?); }
    }
    Ok(Response::new().add_attribute("action", "update_config"))
}

/// Cap = total_bond(udgn) × dgn_usd_e6 × cap_ratio_bps × 1e8
///       / (1e12 × 10000 × btc_usd). Returns (sat, stale). 0 if stale/zero-price.
fn compute_cap_sat(cfg: &Config, prices: &Prices, total_bond: Uint128, now: u64) -> (u64, bool) {
    let stale = now.saturating_sub(prices.updated_at) > cfg.price_staleness_secs;
    if stale || prices.btc_price_usd.is_zero() || total_bond.is_zero() {
        return (0, stale);
    }
    let num = Uint256::from(total_bond)
        * Uint256::from(prices.dgn_price_usd_e6)
        * Uint256::from(cfg.cap_ratio_bps as u128)
        * Uint256::from(100_000_000u128); // sat per BTC
    let den = Uint256::from(1_000_000_000_000u128) // 1e6 (udgn→DGN) × 1e6 (usd_e6→usd)
        * Uint256::from(10_000u128)                 // bps
        * Uint256::from(prices.btc_price_usd);
    let cap: Uint256 = num / den;
    let cap_u128: u128 = Uint128::try_from(cap).map(|v| v.u128()).unwrap_or(u128::MAX);
    (cap_u128.min(u64::MAX as u128) as u64, false)
}

#[entry_point]
pub fn query(deps: Deps, env: Env, msg: QueryMsg) -> StdResult<Binary> {
    let cfg = CONFIG.load(deps.storage)?;
    let prices = PRICES.load(deps.storage)?;
    let total = TOTAL_BOND.load(deps.storage)?;
    let slashed = SLASHED.load(deps.storage)?;
    let now = env.block.time.seconds();
    match msg {
        QueryMsg::Config {} => to_json_binary(&ConfigResponse {
            admin: cfg.admin.to_string(),
            denom: cfg.denom.clone(),
            cap_ratio_bps: cfg.cap_ratio_bps,
            unbond_period_secs: cfg.unbond_period_secs,
            bounty_bps: cfg.bounty_bps,
            bounty_cap_sat: cfg.bounty_cap_sat,
            price_staleness_secs: cfg.price_staleness_secs,
            wbtc_mint: cfg.wbtc_mint.to_string(),
            spv_contract: cfg.spv_contract.to_string(),
            dgn_price_usd_e6: prices.dgn_price_usd_e6,
            btc_price_usd: prices.btc_price_usd,
            price_updated_at: prices.updated_at,
        }),
        QueryMsg::MemberBond { address } => {
            let addr = deps.api.addr_validate(&address)?;
            to_json_binary(&MemberBondResponse {
                bonded: BONDS.may_load(deps.storage, &addr)?.unwrap_or_default(),
                unbonding: UNBONDING.may_load(deps.storage, &addr)?.unwrap_or_default(),
            })
        }
        QueryMsg::Members {} => {
            let members: Vec<String> = MEMBERS
                .keys(deps.storage, None, None, Order::Ascending)
                .filter_map(|r| r.ok().map(|a| a.to_string()))
                .collect();
            to_json_binary(&MembersResponse { members })
        }
        QueryMsg::CapSat {} => {
            let (max_bridged_sat, stale) =
                if slashed { (0, false) } else { compute_cap_sat(&cfg, &prices, total, now) };
            to_json_binary(&CapResponse { max_bridged_sat, stale, slashed })
        }
        QueryMsg::Status {} => {
            let (max_bridged_sat, _) =
                if slashed { (0, false) } else { compute_cap_sat(&cfg, &prices, total, now) };
            to_json_binary(&StatusResponse { slashed, total_bond: total, max_bridged_sat })
        }
        QueryMsg::SlashInfo {} => to_json_binary(&SlashInfoResponse {
            slashed,
            info: if slashed { SLASH_INFO.may_load(deps.storage)? } else { None },
        }),
    }
}

#[entry_point]
pub fn migrate(deps: DepsMut, _env: Env, _msg: MigrateMsg) -> Result<Response, ContractError> {
    set_contract_version(deps.storage, CONTRACT_NAME, CONTRACT_VERSION)?;
    // Backfill TOTAL_UNBONDING from the per-member entries (idempotent).
    let mut total_unbonding = Uint128::zero();
    for r in UNBONDING.range(deps.storage, None, None, Order::Ascending) {
        for e in r?.1 {
            total_unbonding += e.amount;
        }
    }
    TOTAL_UNBONDING.save(deps.storage, &total_unbonding)?;
    Ok(Response::new().add_attribute("action", "migrate"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use cosmwasm_std::testing::{mock_dependencies, mock_env, mock_info};
    use cosmwasm_std::{coins, CosmosMsg};

    fn init(deps: DepsMut) {
        let msg = InstantiateMsg {
            admin: "admin".into(),
            denom: "udgn".into(),
            members: vec!["mem1".into(), "mem2".into()],
            cap_ratio_bps: 2500,
            unbond_period_secs: 1_728_000, // 20 days
            bounty_bps: 500,
            bounty_cap_sat: 100_000_000,
            price_staleness_secs: 3600,
            wbtc_mint: "wbtc".into(),
            spv_contract: "spv".into(),
            dgn_price_usd_e6: Uint128::new(50_000), // $0.05
            btc_price_usd: Uint128::new(90_000),
        };
        instantiate(deps, mock_env(), mock_info("admin", &[]), msg).unwrap();
    }

    #[test]
    fn bond_accrues_and_nonmember_rejected() {
        let mut deps = mock_dependencies();
        init(deps.as_mut());
        // member bonds
        let info = mock_info("mem1", &coins(1_000_000, "udgn"));
        exec_bond(deps.as_mut(), info).unwrap();
        assert_eq!(TOTAL_BOND.load(deps.as_ref().storage).unwrap(), Uint128::new(1_000_000));
        // non-member rejected
        let info = mock_info("rando", &coins(1, "udgn"));
        assert!(matches!(exec_bond(deps.as_mut(), info), Err(ContractError::NotMember {})));
        // wrong denom rejected
        let info = mock_info("mem1", &coins(1, "uatom"));
        assert!(matches!(exec_bond(deps.as_mut(), info), Err(ContractError::InvalidBond {})));
    }

    #[test]
    fn cap_formula_is_correct() {
        let mut deps = mock_dependencies();
        init(deps.as_mut());
        // bond 100M DGN = 1e14 udgn
        exec_bond(deps.as_mut(), mock_info("mem1", &coins(100_000_000_000_000u128, "udgn"))).unwrap();
        let cfg = CONFIG.load(deps.as_ref().storage).unwrap();
        let prices = PRICES.load(deps.as_ref().storage).unwrap();
        let total = TOTAL_BOND.load(deps.as_ref().storage).unwrap();
        let (cap, stale) = compute_cap_sat(&cfg, &prices, total, mock_env().block.time.seconds());
        assert!(!stale);
        // $5M bond × 25% = $1.25M / $90k ≈ 13.888 BTC ≈ 1_388_888_888 sat
        assert_eq!(cap, 1_388_888_888);
    }

    #[test]
    fn stale_price_zeros_the_cap() {
        let mut deps = mock_dependencies();
        init(deps.as_mut());
        exec_bond(deps.as_mut(), mock_info("mem1", &coins(100_000_000_000_000u128, "udgn"))).unwrap();
        let cfg = CONFIG.load(deps.as_ref().storage).unwrap();
        let prices = PRICES.load(deps.as_ref().storage).unwrap();
        let total = TOTAL_BOND.load(deps.as_ref().storage).unwrap();
        // far in the future → stale
        let future = mock_env().block.time.seconds() + 10_000;
        let (cap, stale) = compute_cap_sat(&cfg, &prices, total, future);
        assert!(stale);
        assert_eq!(cap, 0);
    }

    #[test]
    fn unbond_drops_cap_and_withdraw_respects_timer() {
        let mut deps = mk_deps(true, 200, false); // wbtc exposure 0
        init(deps.as_mut());
        exec_bond(deps.as_mut(), mock_info("mem1", &coins(1_000_000, "udgn"))).unwrap();
        // request unbond half
        exec_request_unbond(deps.as_mut(), mock_env(), mock_info("mem1", &[]), Uint128::new(400_000)).unwrap();
        assert_eq!(TOTAL_BOND.load(deps.as_ref().storage).unwrap(), Uint128::new(600_000));
        // withdraw before maturity → nothing matured
        assert!(matches!(
            exec_withdraw(deps.as_mut(), mock_env(), mock_info("mem1", &[])),
            Err(ContractError::NothingMatured {})
        ));
        // after the unbond period → returns the funds via BankMsg
        let mut env = mock_env();
        env.block.time = env.block.time.plus_seconds(1_728_001);
        let res = exec_withdraw(deps.as_mut(), env, mock_info("mem1", &[])).unwrap();
        match &res.messages[0].msg {
            CosmosMsg::Bank(BankMsg::Send { to_address, amount }) => {
                assert_eq!(to_address, "mem1");
                assert_eq!(amount, &coins(400_000, "udgn"));
            }
            other => panic!("expected bank send, got {:?}", other),
        }
    }

    #[test]
    fn cannot_unbond_more_than_bonded() {
        let mut deps = mock_dependencies();
        init(deps.as_mut());
        exec_bond(deps.as_mut(), mock_info("mem1", &coins(1_000, "udgn"))).unwrap();
        assert!(matches!(
            exec_request_unbond(deps.as_mut(), mock_env(), mock_info("mem1", &[]), Uint128::new(5_000)),
            Err(ContractError::InsufficientBond { .. })
        ));
    }

    // ── Fraud-proof (§5.2) tests ────────────────────────────────────────────
    use cosmwasm_std::{from_json, ContractResult, OwnedDeps, QuerierResult, SystemError, SystemResult, WasmQuery};
    use cosmwasm_std::testing::{MockApi, MockQuerier, MockStorage};

    const MIN_CONF: u32 = 6;
    // A P2TR-style custody scriptPubKey (OP_1 <32-byte x-only key>).
    fn custody_script() -> Vec<u8> {
        let mut s = vec![0x51, 0x20];
        s.extend_from_slice(&[0xABu8; 32]);
        s
    }
    fn non_custody_script() -> Vec<u8> {
        let mut s = vec![0x00, 0x14];
        s.extend_from_slice(&[0xCDu8; 20]);
        s
    }

    /// Build a minimal legacy (non-segwit) tx. All counts/script-lens < 253.
    fn build_tx(inputs: &[([u8; 32], u32)], outputs: &[(u64, Vec<u8>)]) -> Vec<u8> {
        let mut v = vec![];
        v.extend_from_slice(&1u32.to_le_bytes()); // version
        v.push(inputs.len() as u8);
        for (prev_txid, vout) in inputs {
            v.extend_from_slice(prev_txid);
            v.extend_from_slice(&vout.to_le_bytes());
            v.push(0); // empty scriptSig
            v.extend_from_slice(&0xffff_ffffu32.to_le_bytes()); // sequence
        }
        v.push(outputs.len() as u8);
        for (value, spk) in outputs {
            v.extend_from_slice(&value.to_le_bytes());
            v.push(spk.len() as u8);
            v.extend_from_slice(spk);
        }
        v.extend_from_slice(&0u32.to_le_bytes()); // locktime
        v
    }

    fn txid_of(raw: &[u8]) -> [u8; 32] {
        btc_tx::parse_tx(raw).unwrap().txid
    }

    /// Deps whose wasm querier mocks wbtc-mint (custody script + min_conf +
    /// fulfilled flag) and the SPV light client (validity + tip height).
    fn mk_deps(
        spv_valid: bool,
        tip_height: u32,
        is_fulfilled: bool,
    ) -> OwnedDeps<MockStorage, MockApi, MockQuerier> {
        mk_deps_full(spv_valid, tip_height, is_fulfilled, None, 0)
    }

    fn mk_deps_full(
        spv_valid: bool,
        tip_height: u32,
        is_fulfilled: bool,
        committed: Option<u64>,
        exposure_sat: u64,
    ) -> OwnedDeps<MockStorage, MockApi, MockQuerier> {
        let mut deps = mock_dependencies();
        let custody_hex = hex::encode(custody_script());
        deps.querier.update_wasm(move |q: &WasmQuery| -> QuerierResult {
            let (contract_addr, msg) = match q {
                WasmQuery::Smart { contract_addr, msg } => (contract_addr.clone(), msg.clone()),
                _ => return SystemResult::Err(SystemError::UnsupportedRequest { kind: "raw".into() }),
            };
            let bin = if contract_addr == "wbtc" {
                match from_json::<WbtcMintQuery>(&msg).unwrap() {
                    WbtcMintQuery::Config {} => to_json_binary(&WbtcMintConfigResponse {
                        deposit_script_hex: custody_hex.clone(),
                        min_confirmations: MIN_CONF,
                    }),
                    WbtcMintQuery::IsFulfilledTxid { .. } =>
                        to_json_binary(&WbtcIsFulfilledResponse {
                            fulfilled: is_fulfilled,
                            committed_withdrawal_id: committed,
                        }),
                    WbtcMintQuery::Status {} =>
                        to_json_binary(&WbtcStatusResponse { total_minted_sat: exposure_sat }),
                }
            } else if contract_addr == "spv" {
                match from_json::<btc_spv_light_client::msg::QueryMsg>(&msg).unwrap() {
                    btc_spv_light_client::msg::QueryMsg::VerifyTxInclusion { .. } =>
                        to_json_binary(&btc_spv_light_client::msg::VerifyTxInclusionResponse {
                            valid: spv_valid,
                            computed_merkle_root_hex: String::new(),
                            expected_merkle_root_hex: String::new(),
                        }),
                    btc_spv_light_client::msg::QueryMsg::ChainTip {} =>
                        to_json_binary(&btc_spv_light_client::msg::ChainTipResponse {
                            genesis_height: 0,
                            tip_height,
                            tip_hash_display: String::new(),
                            consensus_hardened: true,
                            current_bits: None,
                        }),
                    _ => panic!("unexpected spv query"),
                }
            } else {
                return SystemResult::Err(SystemError::NoSuchContract { addr: contract_addr });
            };
            SystemResult::Ok(ContractResult::Ok(bin.unwrap()))
        });
        deps
    }

    /// A custody-spend scenario: returns (spending_hex, prevout_hex, custody_vout).
    /// prevout has custody at vout 0, a non-custody output at vout 1.
    /// spending spends prevout's custody vout (0) and pays an attacker.
    fn fraud_fixture(custody_vout: u32) -> (String, String) {
        let prevout = build_tx(
            &[([0x11u8; 32], 0)],
            &[(100_000, custody_script()), (50_000, non_custody_script())],
        );
        let prev_txid = txid_of(&prevout);
        let spending = build_tx(
            &[(prev_txid, custody_vout)],
            &[(90_000, non_custody_script())],
        );
        (hex::encode(spending), hex::encode(prevout))
    }

    #[allow(clippy::too_many_arguments)]
    fn submit(
        deps: DepsMut, sender: &str, spending_hex: String, sp_block: u32,
        input_index: u32, prevout_hex: String, pv_block: u32,
    ) -> Result<Response, ContractError> {
        exec_submit_fraud_proof(
            deps, mock_env(), mock_info(sender, &[]),
            spending_hex, vec!["00".into()], 0, sp_block,
            input_index, prevout_hex, vec!["00".into()], 0, pv_block,
        )
    }

    #[test]
    fn fraud_proof_slashes_and_pays_bounty() {
        let mut deps = mk_deps(true, 200, /*is_fulfilled*/ false);
        init(deps.as_mut());
        exec_bond(deps.as_mut(), mock_info("mem1", &coins(1_000_000, "udgn"))).unwrap();
        let (spending, prevout) = fraud_fixture(0);
        let spending_txid_hex = hex::encode(txid_of(&hex::decode(&spending).unwrap()));

        let res = submit(deps.as_mut(), "watcher", spending, 100, 0, prevout, 50).unwrap();

        // slashed + frozen
        assert!(SLASHED.load(deps.as_ref().storage).unwrap());
        // bounty = 5% of 1_000_000 = 50_000 udgn → BankMsg to submitter
        match &res.messages[0].msg {
            CosmosMsg::Bank(BankMsg::Send { to_address, amount }) => {
                assert_eq!(to_address, "watcher");
                assert_eq!(amount, &coins(50_000, "udgn"));
            }
            other => panic!("expected bounty bank send, got {:?}", other),
        }
        // slash record
        let info = SLASH_INFO.load(deps.as_ref().storage).unwrap();
        assert_eq!(info.submitter, Addr::unchecked("watcher"));
        assert_eq!(info.fraud_btc_txid, spending_txid_hex);
        assert_eq!(info.slashed_total, Uint128::new(1_000_000));
        assert_eq!(info.bounty_paid, Uint128::new(50_000));
        // cap is now zero (bonds frozen) and bonding is blocked
        assert!(matches!(
            exec_bond(deps.as_mut(), mock_info("mem1", &coins(1, "udgn"))),
            Err(ContractError::Slashed {})
        ));
    }

    #[test]
    fn fulfilled_withdrawal_is_not_fraud() {
        let mut deps = mk_deps(true, 200, /*is_fulfilled*/ true);
        init(deps.as_mut());
        exec_bond(deps.as_mut(), mock_info("mem1", &coins(1_000_000, "udgn"))).unwrap();
        let (spending, prevout) = fraud_fixture(0);
        assert!(matches!(
            submit(deps.as_mut(), "watcher", spending, 100, 0, prevout, 50),
            Err(ContractError::NotFraud {})
        ));
        assert!(!SLASHED.load(deps.as_ref().storage).unwrap());
    }

    #[test]
    fn input_not_spending_custody_is_rejected() {
        let mut deps = mk_deps(true, 200, false);
        init(deps.as_mut());
        // point the spend at prevout vout 1 (the NON-custody output)
        let (spending, prevout) = fraud_fixture(1);
        assert!(matches!(
            submit(deps.as_mut(), "watcher", spending, 100, 0, prevout, 50),
            Err(ContractError::NotCustodyInput {})
        ));
        assert!(!SLASHED.load(deps.as_ref().storage).unwrap());
    }

    #[test]
    fn wrong_prevout_tx_is_rejected() {
        let mut deps = mk_deps(true, 200, false);
        init(deps.as_mut());
        let (spending, _prevout) = fraud_fixture(0);
        // submit an unrelated prevout tx whose txid won't match the input
        let bogus = hex::encode(build_tx(&[([0x99u8; 32], 0)], &[(1, custody_script())]));
        assert!(matches!(
            submit(deps.as_mut(), "watcher", spending, 100, 0, bogus, 50),
            Err(ContractError::PrevoutMismatch {})
        ));
    }

    #[test]
    fn spv_invalid_is_rejected() {
        let mut deps = mk_deps(/*spv_valid*/ false, 200, false);
        init(deps.as_mut());
        let (spending, prevout) = fraud_fixture(0);
        assert!(matches!(
            submit(deps.as_mut(), "watcher", spending, 100, 0, prevout, 50),
            Err(ContractError::SpvInvalid { .. })
        ));
    }

    #[test]
    fn shallow_confirmations_rejected() {
        // tip only 2 above the spending block → depth 3 < MIN_CONF (6)
        let mut deps = mk_deps(true, /*tip*/ 102, false);
        init(deps.as_mut());
        let (spending, prevout) = fraud_fixture(0);
        assert!(matches!(
            submit(deps.as_mut(), "watcher", spending, 100, 0, prevout, 50),
            Err(ContractError::InsufficientConfirmations { .. })
        ));
    }

    #[test]
    fn input_index_out_of_bounds_rejected() {
        let mut deps = mk_deps(true, 200, false);
        init(deps.as_mut());
        let (spending, prevout) = fraud_fixture(0);
        assert!(matches!(
            submit(deps.as_mut(), "watcher", spending, 100, /*input_index*/ 9, prevout, 50),
            Err(ContractError::InputIndexOutOfBounds { .. })
        ));
    }

    #[test]
    fn second_proof_after_slash_is_rejected() {
        let mut deps = mk_deps(true, 200, false);
        init(deps.as_mut());
        exec_bond(deps.as_mut(), mock_info("mem1", &coins(1_000_000, "udgn"))).unwrap();
        let (spending, prevout) = fraud_fixture(0);
        submit(deps.as_mut(), "watcher", spending.clone(), 100, 0, prevout.clone(), 50).unwrap();
        // a second submission is a no-op error (already frozen)
        assert!(matches!(
            submit(deps.as_mut(), "watcher2", spending, 100, 0, prevout, 50),
            Err(ContractError::AlreadySlashed {})
        ));
    }

    #[test]
    fn bounty_is_capped() {
        let mut deps = mk_deps(true, 200, false);
        init(deps.as_mut());
        // bond 1e14 udgn → 5% = 5e12, but cap is 1e8 → bounty = 1e8
        exec_bond(deps.as_mut(), mock_info("mem1", &coins(100_000_000_000_000u128, "udgn"))).unwrap();
        let (spending, prevout) = fraud_fixture(0);
        let res = submit(deps.as_mut(), "watcher", spending, 100, 0, prevout, 50).unwrap();
        match &res.messages[0].msg {
            CosmosMsg::Bank(BankMsg::Send { amount, .. }) =>
                assert_eq!(amount, &coins(100_000_000, "udgn")),
            other => panic!("expected capped bounty, got {:?}", other),
        }
    }

    #[test]
    fn committed_payout_is_not_fraud_before_fulfillment() {
        // Legit payout confirmed, MarkWithdrawalFulfilled not yet landed, but
        // the signer committed the txid pre-broadcast → no slash.
        let mut deps = mk_deps_full(true, 200, false, Some(3), 0);
        init(deps.as_mut());
        exec_bond(deps.as_mut(), mock_info("mem1", &coins(1_000_000, "udgn"))).unwrap();
        let (spending, prevout) = fraud_fixture(0);
        assert!(matches!(
            submit(deps.as_mut(), "frontrunner", spending, 100, 0, prevout, 50),
            Err(ContractError::NotFraud {})
        ));
        assert!(!SLASHED.load(deps.as_ref().storage).unwrap());
    }

    #[test]
    fn matured_bond_held_while_exposure_exceeds_remaining_cap() {
        // 1e14 udgn bonded → cap 1_388_888_888 sat. Unbond half → remaining
        // cap ~694M sat. Exposure 1B sat > remaining cap → withdraw refused.
        let mut deps = mk_deps_full(true, 200, false, None, 1_000_000_000);
        init(deps.as_mut());
        exec_bond(deps.as_mut(), mock_info("mem1", &coins(100_000_000_000_000u128, "udgn"))).unwrap();
        exec_request_unbond(deps.as_mut(), mock_env(), mock_info("mem1", &[]),
            Uint128::new(50_000_000_000_000)).unwrap();
        let mut env = mock_env();
        env.block.time = env.block.time.plus_seconds(1_728_001);
        // keep prices fresh at withdraw time
        exec_update_prices(deps.as_mut(), env.clone(), mock_info("admin", &[]),
            Uint128::new(50_000), Uint128::new(90_000)).unwrap();
        assert!(matches!(
            exec_withdraw(deps.as_mut(), env, mock_info("mem1", &[])),
            Err(ContractError::ExposureExceedsCap { .. })
        ));
    }

    #[test]
    fn bounty_counts_unbonding_funds() {
        let mut deps = mk_deps(true, 200, false);
        init(deps.as_mut());
        exec_bond(deps.as_mut(), mock_info("mem1", &coins(1_000_000, "udgn"))).unwrap();
        // Member moves everything to unbonding right before the theft.
        exec_request_unbond(deps.as_mut(), mock_env(), mock_info("mem1", &[]),
            Uint128::new(1_000_000)).unwrap();
        let (spending, prevout) = fraud_fixture(0);
        submit(deps.as_mut(), "watcher", spending, 100, 0, prevout, 50).unwrap();
        let info = SLASH_INFO.load(deps.as_ref().storage).unwrap();
        assert_eq!(info.slashed_total, Uint128::new(1_000_000));
        assert_eq!(info.bounty_paid, Uint128::new(50_000));
    }

    #[test]
    fn migrate_backfills_total_unbonding() {
        let mut deps = mk_deps(true, 200, false);
        init(deps.as_mut());
        UNBONDING.save(deps.as_mut().storage, &Addr::unchecked("mem1"),
            &vec![UnbondEntry { amount: Uint128::new(7), release_at: 1 },
                  UnbondEntry { amount: Uint128::new(5), release_at: 2 }]).unwrap();
        TOTAL_UNBONDING.remove(deps.as_mut().storage);
        migrate(deps.as_mut(), mock_env(), MigrateMsg {}).unwrap();
        assert_eq!(TOTAL_UNBONDING.load(deps.as_ref().storage).unwrap(), Uint128::new(12));
    }

    #[test]
    fn rejects_64_byte_legacy_body_even_with_witness() {
        // 64-byte legacy body (4-byte output script) wrapped in segwit.
        let legacy = build_tx(&[([0x22u8; 32], 0)], &[(1000, vec![0x51, 0x52, 0x53, 0x54])]);
        assert_eq!(legacy.len(), 64);
        let mut segwit = legacy[..4].to_vec();
        segwit.extend_from_slice(&[0x00, 0x01]);
        segwit.extend_from_slice(&legacy[4..60]);
        segwit.extend_from_slice(&[0x01, 0x01, 0xAA]);
        segwit.extend_from_slice(&legacy[60..]);
        assert!(btc_tx::parse_tx(&legacy).is_err());
        assert!(btc_tx::parse_tx(&segwit).is_err());
    }

    #[test]
    fn slash_with_no_bond_emits_no_bounty() {
        let mut deps = mk_deps(true, 200, false);
        init(deps.as_mut());
        // no bond at all → still slashes, but no bounty message
        let (spending, prevout) = fraud_fixture(0);
        let res = submit(deps.as_mut(), "watcher", spending, 100, 0, prevout, 50).unwrap();
        assert!(SLASHED.load(deps.as_ref().storage).unwrap());
        assert!(res.messages.is_empty());
    }
}
