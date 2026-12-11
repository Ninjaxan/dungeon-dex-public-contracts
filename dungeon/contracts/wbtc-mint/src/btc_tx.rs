//! Minimal Bitcoin transaction parser — JUST enough to:
//!   1. Compute the canonical `txid` (= dsha256 of the LEGACY-serialized tx,
//!      with witness data stripped) so we can verify against an SPV proof.
//!   2. Walk outputs to find one paying a known script_pubkey, returning
//!      the satoshi value.
//!
//! Why this lives here: the mint contract needs to be able to look at a
//! deposit tx the caller submits and decide "yes, this paid X sats to our
//! federation address" without trusting the caller. The full `bitcoin` crate
//! is too heavy for cosmwasm wasm — we only need legacy serialization and
//! a varint reader.
//!
//! Format references:
//!   - Legacy serialization: BIP 144 pre-segwit
//!     [version u32 LE] [in_count varint] [inputs...] [out_count varint] [outputs...] [locktime u32 LE]
//!   - Segwit serialization: same as legacy but with marker(0x00) + flag(0x01)
//!     after version, and witnesses appended before locktime.
//!   - txid: ALWAYS computed from the legacy serialization (no witness),
//!     so we strip witness bytes before hashing.

use crate::error::ContractError;
use sha2::{Digest, Sha256};

