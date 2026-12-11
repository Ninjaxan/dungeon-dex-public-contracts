//! Entry points + handler logic for the BTC SPV light client.

use cosmwasm_std::{
    to_json_binary, Binary, Deps, DepsMut, Env, MessageInfo, Response, StdResult, Storage,
};
use cw2::set_contract_version;

use crate::error::ContractError;
use crate::header::{retarget_bits, ParsedHeader, RETARGET_INTERVAL};
use crate::merkle::{parse_hash_hex, verify_merkle_proof, HASH_LEN};
use crate::msg::{
    ChainTipResponse, ExecuteMsg, HeaderResponse, InstantiateMsg, QueryMsg,
    VerifyTxInclusionResponse,
};
use crate::state::{
    CONSENSUS_HARDENED, CURRENT_BITS, EPOCH_START_HEIGHT, EPOCH_START_TIME,
    GENESIS_HEIGHT, HEADERS, OWNER, SUBMITTER, TIP_HEIGHT,
};

const CONTRACT_NAME: &str = "crates.io:btc-spv-light-client";
const CONTRACT_VERSION: &str = env!("CARGO_PKG_VERSION");

pub fn instantiate(
    deps: DepsMut,
    _env: Env,
    _info: MessageInfo,
    msg: InstantiateMsg,
) -> Result<Response, ContractError> {
    set_contract_version(deps.storage, CONTRACT_NAME, CONTRACT_VERSION)?;

    // Parse + verify PoW on the anchor. We intentionally trust the chosen
    // height (no way to derive it from the header bytes), but we DO insist
    // the header itself be a valid PoW solution — no all-zero "fake" anchor.
    let parsed = ParsedHeader::from_hex(&msg.genesis_header.raw_hex)?;
    parsed.verify_pow()?;
    if msg.genesis_height % RETARGET_INTERVAL != 0 {
        return Err(ContractError::GenesisNotRetargetBoundary {
            height: msg.genesis_height,
        });
    }

    HEADERS.save(deps.storage, msg.genesis_height, &msg.genesis_header)?;
    TIP_HEIGHT.save(deps.storage, &msg.genesis_height)?;
    GENESIS_HEIGHT.save(deps.storage, &msg.genesis_height)?;
    CONSENSUS_HARDENED.save(deps.storage, &true)?;
    CURRENT_BITS.save(deps.storage, &parsed.bits)?;
    EPOCH_START_HEIGHT.save(deps.storage, &msg.genesis_height)?;
    EPOCH_START_TIME.save(deps.storage, &parsed.time)?;
    let submitter = deps.api.addr_validate(&msg.submitter)?;
    SUBMITTER.save(deps.storage, &submitter)?;
    if let Some(o) = &msg.owner {
        OWNER.save(deps.storage, &deps.api.addr_validate(o)?)?;
    }
    store_prior_headers(deps.storage, msg.genesis_height, &parsed, &msg.prior_headers)?;

    Ok(Response::new()
        .add_attribute("action", "instantiate")
        .add_attribute("genesis_height", msg.genesis_height.to_string())
        .add_attribute("genesis_hash", parsed.block_hash_display())
        .add_attribute("submitter", submitter))
}

pub fn execute(
    deps: DepsMut,
    env: Env,
    info: MessageInfo,
    msg: ExecuteMsg,
) -> Result<Response, ContractError> {
    match msg {
        ExecuteMsg::SubmitHeaders { headers } => exec_submit_headers(deps, env, info, headers),
        ExecuteMsg::Rollback { to_height } => exec_rollback(deps, info, to_height),
    }
}

/// Verify `priors` (oldest first) hash-link into `anchor`, then store them at
/// the heights just below it. Exactly `min(10, anchor_height)` are required.
fn store_prior_headers(
    storage: &mut dyn Storage,
    anchor_height: u32,
    anchor: &ParsedHeader,
    priors: &[crate::header::BtcHeader],
) -> Result<(), ContractError> {
    let need = anchor_height.min(10) as usize;
    if priors.len() != need {
        return Err(ContractError::InvalidPriorHeaders {
            reason: format!("expected {need}, got {}", priors.len()),
        });
    }
    let mut next = *anchor;
    for (i, h) in priors.iter().enumerate().rev() {
        let p = ParsedHeader::from_hex(&h.raw_hex)?;
        if p.block_hash != next.prev_hash {
            return Err(ContractError::InvalidPriorHeaders {
                reason: format!("header {i} does not link to its successor"),
            });
        }
        next = p;
    }
    for (i, h) in priors.iter().enumerate() {
        HEADERS.save(storage, anchor_height - need as u32 + i as u32, h)?;
    }
    Ok(())
}

