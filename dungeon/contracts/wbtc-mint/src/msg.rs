use cosmwasm_schema::{cw_serde, QueryResponses};

use crate::state::Withdrawal;

#[cw_serde]
pub struct InstantiateMsg {
    pub admin: String,
    /// Optional: address allowed to mark withdrawals fulfilled (FROST
    /// coordinator / relayer wallet). Defaults to `admin` if omitted.
    pub fulfiller: Option<String>,
    pub spv_contract: String,
    /// Hex-encoded Bitcoin script_pubkey of the federation deposit address.
    /// e.g. for a P2WSH multisig address, this is the 34-byte witness script.
    pub deposit_script_hex: String,
    /// Confirmations required before a deposit can be minted (default 6).
    pub min_confirmations: u32,
    /// Explicit non-mainnet mode allowing fewer than six confirmations.
    /// Immutable and false by default.
    #[serde(default)]
    pub testnet_mode: bool,
    /// Initial hardcoded bridge cap, in sat. Will be replaced by oracle-fed
    /// cap in v2 once the signer-registry + DGN/USD oracle are live.
    pub max_bridged_sat: u64,
    /// Per-outpoint mint cap (default 5,000,000 sat).
    #[serde(default)]
    pub max_deposit_sat: Option<u64>,
    /// UTC-day aggregate mint cap (default 10,000,000 sat).
    #[serde(default)]
    pub max_mint_per_day_sat: Option<u64>,
    /// Max BTC fee (sat) a withdrawal may deduct from the recipient amount.
    pub max_withdrawal_fee_sat: u64,
    /// tokenfactory subdenom for wBTC (e.g. "wbtc"). Full denom is
    /// `factory/<this contract addr>/<subdenom>`. Cannot be changed later.
    pub wbtc_subdenom: String,
    /// Mandatory withdrawal challenge window in seconds (catch-window). A
    /// withdrawal cannot be fulfilled until this long after it was requested;
    /// during it the guardian/admin can freeze a fraudulent request before any
    /// BTC moves. `0` (default) = no window. Recommended launch: 86400 (24h).
    #[serde(default)]
    pub withdrawal_window_secs: u64,
    /// Optional freeze authority for the catch-window (a watcher key).
    /// Defaults to None (admin-only freeze).
    #[serde(default)]
    pub guardian: Option<String>,
}

#[cw_serde]
pub enum ExecuteMsg {
    /// Prove a BTC deposit + mint wBTC.
    /// `raw_tx_hex` is the SERIALIZED Bitcoin tx (witness data optional, will
    /// be stripped during txid computation). We hash it and verify against
    /// the SPV-stored merkle proof — the caller cannot lie about tx contents.
    MintFromDeposit {
        /// Durable backend ticket identifier included in the audit event.
        ticket_id: String,
        raw_tx_hex: String,
        merkle_proof: Vec<String>,
        position_bits: u32,
        block_height: u32,
        /// Exact Bitcoin output being credited. The contract verifies both the
        /// script and value at this index; it never sums other vault outputs.
        vout: u32,
        amount_sat: u64,
        recipient: String,
    },

    /// Burn wBTC and queue a BTC withdrawal. Caller must attach exactly
    /// the wBTC amount they want burned in `info.funds`. Off-chain FROST
    /// signers fulfill the BTC send.
    ///
    /// `btc_destination_script_hex` is the scriptPubKey the federation must pay.
    /// The contract independently derives it from the address and requires an
    /// exact match before accepting the burn.
    /// `btc_destination_address` is a human-readable label for display/audit.
    BurnForWithdrawal {
        btc_destination_address: String,
        btc_destination_script_hex: String,
    },

