// cw-multi-test integration tests: spin up the router + 2-3 mock pools
// in a simulated chain environment and exercise real multi-hop swaps end
// to end. Validates the reply-chain machinery, slippage enforcement, and
// recipient routing that unit tests in tests.rs can't reach.

use cosmwasm_schema::cw_serde;
use cosmwasm_std::{
    to_json_binary, Addr, BankMsg, Binary, Coin, Deps, DepsMut, Empty, Env, MessageInfo,
    Response, StdError, StdResult, Uint128,
};
use cw_multi_test::{App, AppBuilder, Contract, ContractWrapper, Executor};

use crate::msg::{ExecuteMsg, InstantiateMsg, PoolAssetInfo, PoolExecuteMsg, SwapOperation};

// ── Mock pool ───────────────────────────────────────────────────────────────
//
// A trivial AMM stub: instantiated with a fixed exchange rate. On Swap, it
// accepts funds in `offer_denom` and sends back `funds.amount * rate_num /
// rate_den` of `ask_denom` to the caller. Must be pre-funded with
// `ask_denom` for swaps to work (cw-multi-test treats this like a real
// account balance).
//
// Doesn't model slippage, fees, or liquidity depth — just enough surface
// area to validate the router's reply-chain semantics.

#[cw_serde]
struct MockPoolInstantiateMsg {
    offer_denom: String,
    ask_denom: String,
    rate_num: Uint128,
    rate_den: Uint128,
}

#[cw_serde]
struct MockPoolConfig {
    offer_denom: String,
    ask_denom: String,
    rate_num: Uint128,
    rate_den: Uint128,
}

const MOCK_CONFIG_KEY: &[u8] = b"mock_pool_config";

fn mock_pool_instantiate(
    deps: DepsMut,
    _env: Env,
    _info: MessageInfo,
    msg: MockPoolInstantiateMsg,
) -> StdResult<Response> {
    let cfg = MockPoolConfig {
        offer_denom: msg.offer_denom,
        ask_denom: msg.ask_denom,
        rate_num: msg.rate_num,
        rate_den: msg.rate_den,
    };
    deps.storage.set(MOCK_CONFIG_KEY, &to_json_binary(&cfg)?);
    Ok(Response::default())
}

fn mock_pool_execute(
    deps: DepsMut,
    _env: Env,
    info: MessageInfo,
    msg: PoolExecuteMsg,
) -> StdResult<Response> {
    let cfg_bytes = deps
        .storage
        .get(MOCK_CONFIG_KEY)
        .ok_or_else(|| StdError::not_found("config"))?;
    let cfg: MockPoolConfig = cosmwasm_std::from_json(cfg_bytes)?;

    match msg {
        PoolExecuteMsg::Swap { offer_asset, .. } => {
            // Verify the offer asset matches what we expect
            let offer_denom = match &offer_asset.info {
                PoolAssetInfo::NativeToken { denom } => denom,
                PoolAssetInfo::Token { .. } => {
                    return Err(StdError::generic_err("mock pool only supports native tokens"));
                }
            };
            if offer_denom != &cfg.offer_denom {
                return Err(StdError::generic_err(format!(
                    "mock pool: offer denom mismatch (expected {}, got {})",
                    cfg.offer_denom, offer_denom
                )));
            }
            // Verify funds attached match the declared offer amount
            let attached = info
                .funds
                .iter()
                .find(|c| c.denom == cfg.offer_denom)
                .map(|c| c.amount)
                .unwrap_or_default();
            if attached != offer_asset.amount {
                return Err(StdError::generic_err(format!(
                    "mock pool: attached funds ({attached}) != offer amount ({})",
                    offer_asset.amount
                )));
            }
            // Compute output and send back to caller
            let out = offer_asset
                .amount
                .checked_mul(cfg.rate_num)?
                .checked_div(cfg.rate_den)
                .map_err(|_| StdError::generic_err("rate_den is zero"))?;
            let send = BankMsg::Send {
                to_address: info.sender.to_string(),
                amount: vec![Coin {
                    denom: cfg.ask_denom.clone(),
                    amount: out,
                }],
            };
            Ok(Response::new()
                .add_message(send)
                .add_attribute("action", "mock_swap")
                .add_attribute("offer", attached.to_string())
                .add_attribute("ask", out.to_string()))
        }
    }
}

