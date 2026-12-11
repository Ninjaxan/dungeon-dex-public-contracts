use cosmwasm_schema::cw_serde;
use cosmwasm_std::{CanonicalAddr, Uint128};
use cw_storage_plus::{Item, Map};
use white_whale_std::pool_network::router::SwapOperation;

#[cw_serde]
pub struct Config {
    pub terraswap_factory: CanonicalAddr,
}

pub const CONFIG: Item<Config> = Item::new("config");
pub const SWAP_ROUTES: Map<(&str, &str), Vec<SwapOperation>> = Map::new("swap_routes");

/// How much the next swap hop may spend. Only exists while a multi-hop swap is executing.
#[cw_serde]
pub enum HopOffer {
    /// The exact amount the router received from the user for the first hop.
    Exact(Uint128),
    /// The router's balance of the hop's offer asset before the previous hop swapped; the hop spends
    /// only the increase produced by that swap.
    Baseline(Uint128),
}

pub const PENDING_HOP: Item<HopOffer> = Item::new("pending_hop");
