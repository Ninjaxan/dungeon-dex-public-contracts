//! End-to-end integration tests using cw-multi-test.
//!
//! Spins up an in-memory Cosmos SDK environment, deploys both the BTC SPV
//! light client AND the wBTC mint contract, and runs the full deposit flow
//! against REAL Bitcoin mainnet block 1 data.
//!
//! Why block 1: it's a single-tx block (just Satoshi's coinbase paying his
//! P2PK address). Single-tx block means the merkle_root EQUALS the coinbase
//! txid, so the merkle proof is empty — minimal moving parts. PoW on block 1
//! is real (mined difficulty 1) and our verifier accepts it.
//!
//! What this proves vs. unit tests:
//!   - Unit tests verify each contract in isolation.
//!   - Integration test verifies the WIRING — mint contract correctly calls
//!     the SPV via WasmQuery, parses the response, runs the full mint path
//!     including the cap check, idempotency mark, and bank-mint message.
//!
//! What this does NOT cover:
//!   - The header relayer daemon (off-chain, separate service)
//!   - The actual tokenfactory MsgMint encoding (we use BankMsg placeholder)
//!   - Real-chain BTC reorg handling
//!   - FROST signing for withdrawals

use anyhow::{bail, Result as AnyResult};
use cosmwasm_std::testing::{MockApi, MockStorage};
use cosmwasm_std::{
    Addr, Api, Binary, BlockInfo, Coin, CustomQuery, Empty, Querier, Response, Storage, Uint128,
};
use schemars::JsonSchema;
use std::fmt::Debug;
use cw_multi_test::{
    App, AppResponse, BankKeeper, BankSudo, BasicAppBuilder, Contract, ContractWrapper,
    CosmosRouter, Executor, Module, SudoMsg, WasmKeeper,
};
use serde::de::DeserializeOwned;

use btc_spv_light_client::header::BtcHeader;
use btc_spv_light_client::msg::{
    ExecuteMsg as SpvExecuteMsg, InstantiateMsg as SpvInstantiateMsg,
};
use wbtc_mint::msg::{
    ConfigResponse, ExecuteMsg as MintExecuteMsg, InstantiateMsg as MintInstantiateMsg,
    QueryMsg as MintQueryMsg, StatusResponse,
};
use wbtc_mint::tokenfactory::TokenFactoryMsg;

// ── Real Bitcoin mainnet block 1 fixtures ──
//
// Block 1 hash (display order): 00000000839a8e6886ab5951d76f411475428afc90947ee320161bbf18eb6048
// 80-byte serialized header (verified with bitcoin-cli on a mainnet node):
const BLOCK_1_HEADER_HEX: &str = "010000006fe28c0ab6f1b372c1a6a246ae63f74f931e8365e15a089c68d6190000000000982051fd1e4ba744bbbe680e1fee14677ba1a3c3540bf7b1cdb606e857233e0e61bc6649ffff001d01e36299";
const BITCOIN_GENESIS_HEADER_HEX: &str = "0100000000000000000000000000000000000000000000000000000000000000000000003ba3edfd7a7b12b27ac72c3e67768f617fc81bc3888a51323a9fb8aa4b1e5e4a29ab5f49ffff001d1dac2b7c";

// Block 1's only tx: the coinbase paying 50 BTC to Satoshi's P2PK address.
// Public-domain historical Bitcoin data, verified against block-explorer
// canonical hex (mempool.space, blockstream.info both serve identical bytes).
const BLOCK_1_COINBASE_HEX: &str = "01000000010000000000000000000000000000000000000000000000000000000000000000ffffffff0704ffff001d0104ffffffff0100f2052a0100000043410496b538e853519c726a2c91e61ec11600ae1390813a627c66fb8be7947be63c52da7589379515d4e0a604f8141781e62294721166bf621e73a82cbf2342c858eeac00000000";

// Output script_pubkey of block 1's coinbase (the 67-byte P2PK script paying
// the public key 04 96b538…ee). This is what we set as `deposit_script_hex`
// in the mint contract — it makes Satoshi's coinbase look like a "deposit"
// for testing purposes.
const SATOSHI_BLOCK1_SCRIPT_HEX: &str = "410496b538e853519c726a2c91e61ec11600ae1390813a627c66fb8be7947be63c52da7589379515d4e0a604f8141781e62294721166bf621e73a82cbf2342c858eeac";