fn mock_pool_query(_deps: Deps, _env: Env, _msg: Empty) -> StdResult<Binary> {
    to_json_binary(&Empty {})
}

fn mock_pool_contract() -> Box<dyn Contract<Empty>> {
    Box::new(ContractWrapper::new(
        mock_pool_execute,
        mock_pool_instantiate,
        mock_pool_query,
    ))
}

fn router_contract() -> Box<dyn Contract<Empty>> {
    Box::new(
        ContractWrapper::new(
            crate::contract::execute,
            crate::contract::instantiate,
            crate::contract::query,
        )
        .with_reply(crate::contract::reply),
    )
}

// ── Test harness helpers ────────────────────────────────────────────────────

struct Scene {
    app: App,
    router: Addr,
}

const USER: &str = "user";
const TREASURY: &str = "treasury_recipient";

fn build_app(initial_balances: Vec<(&str, Vec<Coin>)>) -> App {
    AppBuilder::new().build(|router, _api, storage| {
        for (addr, balance) in initial_balances {
            router
                .bank
                .init_balance(storage, &Addr::unchecked(addr), balance)
                .unwrap();
        }
    })
}

fn coin(amount: u128, denom: &str) -> Coin {
    Coin {
        denom: denom.to_string(),
        amount: Uint128::new(amount),
    }
}

