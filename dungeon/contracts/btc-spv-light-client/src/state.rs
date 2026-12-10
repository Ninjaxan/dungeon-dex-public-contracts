//! On-chain storage for the BTC SPV light client.
//!
//! MVP layout (append-only, no fork resolution):
//!   HEADERS         Map<height, BtcHeader>   — every accepted header keyed by its height
//!   TIP_HEIGHT      Item<u32>                — current tip; HEADERS[TIP_HEIGHT] is canonical
//!   GENESIS_HEIGHT  Item<u32>                — height of the header passed at instantiate
//!
//! NOT in MVP (each is its own follow-up):
//!   - TOTAL_WORK Item — cumulative work for reorg resolution (defer until we
//!     add fork handling; today we reject anything that doesn't extend the tip)
//!   - HEADER_BY_HASH Map<[u8;32], u32> — inverted index for O(1) hash → height
//!     lookup. Useful when verify_tx_proof lands; tx proofs reference the
//!     containing block by hash, not height.

use crate::header::BtcHeader;
use cosmwasm_std::Addr;
use cw_storage_plus::{Item, Map};

pub const HEADERS:        Map<u32, BtcHeader> = Map::new("headers");
pub const TIP_HEIGHT:     Item<u32>           = Item::new("tip_height");
pub const GENESIS_HEIGHT: Item<u32>           = Item::new("genesis_height");

/// Difficulty state activated by the post-incident consensus migration. The
/// epoch start header is stored in HEADERS; these values let each appended
/// header enforce Bitcoin's exact nBits schedule without trusting the relayer.
pub const CONSENSUS_HARDENED: Item<bool> = Item::new("consensus_hardened");
pub const CURRENT_BITS: Item<u32> = Item::new("current_bits");
pub const EPOCH_START_HEIGHT: Item<u32> = Item::new("epoch_start_height");
pub const EPOCH_START_TIME: Item<u32> = Item::new("epoch_start_time");

/// Who may call `submit_headers`. Must be set at instantiate (and may be
/// updated via migrate). Missing submitter is fail-closed: nobody may extend
/// the chain until an admin migrate sets one. The pre-2026-08-01 permissionless
/// behaviour is deliberately gone — that is how 39 forged headers landed.
///
/// This is one defence layer, not a substitute for consensus validation. On 2026-08-01 an
/// attacker forged 39 headers because anyone could submit. A difficulty floor
/// alone is insufficient: `bits` may legally declare Bitcoin's *genesis*
/// difficulty (0x1d00ffff), which is ~2^32 hashes — seconds of GPU work. Only
/// restricting WHO may submit reduces exposure; exact retarget validation now
/// prevents that submitter from lowering difficulty if its key is compromised.
pub const SUBMITTER: Item<Addr> = Item::new("submitter");

/// Admin allowed to change `SUBMITTER` via migrate.
pub const OWNER: Item<Addr> = Item::new("owner");