/// Authenticated rollback (audit F-d52cbce114). A single orphaned header used
/// to pin the client forever; the owner can now drop it and let the relayer
/// replay the best chain through the normal consensus checks.
/// ponytail: no on-chain fork choice; add cumulative-work branches if manual
/// rollbacks become frequent.
fn exec_rollback(deps: DepsMut, info: MessageInfo, to_height: u32) -> Result<Response, ContractError> {
    let owner = OWNER.may_load(deps.storage)?.ok_or(ContractError::Unauthorized {})?;
    if info.sender != owner {
        return Err(ContractError::Unauthorized {});
    }
    let tip = TIP_HEIGHT.load(deps.storage)?;
    let min = GENESIS_HEIGHT
        .load(deps.storage)?
        .max(EPOCH_START_HEIGHT.load(deps.storage)?);
    if to_height < min || to_height >= tip {
        return Err(ContractError::InvalidRollback { to_height, min, tip });
    }
    for h in (to_height + 1)..=tip {
        HEADERS.remove(deps.storage, h);
    }
    TIP_HEIGHT.save(deps.storage, &to_height)?;
    Ok(Response::new()
        .add_attribute("action", "rollback")
        .add_attribute("from_height", tip.to_string())
        .add_attribute("to_height", to_height.to_string()))
}

/// Append `headers` to the chain. Each must (a) parse as a valid 80-byte
/// header, (b) have prev_hash == the current tip's block_hash, (c) satisfy
/// PoW for its declared `bits`. The whole batch is one transaction — if any
/// header fails, no state changes.
fn exec_submit_headers(
    deps: DepsMut,
    env: Env,
    info: MessageInfo,
    headers: Vec<crate::header::BtcHeader>,
) -> Result<Response, ContractError> {
    // (0) AUTHORISATION — the load-bearing check. See state::SUBMITTER.
    // Fails CLOSED: missing submitter rejects everyone; a set submitter locks
    // the chain to that address no matter how much proof-of-work others bring.
    let allowed = SUBMITTER
        .may_load(deps.storage)?
        .ok_or(ContractError::SubmitterRequired {})?;
    if info.sender != allowed {
        return Err(ContractError::NotSubmitter {
            expected: allowed.to_string(),
            got: info.sender.to_string(),
        });
    }

    if headers.is_empty() {
        return Err(ContractError::EmptyHeaderBatch {});
    }
    if !CONSENSUS_HARDENED.may_load(deps.storage)?.unwrap_or(false) {
        return Err(ContractError::ConsensusHardeningRequired {});
    }

    let mut tip_height = TIP_HEIGHT.load(deps.storage)?;
    let tip_header = HEADERS.load(deps.storage, tip_height)?;
    let mut tip_parsed = ParsedHeader::from_hex(&tip_header.raw_hex)?;
    let mut current_bits = CURRENT_BITS.load(deps.storage)?;
    let mut epoch_start_height = EPOCH_START_HEIGHT.load(deps.storage)?;
    let mut epoch_start_time = EPOCH_START_TIME.load(deps.storage)?;

    let starting_tip = tip_height;

    for header in &headers {
        let parsed = ParsedHeader::from_hex(&header.raw_hex)?;
        let next_height = tip_height.checked_add(1).ok_or_else(|| {
            ContractError::Std(cosmwasm_std::StdError::generic_err("height overflow"))
        })?;

        // (b) chain linkage: prev_hash must match the previous header's hash
        if parsed.prev_hash != tip_parsed.block_hash {
            return Err(ContractError::PrevHashMismatch {
                expected: hex::encode(tip_parsed.block_hash),
                got: hex::encode(parsed.prev_hash),
            });
        }

        // (c) exact Bitcoin difficulty schedule. The relayer cannot choose an
        // easier target, even if its submitter key is compromised.
        let expected_bits = if next_height % RETARGET_INTERVAL == 0 {
            if next_height != epoch_start_height.saturating_add(RETARGET_INTERVAL) {
                return Err(ContractError::RetargetCheckpointUnavailable {
                    epoch_start: epoch_start_height,
                    genesis: GENESIS_HEIGHT.load(deps.storage)?,
                });
            }
            retarget_bits(current_bits, epoch_start_time, tip_parsed.time)?
        } else {
            current_bits
        };
        if parsed.bits != expected_bits {
            return Err(ContractError::UnexpectedDifficulty {
                height: next_height,
                expected: expected_bits,
                got: parsed.bits,
            });
        }

        // Bitcoin consensus requires time > median of the previous 11 blocks.
        let median = median_time_past(deps.storage, tip_height)?;
        if parsed.time <= median {
            return Err(ContractError::InvalidMedianTimePast {
                height: next_height,
                time: parsed.time,
                median,
            });
        }
        let chain_time = env.block.time.seconds();
        if u64::from(parsed.time) > chain_time.saturating_add(2 * 60 * 60) {
            return Err(ContractError::HeaderTooFarInFuture {
                height: next_height,
                time: parsed.time,
                chain_time,
            });
        }

        // (d) proof-of-work against the consensus-required target.
        parsed.verify_pow()?;

        tip_height = next_height;
        HEADERS.save(deps.storage, tip_height, header)?;
        if tip_height % RETARGET_INTERVAL == 0 {
            current_bits = parsed.bits;
            epoch_start_height = tip_height;
            epoch_start_time = parsed.time;
        }
        tip_parsed = parsed;
    }

    TIP_HEIGHT.save(deps.storage, &tip_height)?;
    CURRENT_BITS.save(deps.storage, &current_bits)?;
    EPOCH_START_HEIGHT.save(deps.storage, &epoch_start_height)?;
    EPOCH_START_TIME.save(deps.storage, &epoch_start_time)?;

    Ok(Response::new()
        .add_attribute("action", "submit_headers")
        .add_attribute("count", headers.len().to_string())
        .add_attribute("from_height", (starting_tip + 1).to_string())
        .add_attribute("to_height", tip_height.to_string())
        .add_attribute("new_tip_hash", tip_parsed.block_hash_display()))
}