// Block 1 coinbase txid (which = merkle_root for a single-tx block).
// Display order on block explorers; we don't need it directly because the
// SPV verifies via the header.merkle_root in natural byte order.
const _BLOCK_1_COINBASE_TXID_DISPLAY: &str = "0e3e2357e806b6cdb1f70b54c3a3a17b6714ee1f0e68bebb44a74b1efd512098";

// 50 BTC in satoshis (block 1 subsidy).
const SATOSHI_50_BTC: u64 = 5_000_000_000;

// ── Custom-message test environment ──
//
// The mint contract now emits `CosmosMsg::Custom(TokenFactoryMsg)`, so the App
// must be parameterized over that custom message and given a handler. This mock
// stands in for dungeon-1's Strangelove tokenfactory: MintTokens actually
// credits the recipient (via BankSudo::Mint) so the burn-after-mint flow has
// real tokens; CreateDenom and BurnTokens are no-ops (their on-chain effects
// don't change anything the contract-state assertions check).

struct TokenFactoryMock;

impl Module for TokenFactoryMock {
    type ExecT = TokenFactoryMsg;
    type QueryT = Empty;
    type SudoT = Empty;

    fn execute<ExecC, QueryC>(
        &self,
        api: &dyn Api,
        storage: &mut dyn Storage,
        router: &dyn CosmosRouter<ExecC = ExecC, QueryC = QueryC>,
        block: &BlockInfo,
        _sender: Addr,
        msg: Self::ExecT,
    ) -> AnyResult<AppResponse>
    where
        ExecC: Debug + Clone + PartialEq + JsonSchema + DeserializeOwned + 'static,
        QueryC: CustomQuery + DeserializeOwned + 'static,
    {
        match msg {
            TokenFactoryMsg::CreateDenom { .. } => Ok(AppResponse::default()),
            TokenFactoryMsg::MintTokens { denom, amount, mint_to_address } => {
                router.sudo(
                    api,
                    storage,
                    block,
                    SudoMsg::Bank(BankSudo::Mint {
                        to_address: mint_to_address,
                        amount: vec![Coin { denom, amount }],
                    }),
                )?;
                Ok(AppResponse::default())
            }
            TokenFactoryMsg::BurnTokens { .. } => Ok(AppResponse::default()),
        }
    }

    fn sudo<ExecC, QueryC>(
        &self,
        _api: &dyn Api,
        _storage: &mut dyn Storage,
        _router: &dyn CosmosRouter<ExecC = ExecC, QueryC = QueryC>,
        _block: &BlockInfo,
        _msg: Self::SudoT,
    ) -> AnyResult<AppResponse>
    where
        ExecC: Debug + Clone + PartialEq + JsonSchema + DeserializeOwned + 'static,
        QueryC: CustomQuery + DeserializeOwned + 'static,
    {
        bail!("TokenFactoryMock: unexpected sudo")
    }

    fn query(
        &self,
        _api: &dyn Api,
        _storage: &dyn Storage,
        _querier: &dyn Querier,
        _block: &BlockInfo,
        _request: Self::QueryT,
    ) -> AnyResult<Binary> {
        bail!("TokenFactoryMock: unexpected query")
    }
}

/// The concrete App type once we install the custom tokenfactory module + a
/// wasm keeper that speaks `TokenFactoryMsg`. Remaining module params default.
type TfApp = App<
    BankKeeper,
    MockApi,
    MockStorage,
    TokenFactoryMock,
    WasmKeeper<TokenFactoryMsg, Empty>,
>;

// ── Contract wrapper boilerplate ──

/// SPV emits only attributes/events (no submessages, no custom messages), so we
/// adapt its `Response<Empty>` into the App's `Response<TokenFactoryMsg>`.
fn adapt_response(r: Response<Empty>) -> Response<TokenFactoryMsg> {
    assert!(r.messages.is_empty(), "SPV unexpectedly emitted submessages");
    let mut out: Response<TokenFactoryMsg> =
        Response::new().add_attributes(r.attributes).add_events(r.events);
    if let Some(data) = r.data {
        out = out.set_data(data);
    }
    out
}

