use crate::header::BtcHeader;
use cosmwasm_schema::{cw_serde, QueryResponses};

#[cw_serde]
pub struct InstantiateMsg {
    /// Hex-encoded 80-byte BTC header that anchors the chain. From this height
    /// forward, the contract is the canonical source of truth for the chain
    /// state. Picking a recent (deeply-confirmed) header keeps the trust window
    /// small; picking a much older one increases the relayer's catch-up cost.
    pub genesis_header: BtcHeader,
    /// The Bitcoin block height of `genesis_header`. Cannot be derived from
    /// the header bytes themselves, must be supplied (and is forever fixed).
    pub genesis_height: u32,
    /// Address allowed to call `submit_headers`. Required at instantiate —
    /// leaving this unset is how the 2026-08-01 forged-header window opened.
    /// Change later only via migrate (`MigrateMsg::submitter`).
    pub submitter: String,
    /// The `min(10, genesis_height)` headers immediately preceding the anchor,
    /// oldest first. Each must hash-link into the next (and the last into the
    /// anchor), so their timestamps are authenticated by the anchor and the
    /// first descendants get Bitcoin's exact 11-block median-time-past.
    #[serde(default)]
    pub prior_headers: Vec<BtcHeader>,
    /// Admin allowed to `Rollback` and to change `submitter` on migrate.
    #[serde(default)]
    pub owner: Option<String>,
}

#[cw_serde]
pub enum ExecuteMsg {
    /// Append `headers` to the chain in order, each extending the current tip.
    /// Atomic — if any header is invalid, the whole batch is rejected and the
    /// chain stays at its previous tip. Empty batches are rejected.
    SubmitHeaders { headers: Vec<BtcHeader> },
    /// OWNER only: drop every header above `to_height` so the relayer can
    /// replay the best chain after a Bitcoin reorg orphaned the stored tip.
    /// Replayed headers go through the full `SubmitHeaders` consensus checks.
    /// `to_height` may not go below the current difficulty epoch start (use a
    /// migrate with `trusted_checkpoint` for that).
    Rollback { to_height: u32 },
}

/// A block the operator has independently verified to be on Bitcoin's best
/// chain. Its hash commits to its difficulty bits, so the epoch state is
/// derived from it instead of from whatever header happens to be stored.
#[cw_serde]
pub struct TrustedCheckpoint {
    /// Must be a retarget boundary (height % 2016 == 0) already stored.
    pub height: u32,
    /// Block hash in display (explorer) order.
    pub block_hash_display: String,
    /// The `min(10, height)` headers preceding it, oldest first, hash-linked
    /// into the checkpoint. Replaces whatever is stored at those heights.
    pub prior_headers: Vec<BtcHeader>,
}

#[cw_serde]
pub struct MigrateMsg {
    /// Drop every header ABOVE this height and reset the tip to it. Used to
    /// excise forged headers (2026-08-01: heights 960547..=960574 were mined at
    /// regtest difficulty). The anchor at `rewind_to` is itself re-verified
    /// under the new PoW floor, so a rewind can't land on another forgery.
    /// `None` = version bump only, no state change.
    pub rewind_to: Option<u32>,

    /// Address allowed to call `submit_headers`. Set this to the BTC relayer.
    /// This is the PRIMARY defence against forged headers — the difficulty
    /// floor alone is not enough, because `bits` may legally declare Bitcoin's
    /// genesis difficulty (~2^32 hashes, seconds of GPU work).
    /// `None` leaves the current value unchanged.
    #[serde(default)]
    pub submitter: Option<String>,

    /// Address allowed to change `submitter` on a later migrate.
    /// `None` leaves the current value unchanged.
    #[serde(default)]
    pub owner: Option<String>,

    /// Required whenever consensus hardening is (re)activated or `rewind_to`
    /// is used: the chain is rewound to this independently trusted checkpoint
    /// and every later header must be replayed through `SubmitHeaders`.
    #[serde(default)]
    pub trusted_checkpoint: Option<TrustedCheckpoint>,
}

#[cw_serde]
#[derive(QueryResponses)]
pub enum QueryMsg {
    /// Returns the contract's metadata + tip height.
    #[returns(ChainTipResponse)]
    ChainTip {},

    /// Returns the header stored at `height`, or an error if out of range.
    #[returns(HeaderResponse)]
    HeaderAtHeight { height: u32 },

    /// Verify that `tx_id_hex` is included in the block at `block_height`,
    /// using the supplied Merkle proof. Returns `valid: true` only if:
    ///   (a) we have a header at block_height
    ///   (b) the proof reconstructs that header's merkle_root
    /// All hashes are NATURAL byte order (NOT display/explorer order).
    /// Position bits: bit i = 1 means the running hash is the RIGHT child
    /// of its sibling at level i. Empty `merkle_proof` = single-tx block.
    #[returns(VerifyTxInclusionResponse)]
    VerifyTxInclusion {
        tx_id_hex: String,
        merkle_proof: Vec<String>,
        position_bits: u32,
        block_height: u32,
    },
}

#[cw_serde]
pub struct ChainTipResponse {
    pub genesis_height: u32,
    pub tip_height: u32,
    /// Block hash of the tip in display (reversed-endian) form, matching
    /// how block explorers render it.
    pub tip_hash_display: String,
    pub consensus_hardened: bool,
    pub current_bits: Option<u32>,
}

#[cw_serde]
pub struct HeaderResponse {
    pub height: u32,
    pub header: BtcHeader,
    pub block_hash_display: String,
}

#[cw_serde]
pub struct VerifyTxInclusionResponse {
    pub valid: bool,
    /// Merkle root the proof reconstructed from tx_id + siblings (hex,
    /// natural byte order). Useful for relayers debugging proof construction.
    pub computed_merkle_root_hex: String,
    pub expected_merkle_root_hex: String,
}
