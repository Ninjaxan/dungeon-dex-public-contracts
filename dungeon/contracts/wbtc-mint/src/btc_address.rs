//! Minimal Bitcoin address decoder for withdrawal destination binding.
//!
//! This deliberately implements only what the contract needs: turn a valid
//! Base58Check or SegWit address into its canonical scriptPubKey while enforcing
//! the production network. It avoids pulling secp256k1 and the full rust-bitcoin
//! dependency into the CosmWasm binary.

use bech32::{FromBase32, Variant};
use sha2::{Digest, Sha256};

const BASE58_ALPHABET: &[u8; 58] =
    b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";

pub fn script_pubkey_for_address(address: &str, mainnet: bool) -> Result<Vec<u8>, String> {
    let lower = address.to_ascii_lowercase();
    if lower.starts_with("bc1") || lower.starts_with("tb1") || lower.starts_with("bcrt1") {
        decode_segwit(address, mainnet)
    } else {
        decode_base58(address, mainnet)
    }
}

fn decode_segwit(address: &str, mainnet: bool) -> Result<Vec<u8>, String> {
    let (hrp, data, variant) = bech32::decode(address).map_err(|e| e.to_string())?;
    let network_ok = if mainnet {
        hrp == "bc"
    } else {
        matches!(hrp.as_str(), "bc" | "tb" | "bcrt")
    };
    if !network_ok {
        return Err("wrong Bitcoin network".into());
    }
    let (version, encoded_program) = data.split_first().ok_or("missing witness version")?;
    let version = version.to_u8();
    if version > 16 {
        return Err("invalid witness version".into());
    }
    let program = Vec::<u8>::from_base32(encoded_program).map_err(|e| e.to_string())?;
    if !(2..=40).contains(&program.len()) {
        return Err("invalid witness program length".into());
    }
    if version == 0 {
        if variant != Variant::Bech32 || !matches!(program.len(), 20 | 32) {
            return Err("invalid v0 witness address".into());
        }
    } else if variant != Variant::Bech32m {
        return Err("v1+ witness address must use Bech32m".into());
    }

    let mut script = Vec::with_capacity(program.len() + 2);
    script.push(if version == 0 { 0x00 } else { 0x50 + version });
    script.push(program.len() as u8);
    script.extend_from_slice(&program);
    Ok(script)
}

fn decode_base58(address: &str, mainnet: bool) -> Result<Vec<u8>, String> {
    let decoded = base58_decode(address)?;
    if decoded.len() != 25 {
        return Err("invalid Base58Check payload length".into());
    }
    let (payload, checksum) = decoded.split_at(21);
    let expected = double_sha256(payload);
    if checksum != &expected[..4] {
        return Err("invalid Base58Check checksum".into());
    }

    let version = payload[0];
    let hash = &payload[1..];
    let p2pkh = version == 0x00 || (!mainnet && version == 0x6f);
    let p2sh = version == 0x05 || (!mainnet && version == 0xc4);
    if p2pkh {
        let mut script = Vec::with_capacity(25);
        script.extend_from_slice(&[0x76, 0xa9, 0x14]);
        script.extend_from_slice(hash);
        script.extend_from_slice(&[0x88, 0xac]);
        Ok(script)
    } else if p2sh {
        let mut script = Vec::with_capacity(23);
        script.extend_from_slice(&[0xa9, 0x14]);
        script.extend_from_slice(hash);
        script.push(0x87);
        Ok(script)
    } else {
        Err("wrong Bitcoin network or unsupported address version".into())
    }
}

fn base58_decode(value: &str) -> Result<Vec<u8>, String> {
    if value.is_empty() {
        return Err("empty Base58 string".into());
    }
    // Little-endian base-256 accumulator.
    let mut acc = Vec::<u8>::new();
    for byte in value.bytes() {
        let digit = BASE58_ALPHABET
            .iter()
            .position(|candidate| *candidate == byte)
            .ok_or("invalid Base58 character")? as u32;
        let mut carry = digit;
        for limb in &mut acc {
            let value = (*limb as u32) * 58 + carry;
            *limb = value as u8;
            carry = value >> 8;
        }
        while carry > 0 {
            acc.push(carry as u8);
            carry >>= 8;
        }
    }
    for _ in value.bytes().take_while(|byte| *byte == b'1') {
        acc.push(0);
    }
    acc.reverse();
    Ok(acc)
}

fn double_sha256(bytes: &[u8]) -> [u8; 32] {
    let first = Sha256::digest(bytes);
    let second = Sha256::digest(first);
    let mut out = [0u8; 32];
    out.copy_from_slice(&second);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_mainnet_segwit_address_used_by_canary() {
        let script = script_pubkey_for_address(
            "bc1qury83cfr7knvav3hz676u4uvuly9ngtd6khnde",
            true,
        )
        .unwrap();
        assert_eq!(
            hex::encode(script),
            "0014e0c878e123f5a6ceb23716bdae578ce7c859a16d"
        );
    }

    #[test]
    fn decodes_mainnet_p2pkh_and_checks_network() {
        let script = script_pubkey_for_address(
            "1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa",
            true,
        )
        .unwrap();
        assert_eq!(
            hex::encode(script),
            "76a91462e907b15cbf27d5425399ebf6f0fb50ebb88f1888ac"
        );
        assert!(script_pubkey_for_address(
            "mipcBbFg9gMiCh81Kj8tqqdgoZub1ZJRfn",
            true,
        )
        .is_err());
        assert!(script_pubkey_for_address(
            "mipcBbFg9gMiCh81Kj8tqqdgoZub1ZJRfn",
            false,
        )
        .is_ok());
    }

    #[test]
    fn rejects_bad_checksum_and_cross_network_segwit() {
        assert!(script_pubkey_for_address(
            "bc1qury83cfr7knvav3hz676u4uvuly9ngtd6khndx",
            true,
        )
        .is_err());
        assert!(script_pubkey_for_address(
            "BC1QURY83CFR7KNVAV3HZ676U4UVULY9NGTD6KHNDE",
            true,
        )
        .is_ok());
    }
}