fn spv_contract() -> Box<dyn Contract<TokenFactoryMsg>> {
    Box::new(ContractWrapper::new(
        |deps, env, info, msg: SpvExecuteMsg| {
            btc_spv_light_client::execute(deps, env, info, msg).map(adapt_response)
        },
        |deps, env, info, msg: SpvInstantiateMsg| {
            btc_spv_light_client::instantiate(deps, env, info, msg).map(adapt_response)
        },
        btc_spv_light_client::query,
    ))
}

fn mint_contract() -> Box<dyn Contract<TokenFactoryMsg>> {
    Box::new(ContractWrapper::new(
        wbtc_mint::execute,
        wbtc_mint::instantiate,
        wbtc_mint::query,
    ))
}

// ── Helpers ──

const ADMIN: &str = "lee";
const RECIPIENT: &str = "alice";

fn setup() -> (TfApp, Addr, Addr) {
    // Pre-fund RECIPIENT with the wbtc denom so the burn test has tokens to
    // attach to info.funds even independent of the mint path. cw-multi-test
    // assigns contract addresses sequentially: SPV stores at contract0, mint at
    // contract1 — so the tokenfactory denom is `factory/contract1/wbtc`. (The
    // mint path now ALSO credits the recipient via the TokenFactoryMock.)
    let preminted_denom = "factory/contract1/wbtc".to_string();
    let mut app: TfApp = BasicAppBuilder::<TokenFactoryMsg, Empty>::new_custom()
        .with_custom(TokenFactoryMock)
        .build(|router, _api, storage| {
            router.bank.init_balance(
                storage,
                &Addr::unchecked(RECIPIENT),
                vec![Coin { denom: preminted_denom, amount: Uint128::from(10_000_000_000u128) }],
            ).unwrap();
        });

    // Store + instantiate SPV with block 1 as the genesis anchor.
    let spv_code_id = app.store_code(spv_contract());
    let spv_addr = app.instantiate_contract(
        spv_code_id,
        Addr::unchecked(ADMIN),
        &SpvInstantiateMsg {
            genesis_header: BtcHeader { raw_hex: BITCOIN_GENESIS_HEADER_HEX.into() },
            genesis_height: 0,
            submitter: ADMIN.into(),
            prior_headers: vec![],
            owner: None,
        },
        &[],
        "btc-spv",
        None,
    ).unwrap();
    app.execute_contract(
        Addr::unchecked(ADMIN),
        spv_addr.clone(),
        &SpvExecuteMsg::SubmitHeaders {
            headers: vec![BtcHeader { raw_hex: BLOCK_1_HEADER_HEX.into() }],
        },
        &[],
    ).unwrap();

    // Store + instantiate mint contract pointing at SPV.
    let mint_code_id = app.store_code(mint_contract());
    let mint_addr = app.instantiate_contract(
        mint_code_id,
        Addr::unchecked(ADMIN),
        &MintInstantiateMsg {
            admin: ADMIN.into(),
            fulfiller: None,
            spv_contract: spv_addr.to_string(),
            deposit_script_hex: SATOSHI_BLOCK1_SCRIPT_HEX.into(),
            // 1 confirmation so block 1 (which IS the tip in our test setup)
            // counts as confirmed. Real mainnet uses 6.
            min_confirmations: 1,
            testnet_mode: true,
            // 100 BTC cap — way over the 50 BTC we're about to "deposit".
            max_bridged_sat: 10_000_000_000,
            max_deposit_sat: Some(10_000_000_000),
            max_mint_per_day_sat: Some(10_000_000_000),
            max_withdrawal_fee_sat: 100_000,
            wbtc_subdenom: "wbtc".into(),
            withdrawal_window_secs: 0,
            guardian: None,
        },
        &[],
        "wbtc-mint",
        None,
    ).unwrap();

    (app, spv_addr, mint_addr)
}

// ── Tests ──

