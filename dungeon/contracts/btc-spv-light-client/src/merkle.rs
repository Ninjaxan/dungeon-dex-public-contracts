//! Bitcoin Merkle tree proof verification.
//!
//! The SPV light client stores block headers; the mint contract needs to
//! prove that a SPECIFIC tx (a deposit) was included in a block we accept.
//! Bitcoin's Merkle tree pairs hashes with double-SHA256 — same as the
//! header hash, but applied to (left || right) at each level.
//!
//! Proof shape (kept generic enough for any relayer to construct):
//!   - tx_hash:        32 bytes (natural byte order, NOT display order)
//!   - sibling_hashes: list of 32-byte siblings, level 0 (closest to leaves)
//!                     to level N (just below the root)
//!   - position_bits:  bit i tells whether the running hash at level i is the
//!                     LEFT (0) or RIGHT (1) child when paired with sibling_hashes[i]
//!
//! Verifier walks from leaf to root, hashing each level, and compares the
//! final value with the expected merkle_root from the stored header.

use crate::error::ContractError;
use crate::header::dsha256;

pub const HASH_LEN: usize = 32;

/// Verify that `tx_hash` is included in a Merkle tree with `expected_root`,
/// given a path of `sibling_hashes` and `position_bits` describing left/right
/// at each level.
///
/// Returns Ok(()) if the proof reconstructs `expected_root`, otherwise
/// ContractError::InvalidMerkleProof. Empty proof means single-tx block,
/// in which case `tx_hash` itself must equal `expected_root`.
pub fn verify_merkle_proof(
    tx_hash: &[u8; HASH_LEN],
    sibling_hashes: &[[u8; HASH_LEN]],
    position_bits: u32,
    expected_root: &[u8; HASH_LEN],
) -> Result<(), ContractError> {
    // Bitcoin caps merkle tree depth at log2(max_txs_per_block). 32 levels
    // covers up to 4 billion txs per block, well past any conceivable real
    // block. Reject anything taller as malformed.
    if sibling_hashes.len() > 32 {
        return Err(ContractError::InvalidMerkleProof {});
    }

    let mut current = *tx_hash;
    for (i, sibling) in sibling_hashes.iter().enumerate() {
        let is_right = (position_bits >> i) & 1 == 1;
        let mut buf = [0u8; HASH_LEN * 2];
        if is_right {
            buf[..HASH_LEN].copy_from_slice(sibling);
            buf[HASH_LEN..].copy_from_slice(&current);
        } else {
            buf[..HASH_LEN].copy_from_slice(&current);
            buf[HASH_LEN..].copy_from_slice(sibling);
        }
        current = dsha256(&buf);
    }

    if &current != expected_root {
        return Err(ContractError::InvalidMerkleProof {});
    }
    Ok(())
}