/// Instantiate the router with default config + a list of mock pools
/// (each is a tuple of (label, offer_denom, ask_denom, rate_num, rate_den)).
/// Returns the scene plus the resolved pool addresses keyed by label.
fn setup(
    user_balance: Vec<Coin>,
    pool_balances: Vec<(&str, Vec<Coin>)>,
    pools: Vec<(&'static str, &'static str, &'static str, u128, u128)>,
) -> (Scene, std::collections::HashMap<&'static str, Addr>) {
    // Pre-seed only the user. Pool balances get added AFTER instantiation
    // so we know the pool addresses.
    let mut app = build_app(vec![(USER, user_balance)]);

    // Store router code + each mock-pool code
    let router_id = app.store_code(router_contract());
    let pool_id = app.store_code(mock_pool_contract());

    // Instantiate router
    let router_addr = app
        .instantiate_contract(
            router_id,
            Addr::unchecked("admin"),
            &InstantiateMsg {
                admin: None,
                max_operations: None,
            },
            &[],
            "router",
            None,
        )
        .unwrap();

    // Instantiate each pool, fund it with its declared liquidity
    let mut pool_addrs = std::collections::HashMap::new();
    for (label, offer, ask, num, den) in pools {
        let addr = app
            .instantiate_contract(
                pool_id,
                Addr::unchecked("admin"),
                &MockPoolInstantiateMsg {
                    offer_denom: offer.to_string(),
                    ask_denom: ask.to_string(),
                    rate_num: Uint128::new(num),
                    rate_den: Uint128::new(den),
                },
                &[],
                label,
                None,
            )
            .unwrap();
        pool_addrs.insert(label, addr);
    }

    // Apply post-instantiation pool balances using a sudo mint
    // (cw-multi-test exposes this via app.sudo with BankSudo::Mint).
    for (label, balance) in pool_balances {
        let addr = pool_addrs.get(label).expect("pool label not found");
        for c in balance {
            app.sudo(cw_multi_test::SudoMsg::Bank(
                cw_multi_test::BankSudo::Mint {
                    to_address: addr.to_string(),
                    amount: vec![c],
                },
            ))
            .unwrap();
        }
    }

    (Scene { app, router: router_addr }, pool_addrs)
}

fn balance_of(app: &App, who: &str, denom: &str) -> u128 {
    app.wrap()
        .query_balance(who, denom)
        .map(|c| c.amount.u128())
        .unwrap_or(0)
}

// ── Tests ───────────────────────────────────────────────────────────────────

#[test]
fn single_hop_happy_path() {
    // 1000 udgn → at 1:2 → 2000 uusdc
    let (mut s, pools) = setup(
        vec![coin(1000, "udgn")],
        vec![("p_dgn_usdc", vec![coin(10_000, "uusdc")])],
        vec![("p_dgn_usdc", "udgn", "uusdc", 2, 1)],
    );
    let pool = pools["p_dgn_usdc"].clone();

    s.app
        .execute_contract(
            Addr::unchecked(USER),
            s.router.clone(),
            &ExecuteMsg::ExecuteSwapOperations {
                operations: vec![SwapOperation {
                    pool_address: pool.to_string(),
                    offer_denom: "udgn".into(),
                    ask_denom: "uusdc".into(),
                }],
                minimum_receive: Some(Uint128::new(2000)),
                to: None,
                max_spread: None,
            },
            &[coin(1000, "udgn")],
        )
        .unwrap();

    assert_eq!(balance_of(&s.app, USER, "uusdc"), 2000);
    assert_eq!(balance_of(&s.app, USER, "udgn"), 0);
    // Router holds nothing after pipeline complete
    assert_eq!(balance_of(&s.app, s.router.as_str(), "uusdc"), 0);
    assert_eq!(balance_of(&s.app, s.router.as_str(), "udgn"), 0);
}

#[test]
fn two_hop_happy_path() {
    // 1000 udgn → at 1:2 → 2000 uusdc → at 20:1 → 100 uatom
    let (mut s, pools) = setup(
        vec![coin(1000, "udgn")],
        vec![
            ("p_dgn_usdc", vec![coin(10_000, "uusdc")]),
            ("p_usdc_atom", vec![coin(1_000, "uatom")]),
        ],
        vec![
            ("p_dgn_usdc", "udgn", "uusdc", 2, 1),
            ("p_usdc_atom", "uusdc", "uatom", 1, 20),
        ],
    );

    s.app
        .execute_contract(
            Addr::unchecked(USER),
            s.router.clone(),
            &ExecuteMsg::ExecuteSwapOperations {
                operations: vec![
                    SwapOperation {
                        pool_address: pools["p_dgn_usdc"].to_string(),
                        offer_denom: "udgn".into(),
                        ask_denom: "uusdc".into(),
                    },
                    SwapOperation {
                        pool_address: pools["p_usdc_atom"].to_string(),
                        offer_denom: "uusdc".into(),
                        ask_denom: "uatom".into(),
                    },
                ],
                minimum_receive: Some(Uint128::new(100)),
                to: None,
                max_spread: None,
            },
            &[coin(1000, "udgn")],
        )
        .unwrap();

    assert_eq!(balance_of(&s.app, USER, "uatom"), 100);
    assert_eq!(balance_of(&s.app, USER, "uusdc"), 0);
    assert_eq!(balance_of(&s.app, USER, "udgn"), 0);
    // Router holds nothing
    assert_eq!(balance_of(&s.app, s.router.as_str(), "uusdc"), 0);
    assert_eq!(balance_of(&s.app, s.router.as_str(), "uatom"), 0);
}

#[test]
fn three_hop_happy_path() {
    // 1000 udgn → 2000 uusdc → 100 uatom → 50 uwbtc
    let (mut s, pools) = setup(
        vec![coin(1000, "udgn")],
        vec![
            ("p1", vec![coin(10_000, "uusdc")]),
            ("p2", vec![coin(1_000, "uatom")]),
            ("p3", vec![coin(1_000, "uwbtc")]),
        ],
        vec![
            ("p1", "udgn", "uusdc", 2, 1),
            ("p2", "uusdc", "uatom", 1, 20),
            ("p3", "uatom", "uwbtc", 1, 2),
        ],
    );
    s.app
        .execute_contract(
            Addr::unchecked(USER),
            s.router.clone(),
            &ExecuteMsg::ExecuteSwapOperations {
                operations: vec![
                    SwapOperation {
                        pool_address: pools["p1"].to_string(),
                        offer_denom: "udgn".into(),
                        ask_denom: "uusdc".into(),
                    },
                    SwapOperation {
                        pool_address: pools["p2"].to_string(),
                        offer_denom: "uusdc".into(),
                        ask_denom: "uatom".into(),
                    },
                    SwapOperation {
                        pool_address: pools["p3"].to_string(),
                        offer_denom: "uatom".into(),
                        ask_denom: "uwbtc".into(),
                    },
                ],
                minimum_receive: None,
                to: None,
                max_spread: None,
            },
            &[coin(1000, "udgn")],
        )
        .unwrap();
    assert_eq!(balance_of(&s.app, USER, "uwbtc"), 50);
}

#[test]
fn minimum_receive_breach_reverts_entire_pipeline() {
    let (mut s, pools) = setup(
        vec![coin(1000, "udgn")],
        vec![("p1", vec![coin(10_000, "uusdc")])],
        vec![("p1", "udgn", "uusdc", 2, 1)],
    );
    let result = s.app.execute_contract(
        Addr::unchecked(USER),
        s.router.clone(),
        &ExecuteMsg::ExecuteSwapOperations {
            operations: vec![SwapOperation {
                pool_address: pools["p1"].to_string(),
                offer_denom: "udgn".into(),
                ask_denom: "uusdc".into(),
            }],
            minimum_receive: Some(Uint128::new(99_999)), // Way more than 2000
            to: None,
            max_spread: None,
        },
        &[coin(1000, "udgn")],
    );
    assert!(result.is_err(), "expected revert, got {:?}", result);
    // User's udgn balance is restored (transactional revert)
    assert_eq!(balance_of(&s.app, USER, "udgn"), 1000);
    assert_eq!(balance_of(&s.app, USER, "uusdc"), 0);
}

#[test]
fn custom_recipient_receives_output() {
    let (mut s, pools) = setup(
        vec![coin(1000, "udgn")],
        vec![("p1", vec![coin(10_000, "uusdc")])],
        vec![("p1", "udgn", "uusdc", 2, 1)],
    );
    s.app
        .execute_contract(
            Addr::unchecked(USER),
            s.router.clone(),
            &ExecuteMsg::ExecuteSwapOperations {
                operations: vec![SwapOperation {
                    pool_address: pools["p1"].to_string(),
                    offer_denom: "udgn".into(),
                    ask_denom: "uusdc".into(),
                }],
                minimum_receive: None,
                to: Some(TREASURY.into()),
                max_spread: None,
            },
            &[coin(1000, "udgn")],
        )
        .unwrap();
    // Output goes to TREASURY, not USER
    assert_eq!(balance_of(&s.app, USER, "uusdc"), 0);
    assert_eq!(balance_of(&s.app, TREASURY, "uusdc"), 2000);
}

#[test]
fn preexisting_router_balance_is_never_swept() {
    // 5000 uusdc is stranded in the router (mistaken transfer / airdrop).
    let (mut s, pools) = setup(
        vec![coin(1000, "udgn")],
        vec![("p_dgn_usdc", vec![coin(10_000, "uusdc")])],
        vec![("p_dgn_usdc", "udgn", "uusdc", 2, 1)],
    );
    s.app
        .sudo(cw_multi_test::SudoMsg::Bank(cw_multi_test::BankSudo::Mint {
            to_address: s.router.to_string(),
            amount: vec![coin(5000, "uusdc")],
        }))
        .unwrap();
    let op = SwapOperation {
        pool_address: pools["p_dgn_usdc"].to_string(),
        offer_denom: "udgn".into(),
        ask_denom: "uusdc".into(),
    };
    // Stray funds cannot subsidize an underperforming swap.
    assert!(s
        .app
        .execute_contract(
            Addr::unchecked(USER),
            s.router.clone(),
            &ExecuteMsg::ExecuteSwapOperations {
                operations: vec![op.clone()],
                minimum_receive: Some(Uint128::new(3000)),
                to: None,
                max_spread: None,
            },
            &[coin(1000, "udgn")],
        )
        .is_err());
    s.app
        .execute_contract(
            Addr::unchecked(USER),
            s.router.clone(),
            &ExecuteMsg::ExecuteSwapOperations {
                operations: vec![op],
                minimum_receive: None,
                to: None,
                max_spread: None,
            },
            &[coin(1000, "udgn")],
        )
        .unwrap();
    assert_eq!(balance_of(&s.app, USER, "uusdc"), 2000);
    assert_eq!(balance_of(&s.app, s.router.as_str(), "uusdc"), 5000);
}