fn median_time_past(storage: &dyn Storage, tip_height: u32) -> Result<u32, ContractError> {
    // The full 11-block window, including the authenticated pre-anchor headers
    // stored at instantiate / checkpoint (audit F-644b87afac). Only legacy
    // deployments without them fall back to the shorter stored suffix.
    let genesis = GENESIS_HEIGHT.load(storage)?;
    let start = tip_height.saturating_sub(10);
    let mut times = Vec::with_capacity(11);
    for height in start..=tip_height {
        match HEADERS.may_load(storage, height)? {
            Some(header) => times.push(ParsedHeader::from_hex(&header.raw_hex)?.time),
            None if height < genesis => continue,
            None => return Err(ContractError::NoChain {}),
        }
    }
    times.sort_unstable();
    Ok(times[times.len() / 2])
}

/// Excise forged headers and reset the tip. See `MigrateMsg::rewind_to`.
pub fn migrate(deps: DepsMut, msg: crate::msg::MigrateMsg) -> Result<Response, ContractError> {
    set_contract_version(deps.storage, CONTRACT_NAME, CONTRACT_VERSION)?;

    if let Some(o) = msg.owner {
        OWNER.save(deps.storage, &deps.api.addr_validate(&o)?)?;
    }
    if let Some(s) = msg.submitter {
        SUBMITTER.save(deps.storage, &deps.api.addr_validate(&s)?)?;
    }

    // Retained headers may have been authored by the legacy permissionless
    // submitter, so their difficulty bits prove nothing (audit F-5a84703c3c).
    // Hardening is only (re)activated from an independently trusted checkpoint:
    // everything above it is dropped and must be replayed through the full
    // SubmitHeaders checks (linkage, exact retargets, MTP, PoW).
    let hardened = CONSENSUS_HARDENED.may_load(deps.storage)?.unwrap_or(false);
    let Some(cp) = msg.trusted_checkpoint else {
        if msg.rewind_to.is_some() || !hardened {
            return Err(ContractError::TrustedCheckpointRequired {});
        }
        return Ok(Response::new()
            .add_attribute("action", "migrate")
            .add_attribute("consensus_hardened", "true"));
    };
    if msg.rewind_to.is_some_and(|r| r != cp.height) {
        return Err(ContractError::CheckpointMismatch {
            reason: "rewind_to must equal the checkpoint height".into(),
        });
    }
    let tip = TIP_HEIGHT.load(deps.storage)?;
    let genesis = GENESIS_HEIGHT.load(deps.storage)?;
    if cp.height % RETARGET_INTERVAL != 0 {
        return Err(ContractError::GenesisNotRetargetBoundary { height: cp.height });
    }
    if cp.height < genesis {
        return Err(ContractError::HeightBelowGenesis { height: cp.height, genesis });
    }
    if cp.height > tip {
        return Err(ContractError::HeightAboveTip { height: cp.height, tip });
    }
    let epoch_header = ParsedHeader::from_hex(&HEADERS.load(deps.storage, cp.height)?.raw_hex)?;
    if !epoch_header
        .block_hash_display()
        .eq_ignore_ascii_case(cp.block_hash_display.trim())
    {
        return Err(ContractError::CheckpointMismatch {
            reason: format!("stored header at {} is {}", cp.height, epoch_header.block_hash_display()),
        });
    }
    epoch_header.verify_pow()?;
    store_prior_headers(deps.storage, cp.height, &epoch_header, &cp.prior_headers)?;
    let mut removed = 0u32;
    for h in (cp.height + 1)..=tip {
        HEADERS.remove(deps.storage, h);
        removed += 1;
    }
    let epoch_start = cp.height;
    let current_bits = epoch_header.bits;
    TIP_HEIGHT.save(deps.storage, &epoch_start)?;
    CONSENSUS_HARDENED.save(deps.storage, &true)?;
    CURRENT_BITS.save(deps.storage, &current_bits)?;
    EPOCH_START_HEIGHT.save(deps.storage, &epoch_start)?;
    EPOCH_START_TIME.save(deps.storage, &epoch_header.time)?;

    Ok(Response::new()
        .add_attribute("action", "migrate")
        .add_attribute("headers_removed", removed.to_string())
        .add_attribute("consensus_hardened", "true")
        .add_attribute("current_bits", format!("{current_bits:#010x}"))
        .add_attribute("epoch_start_height", epoch_start.to_string())
        .add_attribute(
            "submitter",
            SUBMITTER
                .may_load(deps.storage)?
                .map(|a| a.to_string())
                .unwrap_or_else(|| "PERMISSIONLESS".into()),
        ))
}

