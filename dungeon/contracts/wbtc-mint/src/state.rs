use cosmwasm_schema::cw_serde;
use cosmwasm_std::{Addr, Timestamp};
use cw_storage_plus::{Item, Map};

#[cw_serde]
pub struct Config {
    /// Admin who can pause, unpause, update cap params, rotate spv addr.
    /// A later version should hand this off to dungeon-1 governance.
    pub admin: Addr,
    /// Address allowed to mark withdrawals fulfilled (the FROST coordinator /
    /// relayer wallet that broadcasts the BTC withdrawal tx). Separate from
    /// `admin` so the broadcasting wallet never needs pause/config rights.
    /// `admin` can ALSO mark fulfilled (escape hatch). Defaults to admin at
    /// instantiate; rotate via UpdateConfig.
    pub fulfiller: Addr,
    /// Address of the deployed btc-spv-light-client contract. We query it
    /// via WasmQuery::Smart for VerifyTxInclusion.
    pub spv_contract: Addr,
    /// Bitcoin script_pubkey (hex) of the federation deposit address. Mints
    /// only credit outputs paying THIS exact script. Rotating the address
    /// means deploying a new federation key + updating this field via admin.
    pub deposit_script_hex: String,
    /// Required confirmations on Bitcoin before a deposit can be minted.
    /// Standard is 6 (≈1 hour). Lower = faster UX but vulnerable to reorgs.
    pub min_confirmations: u32,
    /// Immutable escape hatch for regtest/testnet integration deployments.
    /// Legacy/live mainnet configs deserialize to false.
    #[serde(default)]
    pub testnet_mode: bool,
    /// Hard cap on total bridged BTC (in sat) until DGN-collateral oracle
    /// is wired. v1 ships with a fixed cap; v2 replaces this with a
    /// computed `slashable_dgn_usd × cap_ratio_bps / btc_price_usd`.
    pub max_bridged_sat: u64,
    /// Maximum value credited from one exact Bitcoin output.
    #[serde(default)]
    pub max_deposit_sat: u64,
    /// Maximum aggregate mint amount per UTC day.
    #[serde(default)]
    pub max_mint_per_day_sat: u64,
    /// Max BTC network fee (sat) a withdrawal tx may deduct from the recipient
    /// amount. Bounds how much a fulfillment can "skim" as fee — the recipient
    /// output must be in `[amount_sat - max_withdrawal_fee_sat, amount_sat]`.
    /// `#[serde(default)]` so configs persisted before this field existed still
    /// deserialize (as 0); `migrate()` backfills a sane value.
    #[serde(default)]
    pub max_withdrawal_fee_sat: u64,
    /// tokenfactory subdenom for wBTC, e.g. "wbtc". Full denom is
    /// `factory/<this contract>/<subdenom>`. Set at instantiate; immutable.
    pub wbtc_subdenom: String,
    /// Mandatory challenge window (seconds) a withdrawal must sit in `Pending`
    /// before it can be `MarkWithdrawalFulfilled`. During the window the
    /// guardian/admin (later DGN governance) can `FreezeWithdrawal` a
    /// fraudulent/erroneous request before any BTC leaves custody. `0` = no
    /// window (legacy behaviour). `#[serde(default)]` so pre-window stored
    /// Config loads (as 0); `migrate()` backfills.
    #[serde(default)]
    pub withdrawal_window_secs: u64,
    /// Optional freeze authority for the challenge window, separate from
    /// `admin` (so a watcher key can freeze without holding admin rights).
    /// `admin` can ALWAYS freeze too. `None` = only `admin` may freeze.
    /// `#[serde(default)]` so pre-window stored Config loads (as None);
    /// `migrate()` backfills.
    #[serde(default)]
    pub guardian: Option<Addr>,
}

pub const CONFIG: Item<Config> = Item::new("config");

/// Per-address redemption entitlement, in sat. Set from the reconciled deposit
/// ledger (the 2026-07-25 audit reconciled every vault UTXO against every mint
/// by txid, so we know exactly who deposited what).
///
/// Why this exists: the 2026-08-01 forgery left ~17.6M sat of counterfeit claims
/// in circulation against a 19.5M sat vault. Un-gated, `BurnForWithdrawal` is a
/// race — whoever redeems first drains real BTC, and genuine depositors arrive
/// to an empty vault. Gating burns to documented deposits lets the bridge reopen
/// without the forged supply being able to touch the reserve.
///
/// Per-address burn entitlement in sat. Does NOT enable the gate by itself —
/// `REDEEM_GATED` must be set true via `ExecuteMsg::SetRedeemGate`. An empty
/// map with the gate on means nobody can redeem (fail-closed).
///
/// KNOWN LIMIT (audit F-fba08bfd68): the entitlement is bound to an ADDRESS,
/// not to token units. wBTC is a plain bank/tokenfactory denom with no transfer
/// hook, so an allowance cannot follow a transfer: a depositor who sells their
/// backed wBTC keeps the allowance and could redeem counterfeit units with it.
/// This cannot be fixed inside this contract without a token redesign; the
/// sound remedies are (1) retiring the counterfeit supply (`RetireUnbacked`)
/// before relying on the gate, or (2) reissuing a fresh denom. Until then the
/// gate only limits WHO may redeem, not WHICH units are backed.
pub const REDEEM_ALLOWANCE: Map<&Addr, u64> = Map::new("redeem_allowance");

