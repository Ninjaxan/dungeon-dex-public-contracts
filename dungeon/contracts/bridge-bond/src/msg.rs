use cosmwasm_schema::{cw_serde, QueryResponses};
use cosmwasm_std::Uint128;

use crate::state::UnbondEntry;

#[cw_serde]
pub struct InstantiateMsg {
    pub admin: String,
    pub denom: String,
    pub members: Vec<String>,
    pub cap_ratio_bps: u16,
    pub unbond_period_secs: u64,
    pub bounty_bps: u16,
    pub bounty_cap_sat: u64,
    pub price_staleness_secs: u64,
    pub wbtc_mint: String,
    pub spv_contract: String,
    pub dgn_price_usd_e6: Uint128,
    pub btc_price_usd: Uint128,
}

#[cw_serde]
pub enum ExecuteMsg {
    /// Member locks bond (attach the bond denom).
    Bond {},
    /// Member starts unbonding `amount` — locked + slashable for the unbond
    /// period, and immediately stops counting toward the cap.
    RequestUnbond { amount: Uint128 },
    /// Member withdraws any matured unbondings.
    WithdrawBond {},
    /// Admin/oracle pushes fresh prices (live DEX-TWAP/Pyth wiring is later).
    UpdatePrices { dgn_price_usd_e6: Uint128, btc_price_usd: Uint128 },
    UpdateConfig {
        admin: Option<String>,
        cap_ratio_bps: Option<u16>,
        unbond_period_secs: Option<u64>,
        bounty_bps: Option<u16>,
        bounty_cap_sat: Option<u64>,
        price_staleness_secs: Option<u64>,
        add_members: Option<Vec<String>>,
        remove_members: Option<Vec<String>>,
    },
    /// Permissionless fraud proof (§5.2). Prove the federation spent a CUSTODY
    /// utxo in a confirmed BTC tx that is NOT a recorded fulfilled withdrawal →
    /// the bond is slashed (frozen) and the submitter earns the bounty.
    SubmitFraudProof {
        /// The confirmed BTC tx that moved custody (hex).
        spending_tx_hex: String,
        spending_merkle_proof: Vec<String>,
        spending_position_bits: u32,
        spending_block_height: u32,
        /// Which input of the spending tx to prove spends a custody output.
        input_index: u32,
        /// The prevout tx that `input_index` references (hex) + its SPV proof,
        /// proving the consumed output pays the custody scriptPubKey.
        prevout_tx_hex: String,
        prevout_merkle_proof: Vec<String>,
        prevout_position_bits: u32,
        prevout_block_height: u32,
    },
}

#[cw_serde]
pub struct MigrateMsg {}

// ── Minimal mirrors of the wbtc-mint queries we call ────────────────────────
// We can't depend on the wbtc-mint crate (its entry points aren't feature-
// gated → duplicate-symbol in our wasm). serde ignores unknown fields, so the
// partial response structs deserialize wbtc-mint's full responses fine.
#[cw_serde]
pub enum WbtcMintQuery {
    Config {},
    IsFulfilledTxid { btc_txid: String },
    Status {},
}
#[cw_serde]
pub struct WbtcStatusResponse {
    /// Outstanding backed wBTC (sat) — the federation's custody exposure.
    pub total_minted_sat: u64,
}
#[cw_serde]
pub struct WbtcMintConfigResponse {
    pub deposit_script_hex: String,
    pub min_confirmations: u32,
}
#[cw_serde]
pub struct WbtcIsFulfilledResponse {
    pub fulfilled: bool,
    /// Set when the txid is a payout committed by the signing workflow before
    /// broadcast (authorized, even if not yet marked fulfilled).
    #[serde(default)]
    pub committed_withdrawal_id: Option<u64>,
}

#[cw_serde]
#[derive(QueryResponses)]
pub enum QueryMsg {
    #[returns(ConfigResponse)]
    Config {},
    #[returns(MemberBondResponse)]
    MemberBond { address: String },
    #[returns(MembersResponse)]
    Members {},
    #[returns(CapResponse)]
    CapSat {},
    #[returns(StatusResponse)]
    Status {},
    /// The slash record, if the federation has been slashed.
    #[returns(SlashInfoResponse)]
    SlashInfo {},
}

#[cw_serde]
pub struct SlashInfoResponse {
    pub slashed: bool,
    pub info: Option<crate::state::SlashInfo>,
}

#[cw_serde]
pub struct ConfigResponse {
    pub admin: String,
    pub denom: String,
    pub cap_ratio_bps: u16,
    pub unbond_period_secs: u64,
    pub bounty_bps: u16,
    pub bounty_cap_sat: u64,
    pub price_staleness_secs: u64,
    pub wbtc_mint: String,
    pub spv_contract: String,
    pub dgn_price_usd_e6: Uint128,
    pub btc_price_usd: Uint128,
    pub price_updated_at: u64,
}

#[cw_serde]
pub struct MemberBondResponse {
    pub bonded: Uint128,
    pub unbonding: Vec<UnbondEntry>,
}

#[cw_serde]
pub struct MembersResponse {
    pub members: Vec<String>,
}

#[cw_serde]
pub struct CapResponse {
    /// Max BTC (sat) bridgeable given the bond + prices. 0 if stale/slashed.
    pub max_bridged_sat: u64,
    pub stale: bool,
    pub slashed: bool,
}

#[cw_serde]
pub struct StatusResponse {
    pub slashed: bool,
    pub total_bond: Uint128,
    pub max_bridged_sat: u64,
}