#[test]
fn full_deposit_flow_against_real_block_1() {
    let (mut app, _spv, mint) = setup();

    // Sanity: status before mint shows zero
    let status: StatusResponse = app.wrap()
        .query_wasm_smart(mint.clone(), &MintQueryMsg::Status {}).unwrap();
    assert_eq!(status.total_minted_sat, 0);
    assert_eq!(status.paused, false);
    assert_eq!(status.remaining_capacity_sat, 10_000_000_000);

    // Mint! single-tx block → empty merkle proof, position_bits=0, height=1
    let res = app.execute_contract(
        Addr::unchecked(ADMIN),
        mint.clone(),
        &MintExecuteMsg::MintFromDeposit {
            ticket_id: "integration-ticket".into(),
            raw_tx_hex: BLOCK_1_COINBASE_HEX.into(),
            merkle_proof: vec![],
            position_bits: 0,
            block_height: 1,
            vout: 0,
            amount_sat: SATOSHI_50_BTC,
            recipient: RECIPIENT.into(),
        },
        &[],
    ).expect("mint should succeed for valid block-1 deposit");

    // Confirm the mint message went out (placeholder uses BankMsg::Send).
    let mint_attr_count: usize = res.events.iter()
        .flat_map(|e| &e.attributes)
        .filter(|a| a.key == "action" && a.value == "mint_from_deposit")
        .count();
    assert_eq!(mint_attr_count, 1, "expected exactly one mint_from_deposit event");

    // Status reflects the mint
    let status: StatusResponse = app.wrap()
        .query_wasm_smart(mint.clone(), &MintQueryMsg::Status {}).unwrap();
    assert_eq!(status.total_minted_sat, SATOSHI_50_BTC);
    assert_eq!(status.remaining_capacity_sat, 10_000_000_000 - SATOSHI_50_BTC);
}

#[test]
fn idempotency_blocks_double_mint_of_same_tx() {
    let (mut app, _spv, mint) = setup();

    // First mint: succeeds
    app.execute_contract(
        Addr::unchecked(ADMIN),
        mint.clone(),
        &MintExecuteMsg::MintFromDeposit {
            ticket_id: "integration-ticket".into(),
            raw_tx_hex: BLOCK_1_COINBASE_HEX.into(),
            merkle_proof: vec![],
            position_bits: 0,
            block_height: 1,
            vout: 0,
            amount_sat: SATOSHI_50_BTC,
            recipient: RECIPIENT.into(),
        },
        &[],
    ).unwrap();

    // Second mint with EXACT same tx → idempotency error
    let err = app.execute_contract(
        Addr::unchecked(ADMIN),
        mint.clone(),
        &MintExecuteMsg::MintFromDeposit {
            ticket_id: "integration-ticket".into(),
            raw_tx_hex: BLOCK_1_COINBASE_HEX.into(),
            merkle_proof: vec![],
            position_bits: 0,
            block_height: 1,
            vout: 0,
            amount_sat: SATOSHI_50_BTC,
            recipient: RECIPIENT.into(),
        },
        &[],
    ).unwrap_err();

    assert!(format!("{:?}", err).contains("already processed"),
        "expected TxAlreadyProcessed error, got: {:?}", err);
}