    /// PERMISSIONLESS + SPV-self-verifying: prove that withdrawal `id` was paid
    /// on Bitcoin by submitting the actual withdrawal tx + its SPV inclusion
    /// proof. The contract derives the txid, verifies inclusion + depth, and
    /// validates the outputs (recipient gets the recorded amount minus ≤ the
    /// fee bound; every other output pays the custody/change script — NO third
    /// party). Only then flips Pending → Fulfilled. The submitter cannot lie:
    /// a fulfillment provably matches Bitcoin.
    MarkWithdrawalFulfilled {
        id: u64,
        raw_tx_hex: String,
        merkle_proof: Vec<String>,
        position_bits: u32,
        block_height: u32,
    },

    /// Admin: abandon a stuck/unpayable withdrawal. Restores cap headroom and
    /// records `refund_sat` owed back to the burner (re-mint wired with
    /// tokenfactory). Valid on a Pending OR Frozen withdrawal.
    CancelWithdrawal {
        id: u64,
    },

    /// Fulfiller/admin: commit the exact Bitcoin payout for withdrawal `id`
    /// BEFORE broadcasting it. The contract parses `raw_tx_hex` (witness
    /// optional), validates its outputs against the withdrawal, and records
    /// the txid. Only a Pending withdrawal past its challenge window can be
    /// committed, once. `MarkWithdrawalFulfilled` then accepts only this txid,
    /// `MintFromDeposit` refuses it, and bridge-bond does not treat it as fraud.
    CommitWithdrawalPayout {
        id: u64,
        raw_tx_hex: String,
    },

    // ── Catch-window: challenge / freeze a withdrawal ──
    /// Guardian/admin: freeze a Pending withdrawal during its challenge window
    /// because it looks fraudulent/erroneous. A Frozen withdrawal can't be
    /// fulfilled. Resolve via `UnfreezeWithdrawal` (false alarm) or
    /// `CancelWithdrawal` (refund + restore cap). The genuine "$DGN secures the
    /// bridge" lever: a freeze blocks theft BEFORE any BTC leaves custody, and
    /// works regardless of $DGN market value (later: DGN-governance-gated).
    FreezeWithdrawal {
        id: u64,
    },
    /// Guardian/admin: lift a freeze (the challenge was a false alarm), back to
    /// Pending. Its original `unlock_at` is preserved.
    UnfreezeWithdrawal {
        id: u64,
    },

    /// Destroy wBTC WITHOUT creating a withdrawal claim on the BTC vault.
    ///
    /// Exists because of the 2026-08-01 SPV forgery: ~80,408,500 sat of wBTC
    /// was minted against forged Bitcoin headers and is backed by nothing.
    /// `BurnForWithdrawal` cannot be used to clean it up — that path creates a
    /// claim on real vault BTC, which would convert counterfeit tokens into a
    /// drain on honest depositors' Bitcoin. This burns and decrements
    /// `total_minted_sat` with NO payout leg.
    ///
    /// Admin-only, and deliberately requires the caller to actually HOLD the
    /// tokens (sent in `funds`) — it cannot seize wBTC from anyone else's
    /// wallet or from a liquidity pool. To retire pool-held counterfeit, the
    /// admin withdraws their own LP first, then sends the wBTC here.
    ///
    /// Works while paused: retiring unbacked supply is exactly what should be
    /// possible during a halt.
    RetireUnbacked {},

    /// Admin: enable/disable the redemption allowlist and optionally seed/update
    /// per-address allowances. Required before any safe unpause after the
    /// 2026-08-01 forgery — without this message the REDEEM_GATED storage item
    /// was dead code (audit 2026-08-04).
    ///
    /// `enabled: false` requires the contract to already be paused. Mainnet
    /// Unpause also requires `redeem_gated == true`, so soft-open cannot be
    /// silently exited by flipping the gate while live.
    SetRedeemGate {
        enabled: bool,
        /// Absolute allowance values (sat). Omitted addresses are left alone;
        /// pass 0 to clear an address. Enabling with an empty map and no
        /// allowances locks every burn until seeded — that is intentional.
        #[serde(default)]
        allowances: Vec<RedeemAllowanceEntry>,
    },