pub fn query(deps: Deps, _env: Env, msg: QueryMsg) -> StdResult<Binary> {
    match msg {
        QueryMsg::ChainTip {} => to_json_binary(&query_chain_tip(deps)?),
        QueryMsg::HeaderAtHeight { height } => to_json_binary(&query_header_at_height(deps, height)?),
        QueryMsg::VerifyTxInclusion {
            tx_id_hex,
            merkle_proof,
            position_bits,
            block_height,
        } => to_json_binary(&query_verify_tx_inclusion(
            deps, tx_id_hex, merkle_proof, position_bits, block_height,
        )?),
    }
}

fn query_chain_tip(deps: Deps) -> StdResult<ChainTipResponse> {
    let genesis_height = GENESIS_HEIGHT.load(deps.storage)?;
    let tip_height = TIP_HEIGHT.load(deps.storage)?;
    let tip = HEADERS.load(deps.storage, tip_height)?;
    let parsed = ParsedHeader::from_hex(&tip.raw_hex)
        .map_err(|e| cosmwasm_std::StdError::generic_err(e.to_string()))?;
    Ok(ChainTipResponse {
        genesis_height,
        tip_height,
        tip_hash_display: parsed.block_hash_display(),
        consensus_hardened: CONSENSUS_HARDENED.may_load(deps.storage)?.unwrap_or(false),
        current_bits: CURRENT_BITS.may_load(deps.storage)?,
    })
}

