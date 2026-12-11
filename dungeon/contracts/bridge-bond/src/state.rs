use cosmwasm_schema::cw_serde;
use cosmwasm_std::{Addr, Uint128};
use cw_storage_plus::{Item, Map};

#[cw_serde]
pub struct Config {
    /// Admin: manage members, prices, params. v2 → dungeon-1 governance.
    pub admin: Addr,
    /// Bond denom (e.g. "udgn").
    pub denom: String,
    /// Fraction of the bond's USD value that may be bridged, in bps.
    /// 2500 = 25% (bond must be 4× the bridged BTC value).
    pub cap_ratio_bps: u16,
    /// Seconds a requested unbond is locked (slashable) before withdrawal.
    /// Matches the chain's 20-day staking unbonding.
    pub unbond_period_secs: u64,
    /// Fraud-proof bounty in bps of slashed value, capped at `bounty_cap_sat`.
    pub bounty_bps: u16,
    pub bounty_cap_sat: u64,
    /// Max age (secs) of the price before the cap is treated as 0 (auto-halt).
    pub price_staleness_secs: u64,
    /// The wbtc-mint contract this bond backs (for fraud proofs, next increment).
    pub wbtc_mint: Addr,
    /// The SPV light client (for fraud proofs, next increment).
    pub spv_contract: Addr,
}

#[cw_serde]
pub struct Prices {
    /// USD per 1 DGN, scaled ×1e6 (e.g. $0.05 → 50_000).
    pub dgn_price_usd_e6: Uint128,
    /// USD per 1 BTC (whole USD, e.g. 90000).
    pub btc_price_usd: Uint128,
    /// Unix seconds when last updated.
    pub updated_at: u64,
}

#[cw_serde]
pub struct UnbondEntry {
    pub amount: Uint128,
    pub release_at: u64, // unix secs
}

/// Recorded when a fraud proof slashes the federation — the audit trail + the
/// basis for a future victim-compensation claim against the frozen pool.
#[cw_serde]
pub struct SlashInfo {
    /// The fraudulent custody-spend txid (internal-byte-order hex, as parsed).
    pub fraud_btc_txid: String,
    pub spending_block_height: u32,
    /// Who submitted the winning fraud proof (got the bounty).
    pub submitter: Addr,
    /// Total bond frozen at the moment of slash.
    pub slashed_total: Uint128,
    /// Bounty paid out to the submitter (subset of slashed_total).
    pub bounty_paid: Uint128,
    pub slashed_at: u64, // unix secs
}

pub const CONFIG: Item<Config> = Item::new("config");
pub const PRICES: Item<Prices> = Item::new("prices");
/// Federation member allowlist (only members may bond).
pub const MEMBERS: Map<&Addr, ()> = Map::new("members");
/// Active bonded balance per member (counts toward the cap).
pub const BONDS: Map<&Addr, Uint128> = Map::new("bonds");
/// Sum of active bonds (the cap denominator).
pub const TOTAL_BOND: Item<Uint128> = Item::new("total_bond");
/// In-flight unbondings per member (NOT counted toward the cap, but still
/// slashable until withdrawn).
pub const UNBONDING: Map<&Addr, Vec<UnbondEntry>> = Map::new("unbonding");
/// Sum of every UNBONDING entry (still slashable). Counted in the slashed total
/// + bounty base, never in the cap. Recomputed from UNBONDING in `migrate`.
pub const TOTAL_UNBONDING: Item<Uint128> = Item::new("total_unbonding");
/// Set true once a fraud proof slashes the federation — freezes everything.
pub const SLASHED: Item<bool> = Item::new("slashed");
/// Details of the slash (set alongside SLASHED). Audit trail + victim-claim basis.
pub const SLASH_INFO: Item<SlashInfo> = Item::new("slash_info");
