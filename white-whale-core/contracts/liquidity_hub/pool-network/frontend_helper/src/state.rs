use cosmwasm_std::Uint128;
use cw_storage_plus::Item;
use white_whale_std::pool_network::frontend_helper::{Config, TempState};

pub const CONFIG: Item<Config> = Item::new("config");

pub const TEMP_STATE: Item<TempState> = Item::new("temp_state");

/// The helper's LP token balance before the pending deposit, so the reply stakes only the newly minted LP.
pub const LP_BALANCE_BEFORE: Item<Uint128> = Item::new("lp_balance_before");
