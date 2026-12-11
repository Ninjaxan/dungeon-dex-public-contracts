use cosmwasm_schema::cw_serde;
use cosmwasm_std::{Addr, Uint128};
use cw_storage_plus::Item;

use crate::msg::SwapOperation;

#[cw_serde]
pub struct Config {
    pub admin: Option<Addr>,
    pub max_operations: u32,
}

pub const CONFIG: Item<Config> = Item::new("config");

/// Transient state for an in-flight multi-hop pipeline. Set on every
/// ExecuteSwapOperations call; cleared on the last reply. Storage is keyed
/// only by "swap_pipeline" — concurrent swaps in the same block from the
/// same router instance would clobber each other. Acceptable since the
/// reply chain runs synchronously within a single tx; one tx = one
/// pipeline at a time.
#[cw_serde]
pub struct SwapPipeline {
    pub operations: Vec<SwapOperation>,
    /// Index of the operation we're CURRENTLY executing (0-based). We
    /// kick off operation N as part of handling reply (N-1). When this
    /// equals `operations.len()`, the pipeline is complete.
    pub next_op_idx: u32,
    pub minimum_receive: Option<Uint128>,
    pub recipient: Addr,
    pub max_spread: Option<String>,
    /// Router balance of the in-flight hop's ask denom snapshotted just before
    /// that hop was dispatched. The hop's output is `balance_after - baseline`,
    /// so funds already sitting in the router are never forwarded or paid out.
    #[serde(default)]
    pub ask_baseline: Uint128,
}

pub const SWAP_PIPELINE: Item<SwapPipeline> = Item::new("swap_pipeline");

/// SubMsg reply IDs. Distinct IDs per hop would let us track per-hop in
/// the reply handler; instead we use a single ID and read pipeline state
/// from storage to know what hop we just finished.
pub const HOP_REPLY_ID: u64 = 1;