    // ── Admin-only safety controls ──
    Pause {},
    Unpause {},
    // NOTE: `AdminRecoveryMint` was REMOVED 2026-06-26. It let the admin mint
    // wBTC with no BTC deposit + no `total_minted` change — an unbacked-supply
    // backdoor (admin could print wBTC and dump it). The only legitimate mint
    // path is now `MintFromDeposit`, which requires an SPV-verified BTC deposit.
    // If a genuine recovery path is ever needed, re-add it gated behind
    // governance/timelock, never a single admin key.
    UpdateConfig {
        spv_contract: Option<String>,
        deposit_script_hex: Option<String>,
        min_confirmations: Option<u32>,
        max_bridged_sat: Option<u64>,
        max_deposit_sat: Option<u64>,
        max_mint_per_day_sat: Option<u64>,
        max_withdrawal_fee_sat: Option<u64>,
        admin: Option<String>,
        fulfiller: Option<String>,
        /// Tune the catch-window length (seconds). Applies to withdrawals
        /// requested AFTER this update; in-flight ones keep their `unlock_at`.
        withdrawal_window_secs: Option<u64>,
        /// Set/rotate the freeze authority. Pass an empty string to clear it
        /// back to admin-only.
        guardian: Option<String>,
    },
}

#[cw_serde]
pub struct MigrateMsg {
    /// Catch-window length to set on migrate (seconds). `None` leaves the
    /// migrate to backfill a safe default (24h) if unset on the stored Config.
    #[serde(default)]
    pub withdrawal_window_secs: Option<u64>,
    /// Freeze authority to set on migrate. `None` leaves the stored value
    /// (admin-only freeze if it was never set).
    #[serde(default)]
    pub guardian: Option<String>,
    /// One-shot Option A surplus recovery (2026-07-25). Both fields must be
    /// set together; amount is HARD-CAPPED at 57_247 sat in the migrate
    /// handler. Latched in storage — a second migrate with these fields is a
    /// no-op. This is NOT a general AdminRecoveryMint backdoor.
    #[serde(default)]
    pub recovery_mint_amount_sat: Option<u64>,
    #[serde(default)]
    pub recovery_mint_recipient: Option<String>,
    /// One-shot incident settlement for attacker withdrawals 7 and 8. Requires
    /// both records to match the hard-coded attacker, amounts, destination, and
    /// Frozen status. ID 7 is recorded as already paid; ID 8 is permanently
    /// voided with no refund/remint and no total-minted change.
    #[serde(default)]
    pub resolve_exploit_withdrawals_20260802: bool,
    /// One-shot: mark withdrawal-payout vault-change txs as already processed
    /// (closes free remint of change UTXOs) and correct the corrupted incident
    /// paid-txid in FULFILLED_BTC_TXIDS / withdrawal 7. Latched — re-run is a
    /// no-op. Does not change total_minted or pause state beyond the usual
    /// migrate-always-pauses behavior.
    #[serde(default)]
    pub seed_vault_change_denylist_20260804: bool,
    /// Per-outpoint mint ceiling. Defaults to 5,000,000 sat on migration.
    #[serde(default)]
    pub max_deposit_sat: Option<u64>,
    /// UTC-day aggregate mint ceiling. Defaults to 10,000,000 sat.
    #[serde(default)]
    pub max_mint_per_day_sat: Option<u64>,
}

#[cw_serde]
#[derive(QueryResponses)]
pub enum QueryMsg {
    #[returns(ConfigResponse)]
    Config {},

    #[returns(StatusResponse)]
    Status {},

    /// Per-address redemption entitlement. FROST / ops must query this when
    /// `redeem_gated` is true before honouring a withdrawal.
    #[returns(RedeemAllowanceResponse)]
    RedeemAllowance { address: String },