/// Master switch for the allowlist. False = anyone may burn (legacy). True =
/// only addresses with remaining `REDEEM_ALLOWANCE` may burn, up to that amount.
/// Default / missing = false. Set only through `SetRedeemGate`.
pub const REDEEM_GATED: Item<bool> = Item::new("redeem_gated");

/// Emergency halt. When true, all mint + burn paths reject. Pause is
/// reversible (admin can unpause). NOT a kill-switch — funds aren't lost,
/// just frozen.
pub const PAUSED: Item<bool> = Item::new("paused");

/// Total wBTC ever minted (in sat), minus burns. Tracks bridge utilization
/// for the cap check. NOT a token-supply mirror — we use this as the cap
/// counter; tokenfactory has its own internal supply.
pub const TOTAL_MINTED_SAT: Item<u64> = Item::new("total_minted_sat");

/// One-shot Option A surplus recovery (2026-07-25): migrate minted the vault
/// surplus headroom (57,247 sat) to close the under-credit without
/// under-collateralizing. Once `true`, re-migrate is a no-op for this path.
/// This is NOT a general AdminRecoveryMint backdoor.
pub const ONE_SHOT_SURPLUS_RECOVERY_20260725: Item<bool> =
    Item::new("one_shot_surplus_recovery_20260725");

/// One-shot latch for the 2026-08-02 exploit-withdrawal cleanup. The migration
/// records the already-paid 5,000-sat request and permanently voids the unpaid
/// 19,537,171-sat counterfeit claim without refunding or reminting wBTC.
pub const INCIDENT_WITHDRAWAL_CLEANUP_20260802: Item<bool> =
    Item::new("incident_withdrawal_cleanup_20260802");

/// One-shot latch for the 2026-08-04 vault-change remint denylist. Seeds
/// PROCESSED_TXS (+ change outpoints) for withdrawal-payout txs whose vault
/// change was still mintable, and corrects the corrupted incident paid txid.
pub const VAULT_CHANGE_DENYLIST_20260804: Item<bool> =
    Item::new("vault_change_denylist_20260804");

/// One-shot canonicalization of withdrawal 1, the only live queue record from
/// before destination-script binding was added. It is already Cancelled and
/// this repair changes no supply, status, allowance, or payout entitlement.
pub const LEGACY_WITHDRAWAL_REPAIR_20260809: Item<bool> =
    Item::new("legacy_withdrawal_repair_20260809");

/// Idempotency: every BTC tx_id we've ever minted from. Map<tx_id_hex, ()>.
/// A second mint attempt with the same tx_id is rejected. Empty value (())
/// keeps storage minimal — only the key matters.
pub const PROCESSED_TXS: Map<String, ()> = Map::new("processed_txs");

/// New idempotency key: one Bitcoin outpoint may be credited exactly once.
/// `PROCESSED_TXS` remains as a legacy replay deny-list for pre-upgrade mints.
pub const PROCESSED_OUTPOINTS: Map<(String, u32), ()> = Map::new("processed_outpoints");

/// UTC-day rate-limit bucket for new deposits.
pub const MINT_DAY_UTC: Item<u64> = Item::new("mint_day_utc");
pub const MINTED_TODAY_SAT: Item<u64> = Item::new("minted_today_sat");

/// Independent outbound rate-limit bucket. Unlike `TOTAL_MINTED_SAT`, this is
/// deliberately not restored by cancellation: repeatedly burning/cancelling
/// cannot reset the emergency daily payout ceiling.
pub const WITHDRAW_DAY_UTC: Item<u64> = Item::new("withdraw_day_utc");
pub const WITHDRAWN_TODAY_SAT: Item<u64> = Item::new("withdrawn_today_sat");

/// Unpause is forbidden until the post-incident security migration initializes
/// exact-outpoint minting and rate limits. Mainnet Unpause additionally requires
/// `REDEEM_GATED == true` (soft-open) so forged supply cannot race the vault.
pub const SECURITY_MIGRATION_COMPLETE: Item<bool> = Item::new("security_migration_complete");

