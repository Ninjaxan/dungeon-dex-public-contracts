use cosmwasm_std::StdError;
use thiserror::Error;

#[derive(Error, Debug, PartialEq)]
pub enum ContractError {
    #[error("{0}")]
    Std(#[from] StdError),

    #[error("unauthorized — admin only")]
    Unauthorized {},

    #[error("contract is paused; mints/burns disabled")]
    Paused {},

    #[error("tx {tx_id} already processed (idempotency guard)")]
    TxAlreadyProcessed { tx_id: String },

    #[error("outpoint {tx_id}:{vout} already processed")]
    OutpointAlreadyProcessed { tx_id: String, vout: u32 },

    #[error("invalid ticket id")]
    InvalidTicketId {},

    #[error("Bitcoin transaction has no output at vout {vout}")]
    OutputIndexOutOfRange { vout: u32 },

    #[error("deposit output mismatch at vout {vout}: expected {expected} sat to custody, found {found} sat")]
    DepositOutputMismatch {
        vout: u32,
        expected: u64,
        found: u64,
    },

    #[error("deposit {amount_sat} sat exceeds per-deposit cap {cap_sat}")]
    DepositCapExceeded { amount_sat: u64, cap_sat: u64 },

    #[error("daily mint limit exceeded: already {minted_today_sat} + {amount_sat} > {cap_sat}")]
    DailyMintCapExceeded {
        minted_today_sat: u64,
        amount_sat: u64,
        cap_sat: u64,
    },

    #[error("insufficient confirmations: tip {tip} - block {block} = {actual}, need {required}")]
    InsufficientConfirmations {
        tip: u32,
        block: u32,
        actual: u32,
        required: u32,
    },

    #[error("SPV verification failed: tx not in claimed block")]
    SpvVerificationFailed {},

    #[error("provided raw_tx hash does not match claimed tx_id")]
    TxIdMismatch {},

    #[error("no output in tx pays the federation deposit address")]
    NoDepositOutputFound {},

    #[error("mint would exceed bridge cap: have {minted_sat} + {amount_sat} > cap {cap_sat}")]
    BridgeCapExceeded {
        minted_sat: u64,
        amount_sat: u64,
        cap_sat: u64,
    },

    #[error("invalid raw tx bytes: {reason}")]
    InvalidTx { reason: String },

    #[error("invalid burn — funds must contain exactly the wBTC denom in the requested amount")]
    InvalidBurn {},

    #[error("withdrawal amount {amount_sat} sat is outside the hard range {min_sat}..={max_sat}")]
    WithdrawalAmountOutOfRange {
        amount_sat: u64,
        min_sat: u64,
        max_sat: u64,
    },

    #[error("daily withdrawal limit exceeded: already {withdrawn_today_sat} + {amount_sat} > {cap_sat}")]
    DailyWithdrawalCapExceeded {
        withdrawn_today_sat: u64,
        amount_sat: u64,
        cap_sat: u64,
    },

    #[error("amount overflow")]
    AmountOverflow {},

    #[error("supply counter underflow: tracked {tracked_sat}, requested burn {burn_sat}")]
    CounterUnderflow { tracked_sat: u64, burn_sat: u64 },

    #[error("bridge security migration is incomplete; cannot unpause")]
    SecurityMigrationIncomplete {},

    #[error("unsafe mainnet bridge configuration: {reason}")]
    UnsafeMainnetConfiguration { reason: String },

    #[error("bridge must be paused before changing security configuration")]
    ConfigUpdateRequiresPause {},

    #[error("invalid bps (>10000)")]
    InvalidBps {},

    #[error("invalid btc destination address")]
    InvalidBtcDestination {},

    #[error("withdrawal {id} not found")]
    WithdrawalNotFound { id: u64 },

    #[error("withdrawal {id} is not pending (current: {status}) — already resolved")]
    WithdrawalNotPending { id: u64, status: String },

    #[error("btc_txid {txid} already used to fulfill another withdrawal")]
    BtcTxidAlreadyUsed { txid: String },

    #[error("invalid btc_txid: must be 64 hex chars (32-byte txid)")]
    InvalidBtcTxid {},

    #[error("invalid destination script_pubkey hex: {reason}")]
    InvalidDestinationScript { reason: String },

    #[error("Bitcoin destination address and script_pubkey do not match")]
    DestinationScriptMismatch {},

    #[error("withdrawal {id} can no longer be cancelled after its signing deadline (now {now}, unlock_at {unlock_at})")]
    WithdrawalCancellationClosed { id: u64, now: u64, unlock_at: u64 },

    #[error("withdrawal {id} can no longer be frozen after its challenge window (now {now}, unlock_at {unlock_at})")]
    WithdrawalFreezeWindowClosed { id: u64, now: u64, unlock_at: u64 },

    #[error("withdrawal tx pays an output to neither the recipient nor the custody (change) address — not a valid fulfillment")]
    OutputToUnknownScript {},

    #[error("withdrawal payout mismatch: recipient got {paid} sat, expected {expected} (minus fee ≤ {max_fee})")]
    WithdrawalAmountMismatch {
        paid: u64,
        expected: u64,
        max_fee: u64,
    },

    #[error("withdrawal fulfillment pays 0 sat to the recipient — zero-pay fulfillments are forbidden")]
    WithdrawalZeroPayout {},

    #[error("max_withdrawal_fee_sat {fee} exceeds hard cap {cap}")]
    WithdrawalFeeCapExceeded { fee: u64, cap: u64 },

    #[error("withdrawal {id} is still in its challenge window: now {now} < unlock_at {unlock_at} — cannot fulfill yet")]
    WithdrawalInChallengeWindow { id: u64, now: u64, unlock_at: u64 },

    #[error(
        "withdrawal {id} is frozen (challenged) — resolve via Unfreeze or Cancel before fulfilling"
    )]
    WithdrawalFrozen { id: u64 },

    #[error("redemption not allowed: requested {requested} sat, allowance {allowance} sat")]
    RedemptionNotAllowed { requested: u64, allowance: u64 },

    #[error("withdrawal {id} has no committed payout txid — CommitWithdrawalPayout first")]
    PayoutNotCommitted { id: u64 },

    #[error("withdrawal {id} already has a committed payout txid")]
    PayoutAlreadyCommitted { id: u64 },

    #[error("tx {txid} is not the payout committed for withdrawal {id}")]
    PayoutTxidMismatch { id: u64, txid: String },
}