    #[returns(IsTxProcessedResponse)]
    IsTxProcessed { tx_id_hex: String },

    #[returns(IsOutpointProcessedResponse)]
    IsOutpointProcessed { tx_id_hex: String, vout: u32 },

    /// Level-3 fraud-proof support: is this BTC txid a recorded, fulfilled
    /// withdrawal? `btc_txid` is internal-byte-order hex — the exact form
    /// `MarkWithdrawalFulfilled` stores (`hex::encode(parsed.txid)`), so a
    /// fraud-proof submitter computes it the same way and the lookup matches.
    #[returns(IsFulfilledTxidResponse)]
    IsFulfilledTxid { btc_txid: String },

    /// Fetch one withdrawal by id.
    #[returns(WithdrawalResponse)]
    Withdrawal { id: u64 },

    /// Page through signable PENDING withdrawals (the FROST work queue).
    /// Challenge-window requests are withheld until `env.block.time >= unlock_at`;
    /// use `AllWithdrawals` for monitoring/auditing pre-unlock requests.
    /// `start_after` is an exclusive id cursor; `limit` defaults to 30, max 100.
    #[returns(WithdrawalsResponse)]
    PendingWithdrawals {
        start_after: Option<u64>,
        limit: Option<u32>,
    },

    /// Page through ALL withdrawals regardless of status (auditing/dashboard).
    #[returns(WithdrawalsResponse)]
    AllWithdrawals {
        start_after: Option<u64>,
        limit: Option<u32>,
    },
}

#[cw_serde]
pub struct ConfigResponse {
    pub admin: String,
    pub fulfiller: String,
    pub spv_contract: String,
    pub deposit_script_hex: String,
    pub min_confirmations: u32,
    pub testnet_mode: bool,
    pub max_bridged_sat: u64,
    pub max_deposit_sat: u64,
    pub max_mint_per_day_sat: u64,
    pub max_withdrawal_fee_sat: u64,
    pub wbtc_subdenom: String,
    pub wbtc_full_denom: String,
}

#[cw_serde]
pub struct StatusResponse {
    pub paused: bool,
    pub total_minted_sat: u64,
    pub max_bridged_sat: u64,
    pub remaining_capacity_sat: u64,
    pub minted_today_sat: u64,
    pub mint_day_utc: u64,
    pub security_migration_complete: bool,
    /// True when only allowlisted addresses may `BurnForWithdrawal`.
    pub redeem_gated: bool,
    /// Immutable contract-side outbound safety bounds.
    pub min_withdrawal_sat: u64,
    pub max_withdrawal_sat: u64,
    pub max_withdrawal_per_day_sat: u64,
    pub withdrawn_today_sat: u64,
    pub withdraw_day_utc: u64,
}

#[cw_serde]
pub struct RedeemAllowanceEntry {
    pub address: String,
    pub allowance_sat: u64,
}

#[cw_serde]
pub struct RedeemAllowanceResponse {
    pub address: String,
    pub redeem_gated: bool,
    pub allowance_sat: u64,
}

#[cw_serde]
pub struct IsTxProcessedResponse {
    pub processed: bool,
}

#[cw_serde]
pub struct IsOutpointProcessedResponse {
    pub processed: bool,
}

#[cw_serde]
pub struct IsFulfilledTxidResponse {
    pub fulfilled: bool,
    /// The withdrawal id this txid fulfilled, if any.
    pub withdrawal_id: Option<u64>,
    /// The withdrawal id this txid was committed to as its authorized payout
    /// (pre-broadcast), if any.
    #[serde(default)]
    pub committed_withdrawal_id: Option<u64>,
}

#[cw_serde]
pub struct WithdrawalResponse {
    /// None if no withdrawal has that id.
    pub withdrawal: Option<Withdrawal>,
}

#[cw_serde]
pub struct WithdrawalsResponse {
    pub withdrawals: Vec<Withdrawal>,
}