/// Helper: parse a hex-encoded 32-byte hash. Length-validates strictly.
pub fn parse_hash_hex(s: &str) -> Result<[u8; HASH_LEN], ContractError> {
    let bytes = hex::decode(s.trim())
        .map_err(|e| ContractError::Std(cosmwasm_std::StdError::generic_err(format!(
            "hash hex decode failed: {}", e,
        ))))?;
    if bytes.len() != HASH_LEN {
        return Err(ContractError::InvalidMerkleProof {});
    }
    let mut out = [0u8; HASH_LEN];
    out.copy_from_slice(&bytes);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two-tx block: merkle_root = dsha256(tx0 || tx1).
    /// Path for tx0: sibling=tx1, position bit 0 = 0 (tx0 is left).
    #[test]
    fn test_two_tx_left_position() {
        let tx0 = [0xaau8; HASH_LEN];
        let tx1 = [0xbbu8; HASH_LEN];
        let mut concat = [0u8; HASH_LEN * 2];
        concat[..HASH_LEN].copy_from_slice(&tx0);
        concat[HASH_LEN..].copy_from_slice(&tx1);
        let root = dsha256(&concat);
        verify_merkle_proof(&tx0, &[tx1], 0b0, &root).unwrap();
    }

    /// Same block, prove tx1 (the right child).
    #[test]
    fn test_two_tx_right_position() {
        let tx0 = [0xaau8; HASH_LEN];
        let tx1 = [0xbbu8; HASH_LEN];
        let mut concat = [0u8; HASH_LEN * 2];
        concat[..HASH_LEN].copy_from_slice(&tx0);
        concat[HASH_LEN..].copy_from_slice(&tx1);
        let root = dsha256(&concat);
        // tx1 is RIGHT, so bit 0 = 1, sibling is tx0
        verify_merkle_proof(&tx1, &[tx0], 0b1, &root).unwrap();
    }

    /// 4-tx block, prove tx2 (one of the two right-side leaves):
    ///        root
    ///       /    \
    ///     L0      L1
    ///    /  \    /  \
    ///   t0  t1  t2  t3
    ///
    /// Path for tx2: sibling=t3 (level 0), sibling=L0 (level 1)
    /// Position bits: at level 0 t2 is LEFT child of L1 → bit 0 = 0
    ///                at level 1 L1 is RIGHT child of root → bit 1 = 1
    /// → position_bits = 0b10
    #[test]
    fn test_four_tx_proof() {
        let t0 = [0x00u8; HASH_LEN];
        let t1 = [0x11u8; HASH_LEN];
        let t2 = [0x22u8; HASH_LEN];
        let t3 = [0x33u8; HASH_LEN];
        let l0 = pair_hash(&t0, &t1);
        let l1 = pair_hash(&t2, &t3);
        let root = pair_hash(&l0, &l1);
        verify_merkle_proof(&t2, &[t3, l0], 0b10, &root).unwrap();
    }

    /// Tampering the tx_hash must reject.
    #[test]
    fn test_tampered_tx_rejected() {
        let t0 = [0x00u8; HASH_LEN];
        let t1 = [0x11u8; HASH_LEN];
        let root = pair_hash(&t0, &t1);
        let tampered = [0x99u8; HASH_LEN];
        assert!(matches!(
            verify_merkle_proof(&tampered, &[t1], 0, &root),
            Err(ContractError::InvalidMerkleProof {})
        ));
    }

    /// Tampering position bits flips left/right so the reconstructed root
    /// differs and the proof must reject.
    #[test]
    fn test_wrong_position_rejected() {
        let t0 = [0x00u8; HASH_LEN];
        let t1 = [0x11u8; HASH_LEN];
        let root = pair_hash(&t0, &t1);
        // tx0 with position_bits=1 means "tx0 is right child" — but if tx1
        // is left, root = dsha256(tx1 || tx0), not dsha256(tx0 || tx1)
        assert!(matches!(
            verify_merkle_proof(&t0, &[t1], 0b1, &root),
            Err(ContractError::InvalidMerkleProof {})
        ));
    }

    /// Empty proof = single-tx block; tx_hash must equal expected_root.
    #[test]
    fn test_single_tx_block_no_proof() {
        let only = [0x42u8; HASH_LEN];
        verify_merkle_proof(&only, &[], 0, &only).unwrap();
    }

    /// Empty proof + mismatched root = reject.
    #[test]
    fn test_empty_proof_wrong_root_rejected() {
        let only = [0x42u8; HASH_LEN];
        let wrong = [0x00u8; HASH_LEN];
        assert!(matches!(
            verify_merkle_proof(&only, &[], 0, &wrong),
            Err(ContractError::InvalidMerkleProof {})
        ));
    }

    /// Proof too tall (>32 siblings) is malformed; reject without traversal.
    #[test]
    fn test_proof_too_tall_rejected() {
        let tx = [0u8; HASH_LEN];
        let huge: Vec<[u8; HASH_LEN]> = (0..33).map(|_| [0u8; HASH_LEN]).collect();
        assert!(matches!(
            verify_merkle_proof(&tx, &huge, 0, &tx),
            Err(ContractError::InvalidMerkleProof {})
        ));
    }

    fn pair_hash(left: &[u8; HASH_LEN], right: &[u8; HASH_LEN]) -> [u8; HASH_LEN] {
        let mut buf = [0u8; HASH_LEN * 2];
        buf[..HASH_LEN].copy_from_slice(left);
        buf[HASH_LEN..].copy_from_slice(right);
        dsha256(&buf)
    }
}
