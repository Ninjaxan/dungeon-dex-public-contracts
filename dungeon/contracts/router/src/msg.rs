use cosmwasm_schema::{cw_serde, QueryResponses};
use cosmwasm_std::Uint128;

#[cw_serde]
pub struct InstantiateMsg {
    /// Admin who can update config + migrate. Optional — leave None for no admin.
    pub admin: Option<String>,
    /// Hard cap on number of hops per swap. Default 6 if unset; protects
    /// against runaway gas + malicious deep pipelines.
    pub max_operations: Option<u32>,
}

/// A single hop in the multi-hop pipeline. The router will:
///   1. Take the current native-coin balance of `offer_denom`,
///   2. Send it to `pool_address` with a `swap` message,
///   3. After reply, check the balance of `ask_denom` to determine the
///      next-hop input.
#[cw_serde]
pub struct SwapOperation {
    pub pool_address: String,
    pub offer_denom: String,
    pub ask_denom: String,
}

#[cw_serde]
pub enum ExecuteMsg {
    /// Execute a multi-hop swap. Funds must be attached to the call.
    /// Only one native coin allowed; its denom must match `operations[0].offer_denom`.
    ExecuteSwapOperations {
        operations: Vec<SwapOperation>,
        /// Optional minimum amount of the final ask_denom to receive. If the
        /// realized output is below this, the WHOLE transaction reverts.
        minimum_receive: Option<Uint128>,
        /// Recipient of the final output. Defaults to the original sender.
        to: Option<String>,
        /// Optional max-spread per hop. Forwarded verbatim to each pool's
        /// `swap` message. Strings like "0.005" = 0.5%. Pool defines the
        /// allowed range; router does NOT enforce.
        max_spread: Option<String>,
    },

    /// Admin-only: update the max_operations cap.
    UpdateConfig {
        max_operations: Option<u32>,
        admin: Option<String>,
    },
}

#[cw_serde]
#[derive(QueryResponses)]
pub enum QueryMsg {
    #[returns(ConfigResponse)]
    Config {},
}

#[cw_serde]
pub struct ConfigResponse {
    pub admin: Option<String>,
    pub max_operations: u32,
}

/// Internal: the message we send to each White Whale pool contract for a swap.
/// Matches the standard terraswap pair swap shape. Funds attached to the
/// MsgExecuteContract carry the offered amount.
#[cw_serde]
pub enum PoolExecuteMsg {
    Swap {
        offer_asset: PoolAsset,
        belief_price: Option<String>,
        max_spread: Option<String>,
        to: Option<String>,
    },
}

#[cw_serde]
pub struct PoolAsset {
    pub info: PoolAssetInfo,
    pub amount: Uint128,
}

#[cw_serde]
pub enum PoolAssetInfo {
    NativeToken { denom: String },
    Token { contract_addr: String },
}
