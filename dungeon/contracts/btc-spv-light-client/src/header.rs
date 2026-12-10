//! Bitcoin block header parsing + verification.
//!
//! Layout (80 bytes, all little-endian):
//!   version       u32
//!   prev_hash     [u8; 32]   (natural byte order, NOT display order)
//!   merkle_root   [u8; 32]   (natural byte order)
//!   time          u32
//!   bits          u32        (compact difficulty target encoding)
//!   nonce         u32
//!
//! The block hash = double-SHA256(80-byte header), in natural byte order.
//! Block-explorer "txid"/"block hash" displays are reversed-endian of this.

use crate::error::ContractError;
use primitive_types::U256;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const HEADER_LEN: usize = 80;
pub const RETARGET_INTERVAL: u32 = 2016;
pub const TARGET_TIMESPAN_SECS: u32 = 14 * 24 * 60 * 60;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct BtcHeader {
    /// Raw 80 bytes of the block header, exactly as it appears on-wire.
    /// Stored as hex string to keep msg/JSON ergonomic on the relayer side.
    pub raw_hex: String,
}

/// Parsed header — kept in-memory only during verification, not persisted.
#[derive(Debug, Clone, Copy)]
pub struct ParsedHeader {
    pub version: u32,
    pub prev_hash: [u8; 32],
    pub merkle_root: [u8; 32],
    pub time: u32,
    pub bits: u32,
    pub nonce: u32,
    /// double-SHA256(raw 80 bytes), natural byte order
    pub block_hash: [u8; 32],
}

impl ParsedHeader {
    /// Parse + compute block_hash. Does NOT verify PoW or chain linkage.
    pub fn from_raw(raw: &[u8]) -> Result<Self, ContractError> {
        if raw.len() != HEADER_LEN {
            return Err(ContractError::BadHeaderLength { got: raw.len() });
        }
        let mut prev_hash = [0u8; 32];
        prev_hash.copy_from_slice(&raw[4..36]);
        let mut merkle_root = [0u8; 32];
        merkle_root.copy_from_slice(&raw[36..68]);

        let version = u32::from_le_bytes(raw[0..4].try_into().unwrap());
        let time    = u32::from_le_bytes(raw[68..72].try_into().unwrap());
        let bits    = u32::from_le_bytes(raw[72..76].try_into().unwrap());
        let nonce   = u32::from_le_bytes(raw[76..80].try_into().unwrap());

        Ok(Self {
            version,
            prev_hash,
            merkle_root,
            time,
            bits,
            nonce,
            block_hash: dsha256(raw),
        })
    }

    pub fn from_hex(hex_str: &str) -> Result<Self, ContractError> {
        let raw = hex::decode(hex_str.trim())
            .map_err(|e| ContractError::Std(cosmwasm_std::StdError::generic_err(format!(
                "header hex decode failed: {}", e,
            ))))?;
        Self::from_raw(&raw)
    }

    /// Reverses bytes for "block hash" display order (matches block explorers).
    pub fn block_hash_display(&self) -> String {
        let mut be = self.block_hash;
        be.reverse();
        hex::encode(be)
    }

    /// Compact "bits" → 256-bit target. Returns the target a valid block must be ≤.
    /// Refuses to accept a target of zero or one whose mantissa overflow.
    pub fn target(&self) -> Result<U256, ContractError> {
        compact_to_target(self.bits)
    }

    /// PoW check: dsha256(header_bytes) ≤ target(bits), AND that target is no
    /// easier than Bitcoin mainnet's weakest legal difficulty.
    ///
    /// The second half is not optional. `bits` is attacker-chosen data inside
    /// the 80 bytes being validated, so checking the hash against it alone is
    /// circular: declare regtest difficulty (0x207fffff) and any nonce passes.
    /// That is exactly how ~1 BTC of unbacked wBTC was minted on 2026-08-01.
    pub fn verify_pow(&self) -> Result<(), ContractError> {
        let target = self.target()?;
        if target > max_mainnet_target() {
            return Err(ContractError::InsufficientPow {});
        }
        // block_hash is little-endian wire order; comparison vs target is on the
        // big-endian numeric value, so reverse first.
        let mut be_hash = self.block_hash;
        be_hash.reverse();
        let hash_num = U256::from_big_endian(&be_hash);
        if hash_num > target {
            return Err(ContractError::InsufficientPow {});
        }
        Ok(())
    }

