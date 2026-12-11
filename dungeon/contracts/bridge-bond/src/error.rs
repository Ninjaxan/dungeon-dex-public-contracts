use cosmwasm_std::{StdError, Uint128};
use thiserror::Error;

#[derive(Error, Debug, PartialEq)]
pub enum ContractError {
    #[error("{0}")]
    Std(#[from] StdError),

    #[error("unauthorized — admin only")]
    Unauthorized {},

    #[error("not a federation member")]
    NotMember {},

    #[error("invalid bond — attach exactly the bond denom, amount > 0")]
    InvalidBond {},

    #[error("insufficient bonded balance: have {have}, requested {requested}")]
    InsufficientBond { have: Uint128, requested: Uint128 },

    #[error("bridge bond has been slashed — bonds are frozen")]
    Slashed {},

    #[error("nothing matured to withdraw")]
    NothingMatured {},

    #[error("invalid bps (>10000)")]
    InvalidBps {},

    // ── Fraud-proof (§5.2) ──────────────────────────────────────────────
    #[error("malformed bitcoin tx: {reason}")]
    InvalidTx { reason: String },

    #[error("already slashed — fraud already proven, bonds frozen")]
    AlreadySlashed {},

    #[error("SPV verification failed for the {which} tx (not included in a known block)")]
    SpvInvalid { which: String },

    #[error("insufficient confirmations for {which}: have {actual}, need {required}")]
    InsufficientConfirmations { which: String, actual: u32, required: u32 },

    #[error("input_index {idx} out of bounds ({n_inputs} inputs)")]
    InputIndexOutOfBounds { idx: u32, n_inputs: usize },

    #[error("prevout tx txid does not match the input's referenced prevout")]
    PrevoutMismatch {},

    #[error("prev_vout {vout} out of bounds ({n_outputs} outputs in prevout tx)")]
    VoutOutOfBounds { vout: u32, n_outputs: usize },

    #[error("the proven input does not spend a CUSTODY output — no fraud")]
    NotCustodyInput {},

    #[error("the spending tx IS a recorded, fulfilled withdrawal — a legitimate spend, not fraud")]
    NotFraud {},

    #[error("custody script in wbtc-mint config is invalid hex: {reason}")]
    BadCustodyScript { reason: String },

    #[error("bridge exposure {exposure_sat} sat exceeds the cap {cap_sat} sat backed by the remaining bond — withdrawal held")]
    ExposureExceedsCap { exposure_sat: u64, cap_sat: u64 },
}
