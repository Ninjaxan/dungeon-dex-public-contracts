use cosmwasm_std::StdError;
use thiserror::Error;

#[derive(Error, Debug, PartialEq)]
pub enum ContractError {
    #[error("{0}")]
    Std(#[from] StdError),

    #[error("unauthorized")]
    Unauthorized {},

    #[error("only {expected} may submit headers (got {got})")]
    NotSubmitter { expected: String, got: String },

    #[error("submitter must be set before headers can be accepted")]
    SubmitterRequired {},

    #[error("header bytes wrong length: got {got} expected 80")]
    BadHeaderLength { got: usize },

    #[error("header proof-of-work invalid (hash > target)")]
    InsufficientPow {},

    #[error("header bits encode an invalid target (overflow or zero)")]
    InvalidTarget {},

    #[error("header does not extend tip: prev_hash mismatch (expected {expected}, got {got})")]
    PrevHashMismatch { expected: String, got: String },

    #[error("no headers submitted yet — instantiate with at least one genesis header")]
    NoChain {},

    #[error("requested height {height} above tip {tip}")]
    HeightAboveTip { height: u32, tip: u32 },

    #[error("requested height {height} below contract genesis {genesis}")]
    HeightBelowGenesis { height: u32, genesis: u32 },

    #[error("submit_headers called with empty list")]
    EmptyHeaderBatch {},

    #[error("consensus hardening state is absent; migrate before accepting another header")]
    ConsensusHardeningRequired {},

    #[error("new SPV anchors must be at a Bitcoin retarget boundary (height {height})")]
    GenesisNotRetargetBoundary { height: u32 },

    #[error("header {height} declares bits {got:#010x}; consensus requires {expected:#010x}")]
    UnexpectedDifficulty { height: u32, expected: u32, got: u32 },

    #[error("header {height} timestamp {time} is not above median-time-past {median}")]
    InvalidMedianTimePast { height: u32, time: u32, median: u32 },

    #[error("header {height} timestamp {time} is more than two hours beyond chain time {chain_time}")]
    HeaderTooFarInFuture { height: u32, time: u32, chain_time: u64 },

    #[error("cannot activate retarget validation: current epoch start {epoch_start} predates stored genesis {genesis}")]
    RetargetCheckpointUnavailable { epoch_start: u32, genesis: u32 },

    #[error("merkle proof invalid (computed root != header.merkle_root)")]
    InvalidMerkleProof {},

    #[error("a trusted checkpoint is required to (re)activate consensus validation")]
    TrustedCheckpointRequired {},

    #[error("trusted checkpoint mismatch: {reason}")]
    CheckpointMismatch { reason: String },

    #[error("prior headers invalid: {reason}")]
    InvalidPriorHeaders { reason: String },

    #[error("rollback target {to_height} must be in [{min}, tip {tip})")]
    InvalidRollback { to_height: u32, min: u32, tip: u32 },
}