// ── Withdrawal queue (outbound / FROST side) ─────────────────────────────
//
// Without on-chain withdrawal records the FROST coordinator can only watch
// burn EVENTS, with no shared idempotency — a coordinator that broadcasts a
// BTC tx then crashes before recording would re-process the same burn and
// DOUBLE-PAY. This queue is the durable, queryable source of truth: signers
// poll `Pending`, broadcast once, then `MarkWithdrawalFulfilled` flips the
// status so no peer re-pays. (The coordinator must still write-ahead its own
// broadcast log + use deterministic tx construction to fully close the
// crash-between-broadcast-and-mark window — see signer hardening.)

#[cw_serde]
pub enum WithdrawalStatus {
    /// Burned, waiting for the FROST federation to send BTC.
    Pending,
    /// BTC sent + recorded with its txid. Terminal.
    Fulfilled,
    /// Admin abandoned it (e.g. unpayable address). Cap headroom restored,
    /// `amount_sat` re-minted to `burner` in the same tx, and (when
    /// REDEEM_GATED) the burner's REDEEM_ALLOWANCE credited back — fully made
    /// whole in both tokens and entitlement.
    Cancelled,
    /// Challenged during the catch-window: a guardian/admin flagged it as
    /// fraudulent/erroneous. Cannot be fulfilled. Resolved by `CancelWithdrawal`
    /// (refund + restore cap) or `UnfreezeWithdrawal` (back to Pending).
    Frozen,
    /// Proven counterfeit withdrawal claim. Terminal: no BTC payout, refund,
    /// remint, or accounting restoration is owed. The wBTC was already burned
    /// when the request was created, so voiding only removes the payout claim.
    Voided,
}

#[cw_serde]
pub struct Withdrawal {
    pub id: u64,
    /// dungeon-1 address that burned the wBTC.
    pub burner: Addr,
    pub amount_sat: u64,
    /// Destination BTC address, human-readable — for display/audit only.
    pub btc_destination_address: String,
    /// Destination scriptPubKey (hex) — the ENFORCED payment target. A
    /// fulfillment's recipient output must pay exactly this script. The frontend
    /// The contract derives this from the user's address and rejects any
    /// caller-supplied script that is not an exact match.
    pub btc_destination_script: String,
    pub requested_at_height: u64,
    pub status: WithdrawalStatus,
    /// Bitcoin txid (64-hex) of the fulfilling withdrawal tx. Set on Fulfilled.
    pub btc_txid: Option<String>,
    /// Earliest time this withdrawal may be fulfilled — `requested_at +
    /// config.withdrawal_window_secs`. `MarkWithdrawalFulfilled` rejects until
    /// `block.time >= unlock_at`. `None` = legacy record predating the window
    /// (or window was 0), fulfillable immediately. `#[serde(default)]` so
    /// pre-window stored withdrawals deserialize.
    #[serde(default)]
    pub unlock_at: Option<Timestamp>,
    /// Bitcoin txid the fulfiller committed to (via `CommitWithdrawalPayout`)
    /// BEFORE broadcasting. Fulfillment must prove exactly this tx, so a
    /// historical payment to the same address/amount cannot settle the request.
    /// `None` on legacy records (they must be committed before fulfillment).
    #[serde(default)]
    pub payout_txid: Option<String>,
    /// Redemption allowance this request consumed at burn time. Cancellation
    /// restores exactly this, independent of the gate's current state. Legacy
    /// records default to 0 (admin re-seeds via SetRedeemGate if needed).
    #[serde(default)]
    pub allowance_consumed_sat: u64,
}

/// Monotonic withdrawal id counter. Next id = current value (then incremented).
pub const WITHDRAWAL_SEQ: Item<u64> = Item::new("withdrawal_seq");

/// All withdrawals, keyed by id. Status field tracks lifecycle.
pub const WITHDRAWALS: Map<u64, Withdrawal> = Map::new("withdrawals");

/// Guard: a Bitcoin txid may fulfill at most one withdrawal. Prevents a buggy
/// coordinator from pointing two withdrawals at the same on-chain BTC payment.
pub const FULFILLED_BTC_TXIDS: Map<String, u64> = Map::new("fulfilled_btc_txids");

/// Pre-broadcast payout commitments: btc_txid -> withdrawal id. Written by the
/// authorized signing workflow before the tx is broadcast, so (a) its custody
/// change can never be minted as a deposit and (b) bridge-bond never treats an
/// authorized payout as fraud, regardless of transaction ordering.
pub const PAYOUT_COMMITMENTS: Map<String, u64> = Map::new("payout_commitments");