/// Output of tx parsing.
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedTx {
    /// dsha256(legacy_serialization), natural byte order. Match against
    /// the leaf of the SPV merkle proof.
    pub txid: [u8; 32],
    /// Each input's prevout reference (txid + vout). Needed by the Level-3
    /// fraud proof to prove a tx spends a custody output.
    pub inputs: Vec<TxInput>,
    pub outputs: Vec<TxOutput>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TxInput {
    /// The referenced previous-output txid, in INTERNAL byte order — i.e. the
    /// same orientation as `ParsedTx::txid` (dsha256 output), so a prevout tx's
    /// parsed `txid` compares directly to this field with no reversal.
    pub prev_txid: [u8; 32],
    pub prev_vout: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TxOutput {
    pub value_sat: u64,
    /// Raw script_pubkey bytes (length-prefix already consumed).
    pub script_pubkey: Vec<u8>,
}

/// Parse a Bitcoin tx (raw bytes, hex-decoded). Handles both legacy and
/// segwit serializations. Returns the legacy txid and all output details.
pub fn parse_tx(raw: &[u8]) -> Result<ParsedTx, ContractError> {
    if raw.len() < 10 {
        return Err(ContractError::InvalidTx { reason: "tx too short".into() });
    }
    // Refuse exactly-64-byte "transactions". A Bitcoin merkle leaf is
    // dsha256(raw_tx) and an internal node is dsha256(left || right) — 64 bytes.
    // So a 64-byte blob is indistinguishable from an internal node, and an
    // inclusion proof for one proves nothing about a real transaction. Bitcoin
    // Core rejects these for the same reason.
    //
    // Not currently exploitable here (a 64-byte tx leaves 4 bytes for the
    // output script, and the deposit/destination scripts are 34-byte P2WSH), but
    // that is incidental — it would silently become exploitable if the custody
    // script ever got shorter. Make the defence explicit instead of lucky.
    // The guard is applied to the LEGACY serialization that is actually
    // hashed (below), not to the wire bytes: witness data would otherwise pad
    // a 64-byte legacy body past this check.

    let mut p = Parser::new(raw);

    // version (4 bytes LE) — read but not directly used for parsing logic.
    let _version_bytes = p.take(4)?;

    // segwit detection: marker == 0x00 then flag == 0x01
    let is_segwit = p.peek(2).map(|b| b == [0x00, 0x01]).unwrap_or(false);
    if is_segwit {
        p.take(2)?; // consume marker + flag
    }

    // input count (varint)
    let n_inputs = p.read_varint()?;
    if n_inputs == 0 || n_inputs > 10_000 {
        return Err(ContractError::InvalidTx { reason: format!("absurd input count {}", n_inputs) });
    }
    // each input is [prev_hash 32][prev_idx 4][script_len varint][script][sequence 4]
    let mut inputs = Vec::with_capacity(n_inputs as usize);
    for _ in 0..n_inputs {
        let mut prev_txid = [0u8; 32];
        prev_txid.copy_from_slice(p.take(32)?);
        let prev_vout = u32::from_le_bytes(p.take(4)?.try_into().unwrap());
        let script_len = p.read_varint()?;
        if script_len > 10_000 {
            return Err(ContractError::InvalidTx { reason: "input script too long".into() });
        }
        p.take(script_len as usize)?;
        p.take(4)?; // sequence
        inputs.push(TxInput { prev_txid, prev_vout });
    }

    // output count (varint)
    let n_outputs = p.read_varint()?;
    if n_outputs == 0 || n_outputs > 10_000 {
        return Err(ContractError::InvalidTx { reason: format!("absurd output count {}", n_outputs) });
    }
    let mut outputs = Vec::with_capacity(n_outputs as usize);
    for _ in 0..n_outputs {
        let value_bytes = p.take(8)?;
        let value_sat = u64::from_le_bytes(value_bytes.try_into().unwrap());
        let script_len = p.read_varint()?;
        if script_len > 10_000 {
            return Err(ContractError::InvalidTx { reason: "output script too long".into() });
        }
        let script = p.take(script_len as usize)?.to_vec();
        outputs.push(TxOutput { value_sat, script_pubkey: script });
    }

    // For segwit: skip witnesses (one stack per input). We don't validate
    // them; we just need to advance past them so the locktime is correct
    // for the txid recomputation below. (Actually, we use a separate code
    // path to recompute txid: serialize legacy form from scratch.)
    if is_segwit {
        for _ in 0..n_inputs {
            let stack_items = p.read_varint()?;
            for _ in 0..stack_items {
                let item_len = p.read_varint()?;
                if item_len > 100_000 {
                    return Err(ContractError::InvalidTx { reason: "witness item too long".into() });
                }
                p.take(item_len as usize)?;
            }
        }
    }

    // locktime (4 bytes LE)
    let _locktime = p.take(4)?;

    // Compute txid from the LEGACY (non-witness) serialization. For non-
    // segwit txs, that's just dsha256(raw). For segwit we need to strip
    // marker+flag+witnesses and re-serialize.
    let legacy = if is_segwit {
        serialize_legacy_from_segwit(raw)?
    } else {
        raw.to_vec()
    };
    if legacy.len() == 64 {
        return Err(ContractError::InvalidTx {
            reason: "64-byte tx is ambiguous with a merkle internal node".into(),
        });
    }
    let txid = dsha256(&legacy);

    Ok(ParsedTx { txid, inputs, outputs })
}

/// Re-serialize a segwit tx as its legacy form (strip marker, flag, witnesses).
/// Used to compute the canonical txid.
fn serialize_legacy_from_segwit(raw: &[u8]) -> Result<Vec<u8>, ContractError> {
    let mut p = Parser::new(raw);
    let version = p.take(4)?.to_vec();
    // skip marker + flag
    let marker_flag = p.peek(2);
    if marker_flag != Some([0x00, 0x01]) {
        return Err(ContractError::InvalidTx { reason: "expected segwit marker".into() });
    }
    p.take(2)?;

    let n_inputs = p.read_varint()?;
    let n_inputs_start = p.pos;
    // walk inputs to find the end of input section
    for _ in 0..n_inputs {
        p.take(36)?;
        let sl = p.read_varint()?;
        p.take(sl as usize)?;
        p.take(4)?;
    }
    let inputs_end = p.pos;

    let n_outputs = p.read_varint()?;
    let n_outputs_varint_end = p.pos;
    for _ in 0..n_outputs {
        p.take(8)?;
        let sl = p.read_varint()?;
        p.take(sl as usize)?;
    }
    let outputs_end = p.pos;

    // skip witnesses
    for _ in 0..n_inputs {
        let stack_items = p.read_varint()?;
        for _ in 0..stack_items {
            let l = p.read_varint()?;
            p.take(l as usize)?;
        }
    }

    let locktime = p.take(4)?.to_vec();

    // Reassemble: version + n_inputs varint + inputs_bytes + n_outputs varint + outputs_bytes + locktime
    let mut out = Vec::with_capacity(raw.len());
    out.extend_from_slice(&version);
    // n_inputs varint sits between marker_flag and the inputs themselves;
    // copy raw bytes from the right place. The varint is at offset 6 (after
    // version+marker+flag), and runs until n_inputs_start.
    out.extend_from_slice(&raw[6..n_inputs_start]); // n_inputs varint
    out.extend_from_slice(&raw[n_inputs_start..inputs_end]); // input section
    out.extend_from_slice(&raw[inputs_end..n_outputs_varint_end]); // n_outputs varint
    out.extend_from_slice(&raw[n_outputs_varint_end..outputs_end]); // output section
    out.extend_from_slice(&locktime);
    Ok(out)
}

fn dsha256(bytes: &[u8]) -> [u8; 32] {
    let h1 = Sha256::digest(bytes);
    let h2 = Sha256::digest(h1);
    let mut out = [0u8; 32];
    out.copy_from_slice(&h2);
    out
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn new(bytes: &'a [u8]) -> Self { Self { bytes, pos: 0 } }

    fn take(&mut self, n: usize) -> Result<&'a [u8], ContractError> {
        if self.pos + n > self.bytes.len() {
            return Err(ContractError::InvalidTx { reason: "unexpected end of bytes".into() });
        }
        let s = &self.bytes[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }

    fn peek(&self, n: usize) -> Option<[u8; 2]> {
        if n != 2 || self.pos + 2 > self.bytes.len() {
            return None;
        }
        Some([self.bytes[self.pos], self.bytes[self.pos + 1]])
    }

    /// Bitcoin variable-length integer.
    /// 0..0xfc      → 1 byte
    /// 0xfd + u16   → 3 bytes
    /// 0xfe + u32   → 5 bytes
    /// 0xff + u64   → 9 bytes
    fn read_varint(&mut self) -> Result<u64, ContractError> {
        let first = self.take(1)?[0];
        match first {
            0xff => {
                let b = self.take(8)?;
                Ok(u64::from_le_bytes(b.try_into().unwrap()))
            }
            0xfe => {
                let b = self.take(4)?;
                Ok(u32::from_le_bytes(b.try_into().unwrap()) as u64)
            }
            0xfd => {
                let b = self.take(2)?;
                Ok(u16::from_le_bytes(b.try_into().unwrap()) as u64)
            }
            n => Ok(n as u64),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 64-byte blob is byte-identical in shape to a merkle internal node
    /// (left||right), so accepting one as a "transaction" would let an
    /// inclusion proof for an internal node masquerade as a real tx.
    #[test]
    fn rejects_64_byte_tx_ambiguous_with_merkle_node() {
        // A well-formed legacy tx whose serialization is exactly 64 bytes:
        // version(4) + nin(1) + input(41) + nout(1) + value(8) + len(1) + 4-byte script + locktime(4).
        let mut legacy = vec![1, 0, 0, 0, 1];
        legacy.extend_from_slice(&[0x22u8; 36]);
        legacy.push(0);
        legacy.extend_from_slice(&[0xff; 4]);
        legacy.push(1);
        legacy.extend_from_slice(&1000u64.to_le_bytes());
        legacy.extend_from_slice(&[4, 0x51, 0x52, 0x53, 0x54]);
        legacy.extend_from_slice(&[0; 4]);
        assert_eq!(legacy.len(), 64);
        // The same tx with a witness: wire length > 64, but it hashes the
        // same 64-byte legacy body, so it must be refused too.
        let mut segwit = legacy[..4].to_vec();
        segwit.extend_from_slice(&[0x00, 0x01]);
        segwit.extend_from_slice(&legacy[4..60]);
        segwit.extend_from_slice(&[0x01, 0x01, 0xAA]);
        segwit.extend_from_slice(&legacy[60..]);
        for blob in [legacy, segwit] {
            match parse_tx(&blob).unwrap_err() {
                ContractError::InvalidTx { reason } => {
                    assert!(reason.contains("64-byte"), "unexpected reason: {reason}");
                }
                other => panic!("expected InvalidTx, got {other:?}"),
            }
        }
        // 63 and 65 bytes are not ambiguous — they must fail for ordinary
        // parse reasons, not be blanket-rejected by the length guard.
        for n in [63usize, 65] {
            let b = vec![0x11u8; n];
            if let Err(ContractError::InvalidTx { reason }) = parse_tx(&b) {
                assert!(!reason.contains("64-byte"), "len {n} hit the 64-byte guard");
            }
        }
    }

    /// Coinbase tx of Bitcoin block 800,000. Pulled via:
    ///   bitcoin-cli getrawtransaction <txid_of_block_800000_coinbase>
    /// Single input (the prevout-zero coinbase), 4 outputs.
    /// Legacy serialization (non-segwit fields). Expected txid:
    ///   ea54bd1ef0d63bbe83d6f5cd86dee16e7b906a91e3e9d4ad0c2c25c1ce03f02f
    /// (we'll cross-check the actual hash against bitcoind in integration.)
    ///
    /// For this unit test we use a SYNTHETIC minimal tx so the test is
    /// hermetic. Real-block fixtures live in tests/integration_real_tx.rs.
    #[test]
    fn test_parse_minimal_legacy_tx() {
        // version=1, 1 input (zero prev_hash, 0 idx, empty script, seq=0xffffffff),
        // 1 output (value=12345 sat, empty script), locktime=0
        let raw = hex::decode(
            "01000000\
             01\
             0000000000000000000000000000000000000000000000000000000000000000\
             00000000\
             00\
             ffffffff\
             01\
             3930000000000000\
             00\
             00000000"
        ).unwrap();
        let parsed = parse_tx(&raw).unwrap();
        assert_eq!(parsed.outputs.len(), 1);
        assert_eq!(parsed.outputs[0].value_sat, 12345);
        assert_eq!(parsed.outputs[0].script_pubkey.len(), 0);
        // txid is dsha256(raw)
        assert_eq!(parsed.txid, dsha256(&raw));
    }

    #[test]
    fn test_parse_two_outputs() {
        // Same as above but 2 outputs (1000 sat to script [0x51], 2000 sat to script [0x52, 0x53])
        let raw = hex::decode(
            "01000000\
             01\
             0000000000000000000000000000000000000000000000000000000000000000\
             00000000\
             00\
             ffffffff\
             02\
             e803000000000000\
             0151\
             d007000000000000\
             025253\
             00000000"
        ).unwrap();
        let parsed = parse_tx(&raw).unwrap();
        assert_eq!(parsed.outputs.len(), 2);
        assert_eq!(parsed.outputs[0].value_sat, 1000);
        assert_eq!(parsed.outputs[0].script_pubkey, vec![0x51]);
        assert_eq!(parsed.outputs[1].value_sat, 2000);
        assert_eq!(parsed.outputs[1].script_pubkey, vec![0x52, 0x53]);
    }

    #[test]
    fn test_parse_inputs_prevout() {
        // version=1, 1 input (prev_hash=0xaa*32, prev_idx=3, empty script, seq=ffffffff),
        // 1 output (1000 sat, empty script), locktime=0
        let raw = hex::decode(
            "01000000\
             01\
             aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\
             03000000\
             00\
             ffffffff\
             01\
             e803000000000000\
             00\
             00000000"
        ).unwrap();
        let parsed = parse_tx(&raw).unwrap();
        assert_eq!(parsed.inputs.len(), 1);
        assert_eq!(parsed.inputs[0].prev_txid, [0xaau8; 32]);
        assert_eq!(parsed.inputs[0].prev_vout, 3);
        assert_eq!(parsed.outputs.len(), 1);
    }

    #[test]
    fn test_truncated_tx_rejected() {
        let raw = vec![0x01, 0x00, 0x00];
        assert!(matches!(parse_tx(&raw), Err(ContractError::InvalidTx { .. })));
    }

    #[test]
    fn test_varint_boundaries() {
        let mut p = Parser::new(&[0xfc]);
        assert_eq!(p.read_varint().unwrap(), 252);

        let mut p = Parser::new(&[0xfd, 0xfd, 0x00]);
        assert_eq!(p.read_varint().unwrap(), 253);

        let mut p = Parser::new(&[0xfe, 0x00, 0x00, 0x01, 0x00]);
        assert_eq!(p.read_varint().unwrap(), 65536);

        let mut p = Parser::new(&[0xff, 0, 0, 0, 0, 1, 0, 0, 0]);
        assert_eq!(p.read_varint().unwrap(), 4_294_967_296);
    }
}
