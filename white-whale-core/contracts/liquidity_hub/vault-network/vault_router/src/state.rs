use cosmwasm_schema::cw_serde;
use cosmwasm_std::{Addr, CosmosMsg, Uint128};
use cw_storage_plus::Item;
use white_whale_std::pool_network::asset::Asset;
use white_whale_std::vault_network::vault_router::Config;

pub const CONFIG: Item<Config> = Item::new("config");

/// The flash-loan the router is currently executing. Created by `FlashLoan`, the only trusted source
/// of the continuation: `NextLoan` and `CompleteLoan` never take loan details from their message.
#[cw_serde]
pub struct ActiveLoan {
    pub initiator: Addr,
    /// (vault, asset) pairs, in the order they are loaned
    pub loaned_assets: Vec<(String, Asset)>,
    /// the router's balance of each loaned asset before the loan; it is never paid out as profit
    pub pre_loan_balances: Vec<Uint128>,
    /// the user messages to run once every asset is loaned
    pub payload: Vec<CosmosMsg>,
    /// how many vaults have already sent their loan back through `NextLoan`
    pub loans_received: u64,
}

pub const ACTIVE_LOAN: Item<ActiveLoan> = Item::new("active_loan");
