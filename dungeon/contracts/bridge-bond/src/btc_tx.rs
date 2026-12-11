//! Minimal Bitcoin transaction parser for the Level-3 fraud proof.
//!
//! Self-contained copy of `wbtc-mint`'s parser (we can't depend on wbtc-mint —
//! its entry points aren't feature-gated). Just enough to:
//!   1. Compute the canonical `txid` (= dsha256 of the LEGACY serialization,
//!      witness stripped) to match an SPV merkle proof.
//!   2. Walk INPUTS to get each prevout (txid + vout) — proves what a custody
//!      spend consumed.
//!   3. Walk OUTPUTS (value + script_pubkey) — proves a prevout pays custody.
//!
//! txid is ALWAYS computed from the legacy (non-witness) serialization.

use crate::error::ContractError;
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, PartialEq)]
pub struct ParsedTx {
    /// dsha256(legacy_serialization), INTERNAL byte order — same orientation as
    /// an input's `prev_txid` field, so a prevout tx's `txid` compares directly.
    pub txid: [u8; 32],
    pub inputs: Vec<TxInput>,
    pub outputs: Vec<TxOutput>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TxInput {
    pub prev_txid: [u8; 32],
    pub prev_vout: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TxOutput {
    pub value_sat: u64,
    pub script_pubkey: Vec<u8>,
}

pub fn parse_tx(raw: &[u8]) -> Result<ParsedTx, ContractError> {
    if raw.len() < 10 {
        return Err(ContractError::InvalidTx { reason: "tx too short".into() });
    }
    let mut p = Parser::new(raw);
    let _version = p.take(4)?;

    let is_segwit = p.peek(2).map(|b| b == [0x00, 0x01]).unwrap_or(false);
    if is_segwit {
        p.take(2)?;
    }

    let n_inputs = p.read_varint()?;
    if n_inputs == 0 || n_inputs > 10_000 {
        return Err(ContractError::InvalidTx { reason: format!("absurd input count {}", n_inputs) });
    }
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

    let n_outputs = p.read_varint()?;
    if n_outputs == 0 || n_outputs > 10_000 {
        return Err(ContractError::InvalidTx { reason: format!("absurd output count {}", n_outputs) });
    }
    let mut outputs = Vec::with_capacity(n_outputs as usize);
    for _ in 0..n_outputs {
        let value_sat = u64::from_le_bytes(p.take(8)?.try_into().unwrap());
        let script_len = p.read_varint()?;
        if script_len > 10_000 {
            return Err(ContractError::InvalidTx { reason: "output script too long".into() });
        }
        let script = p.take(script_len as usize)?.to_vec();
        outputs.push(TxOutput { value_sat, script_pubkey: script });
    }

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
    let _locktime = p.take(4)?;

    let legacy = if is_segwit { serialize_legacy_from_segwit(raw)? } else { raw.to_vec() };
    // A 64-byte legacy body hashes like a merkle internal node; refuse it.
    if legacy.len() == 64 {
        return Err(ContractError::InvalidTx { reason: "64-byte tx is ambiguous with a merkle internal node".into() });
    }
    let txid = dsha256(&legacy);

    Ok(ParsedTx { txid, inputs, outputs })
}

fn serialize_legacy_from_segwit(raw: &[u8]) -> Result<Vec<u8>, ContractError> {
    let mut p = Parser::new(raw);
    let version = p.take(4)?.to_vec();
    if p.peek(2) != Some([0x00, 0x01]) {
        return Err(ContractError::InvalidTx { reason: "expected segwit marker".into() });
    }
    p.take(2)?;
    let n_inputs = p.read_varint()?;
    let n_inputs_start = p.pos;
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
    for _ in 0..n_inputs {
        let stack_items = p.read_varint()?;
        for _ in 0..stack_items {
            let l = p.read_varint()?;
            p.take(l as usize)?;
        }
    }
    let locktime = p.take(4)?.to_vec();
    let mut out = Vec::with_capacity(raw.len());
    out.extend_from_slice(&version);
    out.extend_from_slice(&raw[6..n_inputs_start]);
    out.extend_from_slice(&raw[n_inputs_start..inputs_end]);
    out.extend_from_slice(&raw[inputs_end..n_outputs_varint_end]);
    out.extend_from_slice(&raw[n_outputs_varint_end..outputs_end]);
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
        if n != 2 || self.pos + 2 > self.bytes.len() { return None; }
        Some([self.bytes[self.pos], self.bytes[self.pos + 1]])
    }
    fn read_varint(&mut self) -> Result<u64, ContractError> {
        let first = self.take(1)?[0];
        match first {
            0xff => Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap())),
            0xfe => Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()) as u64),
            0xfd => Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap()) as u64),
            n => Ok(n as u64),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_inputs_and_outputs() {
        // 1 input (prev=0xbb*32, vout=7), 2 outputs (1000→[0x51], 2000→[0x52,0x53])
        let raw = hex::decode(
            "01000000\
             01\
             bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\
             07000000\
             00\
             ffffffff\
             02\
             e803000000000000\
             0151\
             d007000000000000\
             025253\
             00000000"
        ).unwrap();
        let t = parse_tx(&raw).unwrap();
        assert_eq!(t.inputs.len(), 1);
        assert_eq!(t.inputs[0].prev_txid, [0xbbu8; 32]);
        assert_eq!(t.inputs[0].prev_vout, 7);
        assert_eq!(t.outputs.len(), 2);
        assert_eq!(t.outputs[0].value_sat, 1000);
        assert_eq!(t.outputs[0].script_pubkey, vec![0x51]);
        assert_eq!(t.outputs[1].script_pubkey, vec![0x52, 0x53]);
        assert_eq!(t.txid, dsha256(&raw));
    }
}