fn query_verify_tx_inclusion(
    deps: Deps,
    tx_id_hex: String,
    merkle_proof: Vec<String>,
    position_bits: u32,
    block_height: u32,
) -> StdResult<VerifyTxInclusionResponse> {
    let genesis_height = GENESIS_HEIGHT.load(deps.storage)?;
    let tip_height = TIP_HEIGHT.load(deps.storage)?;
    if block_height < genesis_height {
        return Err(cosmwasm_std::StdError::generic_err(
            ContractError::HeightBelowGenesis { height: block_height, genesis: genesis_height }.to_string(),
        ));
    }
    if block_height > tip_height {
        return Err(cosmwasm_std::StdError::generic_err(
            ContractError::HeightAboveTip { height: block_height, tip: tip_height }.to_string(),
        ));
    }
    let header = HEADERS.load(deps.storage, block_height)?;
    let parsed = ParsedHeader::from_hex(&header.raw_hex)
        .map_err(|e| cosmwasm_std::StdError::generic_err(e.to_string()))?;
    let expected_root = parsed.merkle_root;

    let tx_hash = parse_hash_hex(&tx_id_hex)
        .map_err(|e| cosmwasm_std::StdError::generic_err(e.to_string()))?;

    // Bound the work BEFORE decoding/hashing (audit F-856a673087): same 32
    // level limit as the canonical helper.
    if merkle_proof.len() > 32 {
        return Err(cosmwasm_std::StdError::generic_err(
            ContractError::InvalidMerkleProof {}.to_string(),
        ));
    }
    let siblings: Vec<[u8; HASH_LEN]> = merkle_proof
        .iter()
        .map(|s| parse_hash_hex(s))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| cosmwasm_std::StdError::generic_err(e.to_string()))?;

    // Re-implement the merkle walk inline so we can return the COMPUTED root
    // even on mismatch (helpful for relayer debugging).
    let mut current = tx_hash;
    for (i, sibling) in siblings.iter().enumerate() {
        let is_right = (position_bits >> i) & 1 == 1;
        let mut buf = [0u8; HASH_LEN * 2];
        if is_right {
            buf[..HASH_LEN].copy_from_slice(sibling);
            buf[HASH_LEN..].copy_from_slice(&current);
        } else {
            buf[..HASH_LEN].copy_from_slice(&current);
            buf[HASH_LEN..].copy_from_slice(sibling);
        }
        current = crate::header::dsha256(&buf);
    }
    let valid = current == expected_root;

    // Sanity-call the verify_merkle_proof helper to keep the two code paths
    // in sync (it's the canonical verification logic). If they disagree,
    // something in the file has drifted — fail loud.
    let helper_result = verify_merkle_proof(&tx_hash, &siblings, position_bits, &expected_root);
    debug_assert_eq!(valid, helper_result.is_ok());

    Ok(VerifyTxInclusionResponse {
        valid,
        computed_merkle_root_hex: hex::encode(current),
        expected_merkle_root_hex: hex::encode(expected_root),
    })
}