#[test]
fn cap_blocks_mint_over_limit() {
    // Re-setup with cap = 10 BTC (deposit is 50 BTC → must reject)
    let mut app: TfApp = BasicAppBuilder::<TokenFactoryMsg, Empty>::new_custom()
        .with_custom(TokenFactoryMock)
        .build(|router, _api, storage| {
            router.bank.init_balance(storage, &Addr::unchecked(ADMIN), vec![]).unwrap();
        });
    let spv_code_id = app.store_code(spv_contract());
    let spv_addr = app.instantiate_contract(
        spv_code_id,
        Addr::unchecked(ADMIN),
        &SpvInstantiateMsg {
            genesis_header: BtcHeader { raw_hex: BITCOIN_GENESIS_HEADER_HEX.into() },
            genesis_height: 0,
            submitter: ADMIN.into(),
            prior_headers: vec![],
            owner: None,
        },
        &[], "btc-spv", None,
    ).unwrap();
    app.execute_contract(
        Addr::unchecked(ADMIN),
        spv_addr.clone(),
        &SpvExecuteMsg::SubmitHeaders {
            headers: vec![BtcHeader { raw_hex: BLOCK_1_HEADER_HEX.into() }],
        },
        &[],
    ).unwrap();
    let mint_code_id = app.store_code(mint_contract());
    let mint_addr = app.instantiate_contract(
        mint_code_id,
        Addr::unchecked(ADMIN),
        &MintInstantiateMsg {
            admin: ADMIN.into(),
            fulfiller: None,
            spv_contract: spv_addr.to_string(),
            deposit_script_hex: SATOSHI_BLOCK1_SCRIPT_HEX.into(),
            min_confirmations: 1,
            testnet_mode: true,
            // CAP = 10 BTC; deposit attempt is 50 BTC → must fail
            max_bridged_sat: 1_000_000_000,
            max_deposit_sat: Some(1_000_000_000),
            max_mint_per_day_sat: Some(1_000_000_000),
            max_withdrawal_fee_sat: 100_000,
            wbtc_subdenom: "wbtc".into(),
            withdrawal_window_secs: 0,
            guardian: None,
        },
        &[], "wbtc-mint", None,
    ).unwrap();

    let err = app.execute_contract(
        Addr::unchecked(ADMIN),
        mint_addr,
        &MintExecuteMsg::MintFromDeposit {
            ticket_id: "integration-ticket".into(),
            raw_tx_hex: BLOCK_1_COINBASE_HEX.into(),
            merkle_proof: vec![],
            position_bits: 0,
            block_height: 1,
            vout: 0,
            amount_sat: SATOSHI_50_BTC,
            recipient: RECIPIENT.into(),
        },
        &[],
    ).unwrap_err();

    assert!(format!("{:?}", err).to_lowercase().contains("cap"),
        "expected BridgeCapExceeded, got: {:?}", err);
}

#[test]
fn pause_blocks_mint_unpause_unblocks() {
    let (mut app, _spv, mint) = setup();

    // Pause
    app.execute_contract(
        Addr::unchecked(ADMIN),
        mint.clone(),
        &MintExecuteMsg::Pause {},
        &[],
    ).unwrap();

    // Mint blocked
    let err = app.execute_contract(
        Addr::unchecked(ADMIN),
        mint.clone(),
        &MintExecuteMsg::MintFromDeposit {
            ticket_id: "integration-ticket".into(),
            raw_tx_hex: BLOCK_1_COINBASE_HEX.into(),
            merkle_proof: vec![],
            position_bits: 0,
            block_height: 1,
            vout: 0,
            amount_sat: SATOSHI_50_BTC,
            recipient: RECIPIENT.into(),
        },
        &[],
    ).unwrap_err();
    assert!(format!("{:?}", err).to_lowercase().contains("paused"));

    // Unpause
    app.execute_contract(
        Addr::unchecked(ADMIN),
        mint.clone(),
        &MintExecuteMsg::Unpause {},
        &[],
    ).unwrap();

    // Mint succeeds
    app.execute_contract(
        Addr::unchecked(ADMIN),
        mint.clone(),
        &MintExecuteMsg::MintFromDeposit {
            ticket_id: "integration-ticket".into(),
            raw_tx_hex: BLOCK_1_COINBASE_HEX.into(),
            merkle_proof: vec![],
            position_bits: 0,
            block_height: 1,
            vout: 0,
            amount_sat: SATOSHI_50_BTC,
            recipient: RECIPIENT.into(),
        },
        &[],
    ).unwrap();
}

#[test]
fn mint_with_wrong_block_height_fails_spv() {
    let (mut app, _spv, mint) = setup();

    // block_height=2 but we only have height=1 in the SPV chain → query rejects
    let err = app.execute_contract(
        Addr::unchecked(ADMIN),
        mint,
        &MintExecuteMsg::MintFromDeposit {
            ticket_id: "integration-ticket".into(),
            raw_tx_hex: BLOCK_1_COINBASE_HEX.into(),
            merkle_proof: vec![],
            position_bits: 0,
            block_height: 2,
            vout: 0,
            amount_sat: SATOSHI_50_BTC,
            recipient: RECIPIENT.into(),
        },
        &[],
    ).unwrap_err();
    let msg = format!("{:?}", err).to_lowercase();
    assert!(msg.contains("above tip") || msg.contains("height"),
        "expected height-out-of-range error, got: {:?}", err);
}

