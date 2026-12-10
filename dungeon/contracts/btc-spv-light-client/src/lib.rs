//! Bitcoin SPV light client for dungeon-1.
//!
//! Stores a chain of Bitcoin block headers and validates each new header
//! against the previous tip (PoW + prev_hash linkage). This is the
//! verification layer beneath wBTC mint/burn — a deposit on Bitcoin proves
//! itself trustlessly via a Merkle proof against a header this contract
//! has accepted.
//!
//! MVP scope (this commit):
//!   - submit_headers: append new headers to the canonical chain
//!   - chain_tip / header_at_height queries
//!   - PoW verification (compact bits → 256-bit target → double-SHA256 ≤ target)
//!   - prev_hash linkage to refuse orphans
//!
//! NOT in this commit (each is its own follow-up):
//!   - Difficulty retarget validation (currently trusts the bits a relayer submits;
//!     a malicious relayer cannot fake PoW but COULD lower difficulty to make
//!     forks cheaper. Add retarget check before mainnet trust.)
//!   - Reorg handling (longest-work fork wins). MVP is append-only.
//!   - Merkle proof of tx inclusion. Needed before the mint contract is wired.
//!   - Mint/burn module — separate contract that calls verify_tx_proof here.

pub mod contract;
pub mod error;
pub mod header;
pub mod merkle;
pub mod msg;
pub mod state;

pub use crate::error::ContractError;

use cosmwasm_std::{Binary, Deps, DepsMut, Env, MessageInfo, Response, StdResult};
#[cfg(not(feature = "library"))]
use cosmwasm_std::entry_point;

use crate::msg::{ExecuteMsg, InstantiateMsg, MigrateMsg, QueryMsg};

// Entry points are gated behind `not(feature = "library")` so that contracts
// importing this crate for its `msg` types (e.g. wbtc-mint, which does a
// cross-contract WasmQuery) with `features = ["library"]` don't also pull in
// these exported wasm symbols — that caused duplicate `instantiate/execute/
// query` symbols when building wbtc-mint to wasm.
#[cfg_attr(not(feature = "library"), entry_point)]
pub fn instantiate(
    deps: DepsMut,
    env: Env,
    info: MessageInfo,
    msg: InstantiateMsg,
) -> Result<Response, ContractError> {
    contract::instantiate(deps, env, info, msg)
}

#[cfg_attr(not(feature = "library"), entry_point)]
pub fn execute(
    deps: DepsMut,
    env: Env,
    info: MessageInfo,
    msg: ExecuteMsg,
) -> Result<Response, ContractError> {
    contract::execute(deps, env, info, msg)
}

#[cfg_attr(not(feature = "library"), entry_point)]
pub fn query(deps: Deps, env: Env, msg: QueryMsg) -> StdResult<Binary> {
    contract::query(deps, env, msg)
}

#[cfg_attr(not(feature = "library"), entry_point)]
pub fn migrate(deps: DepsMut, _env: Env, msg: MigrateMsg) -> Result<Response, ContractError> {
    contract::migrate(deps, msg)
}
