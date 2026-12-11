use cosmwasm_std::{OverflowError, StdError};
use thiserror::Error;

#[derive(Error, Debug, PartialEq)]
pub enum ContractError {
    #[error("{0}")]
    Std(#[from] StdError),

    #[error("{0}")]
    Overflow(#[from] OverflowError),

    #[error("Unauthorized")]
    Unauthorized,

    #[error("No swap operations provided")]
    NoOperations,

    #[error("Too many swap operations (max {max})")]
    TooManyOperations { max: u32 },

    #[error("Operation {idx}: offer denom must match previous ask denom")]
    OperationChainBroken { idx: usize },

    #[error("Single-coin input required for swap; got {count} coin entries")]
    SingleCoinInputRequired { count: usize },

    #[error("Input coin denom '{got}' does not match first operation's offer denom '{expected}'")]
    InputDenomMismatch { got: String, expected: String },

    #[error("Minimum receive not met: got {received}, expected at least {minimum}")]
    MinimumReceiveNotMet { received: String, minimum: String },

    #[error("Unexpected reply ID: {id}")]
    UnexpectedReply { id: u64 },

    #[error("Reply state missing — pipeline corrupted")]
    ReplyStateMissing,

    #[error("Operation {idx}: offer and ask denom must differ")]
    SameDenomHop { idx: usize },
}