    /// Chain-work increment for this header = floor(2^256 / (target + 1)).
    /// Used for cumulative-work bookkeeping in fork resolution (post-MVP).
    pub fn work(&self) -> Result<U256, ContractError> {
        let target = self.target()?;
        // (~target) / (target + 1) + 1   — same as floor(2^256 / (target+1))
        // computed without overflowing.
        let one = U256::one();
        let plus = target.checked_add(one).unwrap_or(U256::MAX);
        // ~target is U256::MAX - target.
        let neg = U256::MAX - target;
        Ok((neg / plus) + one)
    }
}

/// double-SHA256 of arbitrary bytes (Bitcoin's canonical hash function).
pub fn dsha256(bytes: &[u8]) -> [u8; 32] {
    let h1 = Sha256::digest(bytes);
    let h2 = Sha256::digest(h1);
    let mut out = [0u8; 32];
    out.copy_from_slice(&h2);
    out
}

/// Bitcoin mainnet's easiest legal target, from the genesis difficulty
/// `bits = 0x1d00ffff`. No mainnet header may declare a target above this, so
/// anything larger is a forged/regtest/testnet header, not a real block.
///
pub fn max_mainnet_target() -> U256 {
    // 0x00ffff * 256^(0x1d - 3)
    U256::from(0x00ffffu64) << (8 * (0x1du32 - 3))
}

/// Decode Bitcoin's compact "bits" representation into a 256-bit target.
///
/// Layout: byte 0 = exponent (size), bytes 1-3 = 24-bit mantissa.
/// target = mantissa * 256^(exponent - 3)
/// Refs: https://en.bitcoin.it/wiki/Difficulty
pub fn compact_to_target(bits: u32) -> Result<U256, ContractError> {
    let exponent = (bits >> 24) as u32;
    let mantissa = bits & 0x007fffff;
    if mantissa == 0 {
        return Err(ContractError::InvalidTarget {});
    }
    // negative-bit set (high bit of mantissa byte). Bitcoin disallows it for
    // headers in practice; reject defensively.
    if (bits & 0x00800000) != 0 {
        return Err(ContractError::InvalidTarget {});
    }
    let target = if exponent <= 3 {
        // shift mantissa down by (3 - exponent) bytes
        U256::from(mantissa >> (8 * (3 - exponent)))
    } else {
        // shift mantissa up by (exponent - 3) bytes; cap at U256 width.
        let shift = 8 * (exponent - 3);
        if shift >= 256 {
            return Err(ContractError::InvalidTarget {});
        }
        U256::from(mantissa) << shift
    };
    Ok(target)
}

/// Canonical Bitcoin Core-style compact encoding for a positive target.
pub fn target_to_compact(target: U256) -> Result<u32, ContractError> {
    if target.is_zero() {
        return Err(ContractError::InvalidTarget {});
    }
    let mut size = ((target.bits() + 7) / 8) as u32;
    let mut compact = if size <= 3 {
        target.low_u32() << (8 * (3 - size))
    } else {
        (target >> (8 * (size - 3))).low_u32()
    };
    if (compact & 0x0080_0000) != 0 {
        compact >>= 8;
        size += 1;
    }
    compact &= 0x007f_ffff;
    Ok(compact | (size << 24))
}