fn query_header_at_height(deps: Deps, height: u32) -> StdResult<HeaderResponse> {
    let genesis_height = GENESIS_HEIGHT.load(deps.storage)?;
    let tip_height = TIP_HEIGHT.load(deps.storage)?;
    if height < genesis_height {
        return Err(cosmwasm_std::StdError::generic_err(
            ContractError::HeightBelowGenesis { height, genesis: genesis_height }.to_string(),
        ));
    }
    if height > tip_height {
        return Err(cosmwasm_std::StdError::generic_err(
            ContractError::HeightAboveTip { height, tip: tip_height }.to_string(),
        ));
    }
    let header = HEADERS.load(deps.storage, height)?;
    let parsed = ParsedHeader::from_hex(&header.raw_hex)
        .map_err(|e| cosmwasm_std::StdError::generic_err(e.to_string()))?;
    Ok(HeaderResponse {
        height,
        header,
        block_hash_display: parsed.block_hash_display(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::header::BtcHeader;
    use cosmwasm_std::testing::{mock_dependencies, mock_env, mock_info};

    const GENESIS_HEADER_HEX: &str = "0100000000000000000000000000000000000000000000000000000000000000000000003ba3edfd7a7b12b27ac72c3e67768f617fc81bc3888a51323a9fb8aa4b1e5e4a29ab5f49ffff001d1dac2b7c";
    const BLOCK_1_HEADER_HEX: &str = "010000006fe28c0ab6f1b372c1a6a246ae63f74f931e8365e15a089c68d6190000000000982051fd1e4ba744bbbe680e1fee14677ba1a3c3540bf7b1cdb606e857233e0e61bc6649ffff001d01e36299";

    fn real_genesis() -> cosmwasm_std::OwnedDeps<
        cosmwasm_std::MemoryStorage,
        cosmwasm_std::testing::MockApi,
        cosmwasm_std::testing::MockQuerier,
    > {
        let mut deps = mock_dependencies();
        instantiate(
            deps.as_mut(),
            mock_env(),
            mock_info("relayer", &[]),
            InstantiateMsg {
                genesis_header: BtcHeader { raw_hex: GENESIS_HEADER_HEX.into() },
                genesis_height: 0,
                submitter: "relayer".into(),
                prior_headers: vec![],
                owner: None,
            },
        )
        .unwrap();
        deps
    }

    /// Helper: instantiate with a contrived all-easy-difficulty genesis.
    /// Real-block tests live in header.rs; this test only exercises the
    /// chain-extension flow once we have a stub way to make valid headers.
    /// For the MVP integration test, we use real-Bitcoin headers via a fixture
    /// (see tests/integration_real_chain.rs — TODO).

    #[test]
    fn instantiate_rejects_invalid_pow_anchor() {
        // 80 bytes of zero is a syntactically valid header but fails PoW
        // (hash of all zeros is large; bits=0 also rejected by InvalidTarget).
        let mut deps = mock_dependencies();
        let info = mock_info("relayer", &[]);
        let bad = BtcHeader { raw_hex: "00".repeat(80) };
        let msg = InstantiateMsg {
            genesis_header: bad,
            genesis_height: 800_000,
            submitter: "relayer".into(),
            prior_headers: vec![],
            owner: None,
        };
        let res = instantiate(deps.as_mut(), mock_env(), info, msg);
        assert!(res.is_err());
    }

    /// THE load-bearing defence. If this ever goes green-by-passing, anyone can
    /// extend the header chain again — which is how 39 forged headers landed on
    /// 2026-08-01. Note the difficulty floor does NOT save us here: `bits` may
    /// legally declare Bitcoin's genesis difficulty (~2^32 hashes, seconds on a
    /// GPU), so WHO may submit is the real control.
    #[test]
    fn submit_headers_rejects_non_submitter() {
        let mut deps = mock_dependencies();
        SUBMITTER
            .save(deps.as_mut().storage, &cosmwasm_std::Addr::unchecked("relayer"))
            .unwrap();

        let hdr = BtcHeader { raw_hex: "00".repeat(80) };
        let res = execute(
            deps.as_mut(),
            mock_env(),
            mock_info("attacker", &[]),
            ExecuteMsg::SubmitHeaders { headers: vec![hdr] },
        );
        assert!(
            matches!(res, Err(ContractError::NotSubmitter { .. })),
            "a non-submitter must be rejected BEFORE any PoW/linkage check, got {:?}",
            res,
        );
    }

    /// The gate must not lock out the legitimate relayer. It gets past auth and
    /// fails later (on the deliberately-invalid header), which proves auth passed.
    #[test]
    fn submit_headers_allows_the_submitter() {
        let mut deps = mock_dependencies();
        SUBMITTER
            .save(deps.as_mut().storage, &cosmwasm_std::Addr::unchecked("relayer"))
            .unwrap();

        let hdr = BtcHeader { raw_hex: "00".repeat(80) };
        let res = execute(
            deps.as_mut(),
            mock_env(),
            mock_info("relayer", &[]),
            ExecuteMsg::SubmitHeaders { headers: vec![hdr] },
        );
        assert!(
            !matches!(res, Err(ContractError::NotSubmitter { .. })),
            "the configured submitter must get past the auth gate",
        );
    }

    /// Missing SUBMITTER must fail closed — permissionless submit is how the
    /// 2026-08-01 forged-header window opened. New instantiates always set a
    /// submitter; this covers an un-migrated / wiped storage edge case.
    #[test]
    fn no_submitter_set_fails_closed() {
        let mut deps = mock_dependencies();
        let hdr = BtcHeader { raw_hex: "00".repeat(80) };
        let res = execute(
            deps.as_mut(),
            mock_env(),
            mock_info("anyone", &[]),
            ExecuteMsg::SubmitHeaders { headers: vec![hdr] },
        );
        assert!(
            matches!(res, Err(ContractError::SubmitterRequired {})),
            "unset submitter must reject everyone, got {:?}",
            res,
        );
    }

    #[test]
    fn submit_empty_batch_rejected() {
        // Skip instantiate (would need a valid header); test the empty guard
        // by directly calling the inner fn — covered when integration test
        // uses real headers. Placeholder for now.
    }

    #[test]
    fn exact_bits_rule_rejects_relayer_selected_easier_target() {
        let mut deps = real_genesis();
        let mut raw = hex::decode(BLOCK_1_HEADER_HEX).unwrap();
        raw[72..76].copy_from_slice(&0x1d00fffeu32.to_le_bytes());
        let err = execute(
            deps.as_mut(),
            mock_env(),
            mock_info("relayer", &[]),
            ExecuteMsg::SubmitHeaders {
                headers: vec![BtcHeader { raw_hex: hex::encode(raw) }],
            },
        )
        .unwrap_err();
        assert!(matches!(err, ContractError::UnexpectedDifficulty { height: 1, .. }));
    }

    #[test]
    fn median_time_past_rejects_stale_header_time() {
        let mut deps = real_genesis();
        let genesis_time = ParsedHeader::from_hex(GENESIS_HEADER_HEX).unwrap().time;
        let mut raw = hex::decode(BLOCK_1_HEADER_HEX).unwrap();
        raw[68..72].copy_from_slice(&genesis_time.to_le_bytes());
        let err = execute(
            deps.as_mut(),
            mock_env(),
            mock_info("relayer", &[]),
            ExecuteMsg::SubmitHeaders {
                headers: vec![BtcHeader { raw_hex: hex::encode(raw) }],
            },
        )
        .unwrap_err();
        assert!(matches!(err, ContractError::InvalidMedianTimePast { height: 1, .. }));
    }

    #[test]
    fn future_time_rule_uses_chain_time_not_relayer_clock() {
        let mut deps = real_genesis();
        let env = mock_env();
        let future = u32::try_from(env.block.time.seconds() + 2 * 60 * 60 + 1).unwrap();
        let mut raw = hex::decode(BLOCK_1_HEADER_HEX).unwrap();
        raw[68..72].copy_from_slice(&future.to_le_bytes());
        let err = execute(
            deps.as_mut(),
            env,
            mock_info("relayer", &[]),
            ExecuteMsg::SubmitHeaders {
                headers: vec![BtcHeader { raw_hex: hex::encode(raw) }],
            },
        )
        .unwrap_err();
        assert!(matches!(err, ContractError::HeaderTooFarInFuture { height: 1, .. }));
    }

    // ── Audit 2026-12-11 regressions ────────────────────────────────────
    const GENESIS_HASH_DISPLAY: &str =
        "000000000019d6689c085ae165831e934ff763ae46a2a6c172b3f1b60a8ce26f";

    fn submit_block_1(deps: DepsMut) {
        execute(
            deps,
            mock_env(),
            mock_info("relayer", &[]),
            ExecuteMsg::SubmitHeaders {
                headers: vec![BtcHeader { raw_hex: BLOCK_1_HEADER_HEX.into() }],
            },
        )
        .unwrap();
    }

    fn cp(hash: &str) -> Option<crate::msg::TrustedCheckpoint> {
        Some(crate::msg::TrustedCheckpoint {
            height: 0,
            block_hash_display: hash.into(),
            prior_headers: vec![],
        })
    }

    fn mig(cp: Option<crate::msg::TrustedCheckpoint>) -> crate::msg::MigrateMsg {
        crate::msg::MigrateMsg { rewind_to: None, submitter: None, owner: None, trusted_checkpoint: cp }
    }

    #[test]
    fn migration_only_hardens_from_a_trusted_checkpoint() {
        let mut deps = real_genesis();
        submit_block_1(deps.as_mut());
        // Legacy, un-hardened state: retained headers are not trusted.
        CONSENSUS_HARDENED.save(deps.as_mut().storage, &false).unwrap();
        assert_eq!(migrate(deps.as_mut(), mig(None)).unwrap_err(), ContractError::TrustedCheckpointRequired {});
        assert!(matches!(
            migrate(deps.as_mut(), mig(cp(&"00".repeat(32)))).unwrap_err(),
            ContractError::CheckpointMismatch { .. }
        ));
        migrate(deps.as_mut(), mig(cp(GENESIS_HASH_DISPLAY))).unwrap();
        // Rewound to the checkpoint; later headers must be replayed.
        assert_eq!(TIP_HEIGHT.load(deps.as_ref().storage).unwrap(), 0);
        assert!(HEADERS.may_load(deps.as_ref().storage, 1).unwrap().is_none());
        assert!(CONSENSUS_HARDENED.load(deps.as_ref().storage).unwrap());
        submit_block_1(deps.as_mut());
    }

    #[test]
    fn owner_rollback_unpins_an_orphaned_tip() {
        let mut deps = real_genesis();
        OWNER.save(deps.as_mut().storage, &cosmwasm_std::Addr::unchecked("owner")).unwrap();
        submit_block_1(deps.as_mut());
        let rb = |to_height| ExecuteMsg::Rollback { to_height };
        assert_eq!(
            execute(deps.as_mut(), mock_env(), mock_info("relayer", &[]), rb(0)).unwrap_err(),
            ContractError::Unauthorized {}
        );
        execute(deps.as_mut(), mock_env(), mock_info("owner", &[]), rb(0)).unwrap();
        assert_eq!(TIP_HEIGHT.load(deps.as_ref().storage).unwrap(), 0);
        submit_block_1(deps.as_mut()); // replay succeeds
        assert!(matches!(
            execute(deps.as_mut(), mock_env(), mock_info("owner", &[]), rb(1)).unwrap_err(),
            ContractError::InvalidRollback { .. }
        ));
    }

    fn header_with_time(t: u32) -> BtcHeader {
        let mut raw = hex::decode(GENESIS_HEADER_HEX).unwrap();
        raw[68..72].copy_from_slice(&t.to_le_bytes());
        BtcHeader { raw_hex: hex::encode(raw) }
    }

    #[test]
    fn median_time_past_uses_pre_anchor_headers() {
        let mut deps = mock_dependencies();
        GENESIS_HEIGHT.save(deps.as_mut().storage, &10).unwrap();
        for h in 0..10u32 {
            HEADERS.save(deps.as_mut().storage, h, &header_with_time(100 + h)).unwrap();
        }
        HEADERS.save(deps.as_mut().storage, 10, &header_with_time(1000)).unwrap();
        HEADERS.save(deps.as_mut().storage, 11, &header_with_time(500)).unwrap();
        // Truncated at the anchor the "median" would be 1000 and a valid
        // Bitcoin timestamp of 600 would be rejected.
        let m = median_time_past(deps.as_ref().storage, 11).unwrap();
        assert!(m < 600, "median {m}");
    }

    #[test]
    fn prior_headers_must_link_into_the_anchor() {
        let mut deps = mock_dependencies();
        let anchor = ParsedHeader::from_hex(BLOCK_1_HEADER_HEX).unwrap();
        let good = vec![BtcHeader { raw_hex: GENESIS_HEADER_HEX.into() }];
        store_prior_headers(deps.as_mut().storage, 1, &anchor, &good).unwrap();
        assert!(matches!(
            store_prior_headers(deps.as_mut().storage, 1, &anchor, &[header_with_time(7)]),
            Err(ContractError::InvalidPriorHeaders { .. })
        ));
        assert!(matches!(
            store_prior_headers(deps.as_mut().storage, 2016, &anchor, &good),
            Err(ContractError::InvalidPriorHeaders { .. })
        ));
    }

    #[test]
    fn inclusion_query_rejects_deep_proof_before_decoding() {
        let deps = real_genesis();
        let err = query(
            deps.as_ref(),
            mock_env(),
            QueryMsg::VerifyTxInclusion {
                tx_id_hex: "00".repeat(32),
                merkle_proof: vec!["zz".into(); 33],
                position_bits: 0,
                block_height: 0,
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("merkle proof invalid"), "{err}");
    }
}
