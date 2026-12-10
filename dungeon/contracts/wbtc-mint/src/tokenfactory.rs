//! CosmWasm custom-message bindings for the Strangelove x/tokenfactory module
//! (`github.com/strangelove-ventures/tokenfactory`) wired into dungeon-1 via
//! `tokenfactorybindings.RegisterCustomPlugins` in app.go.
//!
//! The chain's `message_plugin.go` deserializes the `custom` field of a
//! `CosmosMsg::Custom` into its Go `TokenFactoryMsg`, so these variants MUST
//! serialize to the exact JSON it expects, e.g.
//!   `{"mint_tokens":{"denom":"factory/…/wbtc","amount":"1000","mint_to_address":"dungeon1…"}}`
//!
//! Field names verified against tag `v0.50.3-wasmvm2`,
//! `x/tokenfactory/bindings/types/msg.go` (the version pinned in dungeonchain
//! go.mod). dungeon-1 charges NO denom-creation fee (`denom_creation_fee: []`),
//! only gas, so CreateDenom needs no attached funds.

use cosmwasm_schema::cw_serde;
use cosmwasm_std::{CosmosMsg, CustomMsg, Uint128};

#[cw_serde]
pub enum TokenFactoryMsg {
    /// Create `factory/<this-contract>/<subdenom>`. The sender (this contract)
    /// becomes the denom admin, which is what authorizes later mint/burn.
    CreateDenom { subdenom: String },
    /// Mint `amount` of `denom` directly to `mint_to_address`. Admin-only.
    MintTokens {
        denom: String,
        amount: Uint128,
        mint_to_address: String,
    },
    /// Burn `amount` of `denom` from `burn_from_address`. Admin-only;
    /// dungeon-1 has `EnableBurnFrom`, and we always burn from this contract's
    /// own balance (the funds the user attached), so this is safe.
    BurnTokens {
        denom: String,
        amount: Uint128,
        burn_from_address: String,
    },
}

impl CustomMsg for TokenFactoryMsg {}

impl From<TokenFactoryMsg> for CosmosMsg<TokenFactoryMsg> {
    fn from(msg: TokenFactoryMsg) -> Self {
        CosmosMsg::Custom(msg)
    }
}