/// Bitcoin mainnet's exact 2016-block retarget rule. The observed timespan is
/// clamped to 1/4x..4x the two-week target, and difficulty can never become
/// easier than the mainnet pow limit.
pub fn retarget_bits(
    previous_bits: u32,
    epoch_start_time: u32,
    previous_block_time: u32,
) -> Result<u32, ContractError> {
    let min_timespan = TARGET_TIMESPAN_SECS / 4;
    let max_timespan = TARGET_TIMESPAN_SECS * 4;
    let observed = previous_block_time.saturating_sub(epoch_start_time);
    let timespan = observed.clamp(min_timespan, max_timespan);
    let old_target = compact_to_target(previous_bits)?;
    let mut new_target = old_target * U256::from(timespan);
    new_target /= U256::from(TARGET_TIMESPAN_SECS);
    if new_target > max_mainnet_target() {
        new_target = max_mainnet_target();
    }
    target_to_compact(new_target)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Real Bitcoin mainnet block 800,000 header (Aug 2023). Pulled from
    /// `bitcoin-cli getblockheader <hash> false` on a mainnet node.
    /// Display hash: 00000000000000000002a7c4c1e48d76c5a37902165a270156b7a8d72728a054
    const BLOCK_800000_HEX: &str = "00601d3455bb9fbd966b3ea2dc42d0c22722e4c0c1729fad17210100000000000000000055087fab0c8f3f89f8bcfd4df26c504d81b0a88e04907161838c0c53001af09135edbd64943805175e955e06";
    const BLOCK_800000_HASH_DISPLAY: &str = "00000000000000000002a7c4c1e48d76c5a37902165a270156b7a8d72728a054";

    #[test]
    fn test_compact_to_target_block_800000() {
        // Block 800000 bits = 0x17053894 (exponent=0x17, mantissa=0x053894)
        let bits = 0x17053894;
        let t = compact_to_target(bits).unwrap();
        assert!(t > U256::zero());
    }

    /// REGRESSION — the 2026-08-01 exploit. This is the attacker's real forged
    /// header, height 960547, pulled off dungeon-1. Its `bits` = 0x207fffff
    /// (regtest), so its hash 45b9fdce… has no leading zeros and would satisfy
    /// a self-declared target trivially. It MUST be rejected.
    ///
    /// If this test ever goes green-by-passing, the bridge is mintable from
    /// thin air again. ~1 BTC of unbacked wBTC was minted through this hole.
    const FORGED_960547_HEX: &str = "04000000eb007bdd08e3e86be564ad52985689ce3a32bebe4f520000000000000000000051f760480c33acd3b88f5281ba5f6733f730252c79d706f12948bcac17dbc94f2cc66d6affff7f2002000000";

    /// The last HONEST header before the forgeries (960546, bits 0x17023ad4).
    const HONEST_960546_HEX: &str = "0080a93c2a5f3e91afeb16816a8b8859bc5809053338c4969ada0100000000000000000051f51a05468107c159a3820c7ad86971d634e46c2788c3fe3c9828ddff75170bc7c56d6ad43a0217269c7bb2";

    #[test]
    fn test_forged_regtest_difficulty_header_rejected() {
        let forged = ParsedHeader::from_hex(FORGED_960547_HEX).unwrap();
        assert_eq!(forged.bits, 0x207fffff, "fixture should be the regtest-bits forgery");
        assert!(
            matches!(forged.verify_pow(), Err(ContractError::InsufficientPow {})),
            "forged regtest-difficulty header must be rejected",
        );
    }

    #[test]
    fn test_real_mainnet_header_still_accepted() {
        let honest = ParsedHeader::from_hex(HONEST_960546_HEX).unwrap();
        honest.verify_pow().expect("real mainnet header must still verify");
    }

    #[test]
    fn test_mainnet_floor_matches_genesis_bits() {
        // 0x1d00ffff is Bitcoin's easiest legal difficulty; the floor must equal it.
        assert_eq!(max_mainnet_target(), compact_to_target(0x1d00ffff).unwrap());
    }

    #[test]
    fn test_compact_to_target_zero_mantissa_rejected() {
        assert!(matches!(
            compact_to_target(0x17000000),
            Err(ContractError::InvalidTarget {})
        ));
    }

    #[test]
    fn test_compact_to_target_neg_bit_rejected() {
        // 0x00800000 high bit of mantissa = "negative" flag, refuse.
        assert!(matches!(
            compact_to_target(0x17800000),
            Err(ContractError::InvalidTarget {})
        ));
    }

    #[test]
    fn compact_round_trip_is_canonical_for_real_mainnet_bits() {
        for bits in [0x1d00ffff, 0x17053894, 0x17023ad4] {
            assert_eq!(target_to_compact(compact_to_target(bits).unwrap()).unwrap(), bits);
        }
    }

    #[test]
    fn retarget_clamps_to_quarter_and_four_x_timespan() {
        let prior = 0x1c0ffff0;
        let fast = retarget_bits(prior, 1_000_000, 1_000_001).unwrap();
        let quarter = retarget_bits(
            prior,
            1_000_000,
            1_000_000 + TARGET_TIMESPAN_SECS / 4,
        )
        .unwrap();
        assert_eq!(fast, quarter);

        let slow = retarget_bits(prior, 1_000_000, u32::MAX).unwrap();
        let four_x = retarget_bits(
            prior,
            1_000_000,
            1_000_000 + TARGET_TIMESPAN_SECS * 4,
        )
        .unwrap();
        assert_eq!(slow, four_x);
    }

    #[test]
    fn retarget_matches_mainnet_height_961632() {
        // Independently checked against Bitcoin Core on 2026-08-09:
        // epoch 959616 began at 1785019866, block 961631 at 1786217628,
        // and block 961632 changed bits from 17023ad4 to 1702353d.
        assert_eq!(
            retarget_bits(0x17023ad4, 1_785_019_866, 1_786_217_628).unwrap(),
            0x1702353d,
        );
    }

    #[test]
    fn test_dsha256_known_vector() {
        // dsha256("") = 5df6e0e2761359d30a8275058e299fcc0381534545f55cf43e41983f5d4c9456
        let h = dsha256(b"");
        assert_eq!(
            hex::encode(h),
            "5df6e0e2761359d30a8275058e299fcc0381534545f55cf43e41983f5d4c9456"
        );
    }

    #[test]
    fn test_parse_block_800000_header() {
        let p = ParsedHeader::from_hex(BLOCK_800000_HEX).unwrap();
        assert_eq!(p.bits, 0x17053894, "bits field decoded incorrectly");
        // The display-form block hash must match what bitcoin-cli reports.
        assert_eq!(p.block_hash_display(), BLOCK_800000_HASH_DISPLAY);
    }

    #[test]
    fn test_pow_verifies_block_800000() {
        let p = ParsedHeader::from_hex(BLOCK_800000_HEX).unwrap();
        // The real header from a real Bitcoin block must satisfy PoW. If
        // this fails, our compact_to_target or dsha256 has a bug.
        p.verify_pow().expect("real BTC header must verify PoW");
    }

    #[test]
    fn test_pow_rejects_tampered_nonce() {
        // Flip a single bit in the nonce field (last 4 bytes). Should now
        // fail PoW since the hash changes and almost certainly exceeds target.
        let mut bytes = hex::decode(BLOCK_800000_HEX).unwrap();
        bytes[76] ^= 0x01; // flip lowest bit of nonce
        let p = ParsedHeader::from_raw(&bytes).unwrap();
        assert!(matches!(p.verify_pow(), Err(ContractError::InsufficientPow {})));
    }

    #[test]
    fn test_bad_header_length_rejected() {
        let raw = vec![0u8; 79];
        assert!(matches!(
            ParsedHeader::from_raw(&raw),
            Err(ContractError::BadHeaderLength { got: 79 })
        ));
    }
}
