//! wBTC mint/burn for dungeon-1.
//!
//! Sits on top of the BTC SPV light client. Flow:
//!
//!   DEPOSIT (mint):
//!     1. User sends BTC to the federation deposit address on Bitcoin.
//!     2. After 6 confirmations, anyone (relayer or user) submits to this
//!        contract: raw_tx_bytes + merkle_proof + position_bits + block_height
//!        + recipient.
//!     3. We hash the raw tx → must match the merkle proof leaf (no lying
//!        about tx contents).
//!     4. Query the SPV contract: VerifyTxInclusion → must return valid.
//!     5. Confirmation depth check: tip - block_height >= min_confirmations.
//!     6. Parse outputs in the raw tx; sum amounts paid to the deposit
//!        address script.
//!     7. Cap check: minted_so_far + amount <= cap (oracle-fed, ratio of
//!        slashable DGN). v1 stub: hardcoded MAX_BRIDGED_SAT until oracle lands.
//!     8. Mark tx_id as processed (idempotency).
//!     9. Mint wBTC tokenfactory denom to recipient.
//!
//!   WITHDRAWAL (burn):
//!     1. User sends wBTC to this contract via execute.funds + a
//!        BurnForWithdrawal { btc_destination_address } message.
//!     2. We burn the wBTC, decrement total_minted_sat, emit a
//!        WithdrawalRequested event for off-chain FROST signers to fulfill.
//!     3. Off-chain: signers run FROST round 1+2, broadcast a Bitcoin tx
//!        sending BTC to the destination, settle on-chain.
//!
//!   SAFETY:
//!     - Pause/unpause guard on every state-changing path (admin emergency stop).
//!     - Bridged-cap enforced on every mint (refuse if would exceed).
//!     - Tx idempotency (no double-mint of same BTC deposit).
//!     - Min confirmations gate (defends against shallow reorgs).

pub mod btc_tx;
pub mod btc_address;
pub mod contract;
pub mod error;
pub mod msg;
pub mod state;
pub mod tokenfactory;

pub use crate::error::ContractError;

use cosmwasm_std::{entry_point, Binary, Deps, DepsMut, Env, MessageInfo, Response, StdResult};

use crate::msg::{ExecuteMsg, InstantiateMsg, MigrateMsg, QueryMsg};
use crate::tokenfactory::TokenFactoryMsg;

#[entry_point]
pub fn instantiate(
    deps: DepsMut,
    env: Env,
    info: MessageInfo,
    msg: InstantiateMsg,
) -> Result<Response<TokenFactoryMsg>, ContractError> {
    contract::instantiate(deps, env, info, msg)
}

#[entry_point]
pub fn execute(
    deps: DepsMut,
    env: Env,
    info: MessageInfo,
    msg: ExecuteMsg,
) -> Result<Response<TokenFactoryMsg>, ContractError> {
    contract::execute(deps, env, info, msg)
}

#[entry_point]
pub fn query(deps: Deps, env: Env, msg: QueryMsg) -> StdResult<Binary> {
    contract::query(deps, env, msg)
}

#[entry_point]
pub fn migrate(deps: DepsMut, env: Env, msg: MigrateMsg) -> Result<Response<TokenFactoryMsg>, ContractError> {
    contract::migrate(deps, env, msg)
}