#[test]
fn mint_with_tampered_tx_fails_spv() {
    let (mut app, _spv, mint) = setup();

    // Modify a single byte in the coinbase hex → txid changes → won't match
    // block 1's merkle_root (which equals the real coinbase txid).
    let mut tampered = BLOCK_1_COINBASE_HEX.to_string();
    let chars: Vec<char> = tampered.chars().collect();
    let mid = chars.len() / 2;
    let new_char = if chars[mid] == 'a' { 'b' } else { 'a' };
    tampered.replace_range(mid..mid+1, &new_char.to_string());

    let err = app.execute_contract(
        Addr::unchecked(ADMIN),
        mint,
        &MintExecuteMsg::MintFromDeposit {
            ticket_id: "integration-ticket".into(),
            raw_tx_hex: tampered,
            merkle_proof: vec![],
            position_bits: 0,
            block_height: 1,
            vout: 0,
            amount_sat: SATOSHI_50_BTC,
            recipient: RECIPIENT.into(),
        },
        &[],
    ).unwrap_err();
    // Either SPV rejects the merkle (computed root != expected) or the parser
    // fails — both are valid security outcomes.
    let msg = format!("{:?}", err).to_lowercase();
    assert!(
        msg.contains("merkle") || msg.contains("invalid") || msg.contains("spv"),
        "expected merkle/spv/invalid error, got: {:?}", err
    );
}

#[test]
fn config_query_exposes_full_denom() {
    let (app, _spv, mint) = setup();
    let cfg: ConfigResponse = app.wrap()
        .query_wasm_smart(mint, &MintQueryMsg::Config {}).unwrap();
    assert!(cfg.wbtc_full_denom.starts_with("factory/"));
    assert!(cfg.wbtc_full_denom.ends_with("/wbtc"));
    assert_eq!(cfg.min_confirmations, 1);
    assert_eq!(cfg.max_bridged_sat, 10_000_000_000);
}

#[test]
fn burn_after_mint_decrements_total() {
    let (mut app, _spv, mint) = setup();

    // Mint 50 BTC first
    app.execute_contract(
        Addr::unchecked(ADMIN),
        mint.clone(),
        &MintExecuteMsg::MintFromDeposit {
            ticket_id: "integration-ticket".into(),
            raw_tx_hex: BLOCK_1_COINBASE_HEX.into(),
            merkle_proof: vec![],
            position_bits: 0,
            block_height: 1,
            vout: 0,
            amount_sat: SATOSHI_50_BTC,
            recipient: RECIPIENT.into(),
        },
        &[],
    ).unwrap();

    // The mint sent BankMsg::Send to recipient, which means the recipient
    // now has the tokenfactory denom in their balance. Burn 10 BTC of it.
    let cfg: ConfigResponse = app.wrap()
        .query_wasm_smart(mint.clone(), &MintQueryMsg::Config {}).unwrap();
    let burn_amount = 1_000_000_000u128;
    app.execute_contract(
        Addr::unchecked(RECIPIENT),
        mint.clone(),
        &MintExecuteMsg::BurnForWithdrawal {
            btc_destination_address: "bc1qury83cfr7knvav3hz676u4uvuly9ngtd6khnde".into(),
            btc_destination_script_hex: "0014e0c878e123f5a6ceb23716bdae578ce7c859a16d".into(),
        },
        &[Coin { denom: cfg.wbtc_full_denom, amount: Uint128::from(burn_amount) }],
    ).unwrap();

    let status: StatusResponse = app.wrap()
        .query_wasm_smart(mint, &MintQueryMsg::Status {}).unwrap();
    assert_eq!(status.total_minted_sat, SATOSHI_50_BTC - burn_amount as u64);
}
