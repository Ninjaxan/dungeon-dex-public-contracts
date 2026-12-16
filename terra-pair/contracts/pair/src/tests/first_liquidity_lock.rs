//! End-to-end tests (cw-multi-test + cw20-base LP) for the first-provider LP escrow (audit A-3)
//! and the StableSwap imbalance fee (audit A-2 follow-up).

use cosmwasm_std::{coin, to_json_binary, Addr, Coin, Decimal, Uint128};
use cw20::{BalanceResponse, Cw20ExecuteMsg, Cw20QueryMsg};
use cw_multi_test::{App, Executor};

use dungeon_dex_std::fee::Fee;
use dungeon_dex_std::pool_network::asset::{
    Asset, AssetInfo, PairInfo, PairType, MINIMUM_LIQUIDITY_AMOUNT,
};
use dungeon_dex_std::pool_network::pair::{
    Cw20HookMsg, ExecuteMsg, InstantiateMsg, LockedLiquidityResponse, PoolFee, QueryMsg,
};

use crate::error::ContractError;
use crate::state::FIRST_LIQUIDITY_LOCK_SECONDS;
use crate::tests::mock_app::mock_app_with_balance;
use crate::tests::store_code::{store_cw20_token_code, store_pool};

const DENOM_A: &str = "uatom";
const DENOM_B: &str = "udgn";
const BIG: u128 = 1_000_000_000_000_000_000;

fn creator() -> Addr {
    Addr::unchecked("creator")
}
fn alice() -> Addr {
    Addr::unchecked("alice")
}
fn alt() -> Addr {
    Addr::unchecked("alt")
}
fn attacker() -> Addr {
    Addr::unchecked("attacker")
}

fn fees(swap_fee: Decimal, protocol_fee: Decimal) -> PoolFee {
    PoolFee {
        protocol_fee: Fee {
            share: protocol_fee,
        },
        swap_fee: Fee { share: swap_fee },
        burn_fee: Fee {
            share: Decimal::zero(),
        },
    }
}

/// Returns (app, pair address, LP token address)
fn setup(pair_type: PairType, pool_fees: PoolFee, decimals: [u8; 2]) -> (App, Addr, Addr) {
    let balances = [creator(), alice(), alt(), attacker()]
        .into_iter()
        .map(|a| (a, vec![coin(BIG, DENOM_A), coin(BIG, DENOM_B)]))
        .collect();
    let mut app = mock_app_with_balance(balances);

    let pool_id = store_pool(&mut app);
    let token_id = store_cw20_token_code(&mut app);

    let pair = app
        .instantiate_contract(
            pool_id,
            creator(),
            &InstantiateMsg {
                asset_infos: [
                    AssetInfo::NativeToken {
                        denom: DENOM_A.to_string(),
                    },
                    AssetInfo::NativeToken {
                        denom: DENOM_B.to_string(),
                    },
                ],
                token_code_id: token_id,
                asset_decimals: decimals,
                pool_fees,
                fee_collector_addr: creator().to_string(),
                pair_type,
                token_factory_lp: false,
            },
            &[],
            "pair",
            None,
        )
        .unwrap();

    let pair_info: PairInfo = app
        .wrap()
        .query_wasm_smart(&pair, &QueryMsg::Pair {})
        .unwrap();
    let lp = match pair_info.liquidity_token {
        AssetInfo::Token { contract_addr } => Addr::unchecked(contract_addr),
        AssetInfo::NativeToken { .. } => panic!("expected cw20 LP"),
    };

    (app, pair, lp)
}

fn provide(
    app: &mut App,
    pair: &Addr,
    sender: &Addr,
    amount_a: u128,
    amount_b: u128,
    receiver: Option<&Addr>,
) -> anyhow::Result<cw_multi_test::AppResponse> {
    app.execute_contract(
        sender.clone(),
        pair.clone(),
        &ExecuteMsg::ProvideLiquidity {
            assets: [
                Asset {
                    info: AssetInfo::NativeToken {
                        denom: DENOM_A.to_string(),
                    },
                    amount: Uint128::new(amount_a),
                },
                Asset {
                    info: AssetInfo::NativeToken {
                        denom: DENOM_B.to_string(),
                    },
                    amount: Uint128::new(amount_b),
                },
            ],
            slippage_tolerance: None,
            receiver: receiver.map(|r| r.to_string()),
        },
        &[coin(amount_a, DENOM_A), coin(amount_b, DENOM_B)],
    )
}

fn lp_balance(app: &App, lp: &Addr, who: &Addr) -> Uint128 {
    let res: BalanceResponse = app
        .wrap()
        .query_wasm_smart(
            lp,
            &Cw20QueryMsg::Balance {
                address: who.to_string(),
            },
        )
        .unwrap();
    res.balance
}

fn withdraw(
    app: &mut App,
    pair: &Addr,
    lp: &Addr,
    sender: &Addr,
    amount: Uint128,
) -> anyhow::Result<cw_multi_test::AppResponse> {
    app.execute_contract(
        sender.clone(),
        lp.clone(),
        &Cw20ExecuteMsg::Send {
            contract: pair.to_string(),
            amount,
            msg: to_json_binary(&Cw20HookMsg::WithdrawLiquidity {}).unwrap(),
        },
        &[],
    )
}

fn native_balance(app: &App, who: &Addr, denom: &str) -> u128 {
    app.wrap().query_balance(who, denom).unwrap().amount.u128()
}

fn locked(app: &App, pair: &Addr) -> Option<LockedLiquidityResponse> {
    app.wrap()
        .query_wasm_smart(pair, &QueryMsg::LockedLiquidity {})
        .unwrap()
}

fn claim(app: &mut App, pair: &Addr, sender: &Addr) -> anyhow::Result<cw_multi_test::AppResponse> {
    app.execute_contract(
        sender.clone(),
        pair.clone(),
        &ExecuteMsg::ClaimLockedLiquidity {},
        &[],
    )
}

#[test]
fn first_provider_lp_is_escrowed_even_with_other_receiver() {
    let (mut app, pair, lp) = setup(
        PairType::ConstantProduct,
        fees(Decimal::permille(3), Decimal::permille(1)),
        [6, 6],
    );

    assert_eq!(locked(&app, &pair), None);
    // nothing to claim before the first provision
    let err = claim(&mut app, &pair, &alice()).unwrap_err();
    assert_eq!(
        err.downcast::<ContractError>().unwrap(),
        ContractError::NoLockedLiquidity {}
    );

    // the A-3 PoC: first provision with LP minted to another address
    provide(
        &mut app,
        &pair,
        &alice(),
        2_000_000,
        2_000_000,
        Some(&alt()),
    )
    .unwrap();

    let share = Uint128::new(2_000_000) - MINIMUM_LIQUIDITY_AMOUNT;
    // the receiver gets nothing yet, the pair escrows the share (+ the permanent minimum)
    assert_eq!(lp_balance(&app, &lp, &alt()), Uint128::zero());
    assert_eq!(lp_balance(&app, &lp, &alice()), Uint128::zero());
    assert_eq!(
        lp_balance(&app, &lp, &pair),
        share + MINIMUM_LIQUIDITY_AMOUNT
    );

    let start = app.block_info().time;
    let info = locked(&app, &pair).unwrap();
    assert_eq!(
        info,
        LockedLiquidityResponse {
            beneficiary: alt(),
            amount: share,
            unlock_time: start.plus_seconds(FIRST_LIQUIDITY_LOCK_SECONDS),
            claimed: false,
        }
    );

    // neither alt nor alice can withdraw, they hold no LP
    withdraw(&mut app, &pair, &lp, &alt(), share).unwrap_err();
    withdraw(&mut app, &pair, &lp, &alice(), share).unwrap_err();

    // the pair's own LP can't be spent through the Receive hook by someone spoofing the sender:
    // only the LP token contract may call Receive, and it reports the real token sender
    let err = app
        .execute_contract(
            alt(),
            pair.clone(),
            &ExecuteMsg::Receive(cw20::Cw20ReceiveMsg {
                sender: pair.to_string(),
                amount: share,
                msg: to_json_binary(&Cw20HookMsg::WithdrawLiquidity {}).unwrap(),
            }),
            &[],
        )
        .unwrap_err();
    assert_eq!(
        err.downcast::<ContractError>().unwrap(),
        ContractError::Unauthorized {}
    );

    // a second provision is not escrowed
    provide(&mut app, &pair, &creator(), 1_000_000, 1_000_000, None).unwrap();
    assert_eq!(lp_balance(&app, &lp, &creator()), Uint128::new(1_000_000));
    assert_eq!(locked(&app, &pair).unwrap().amount, share);

    // claiming before the unlock time fails
    app.update_block(|b| b.time = b.time.plus_seconds(FIRST_LIQUIDITY_LOCK_SECONDS - 1));
    let err = claim(&mut app, &pair, &attacker()).unwrap_err();
    assert_eq!(
        err.downcast::<ContractError>().unwrap(),
        ContractError::LpStillLocked {
            unlock: start.plus_seconds(FIRST_LIQUIDITY_LOCK_SECONDS)
        }
    );

    // after the unlock anyone can trigger the claim, the LP goes to the beneficiary
    app.update_block(|b| b.time = b.time.plus_seconds(1));
    claim(&mut app, &pair, &attacker()).unwrap();
    assert_eq!(lp_balance(&app, &lp, &alt()), share);
    assert_eq!(lp_balance(&app, &lp, &attacker()), Uint128::zero());
    assert_eq!(lp_balance(&app, &lp, &pair), MINIMUM_LIQUIDITY_AMOUNT);
    assert!(locked(&app, &pair).unwrap().claimed);

    // double claim fails
    let err = claim(&mut app, &pair, &alt()).unwrap_err();
    assert_eq!(
        err.downcast::<ContractError>().unwrap(),
        ContractError::NoLockedLiquidity {}
    );

    // the beneficiary can now withdraw
    let before = native_balance(&app, &alt(), DENOM_A);
    withdraw(&mut app, &pair, &lp, &alt(), share).unwrap();
    assert!(native_balance(&app, &alt(), DENOM_A) > before);
}

#[test]
fn first_provision_minimum_scales_with_decimals() {
    // 0-decimal assets: 1 whole token is enough (the old 1_000_000 floor made this impossible
    // without depositing a million tokens)
    let (mut app, pair, _lp) = setup(
        PairType::ConstantProduct,
        fees(Decimal::permille(3), Decimal::zero()),
        [0, 6],
    );
    let err = provide(&mut app, &pair, &alice(), 0, 1_000_000, None).unwrap_err();
    assert_eq!(
        err.downcast::<ContractError>().unwrap(),
        ContractError::InvalidZeroAmount {}
    );
    // 6-decimal side still needs 1_000_000
    let err = provide(&mut app, &pair, &alice(), 2_000_000, 999_999, None).unwrap_err();
    assert_eq!(
        err.downcast::<ContractError>().unwrap(),
        ContractError::InsufficientInitialLiquidity {
            asset: DENOM_B.to_string(),
            min: Uint128::new(1_000_000),
        }
    );
    // 0-decimal side: 1_000 whole tokens (< the old 1_000_000 floor) are accepted; the share
    // must still exceed MINIMUM_LIQUIDITY_AMOUNT
    provide(&mut app, &pair, &alice(), 1_000, 1_000_000_000, None).unwrap();
    assert!(locked(&app, &pair).is_some());

    // 2-decimal assets need 1 whole token = 100 base units
    let (mut app, pair, _lp) = setup(
        PairType::ConstantProduct,
        fees(Decimal::permille(3), Decimal::zero()),
        [2, 18],
    );
    let err = provide(&mut app, &pair, &alice(), 99, BIG / 1_000, None).unwrap_err();
    assert_eq!(
        err.downcast::<ContractError>().unwrap(),
        ContractError::InsufficientInitialLiquidity {
            asset: DENOM_A.to_string(),
            min: Uint128::new(100),
        }
    );
}

/// Runs, on two identical fresh StableSwap pools (1M/1M tokens, 6 decimals, amp 100):
/// 1. an imbalanced deposit (`deposit_b` of B + 1 unit of A) followed by a proportional
///    withdrawal of the minted LP, and
/// 2. a direct swap of the same net amount of B that route 1 consumed.
///
/// Returns (A gained by route 1, net B spent by route 1, A returned by the direct swap).
fn imbalanced_round_trip_vs_swap(deposit_b: u128, pool_fees: PoolFee) -> (u128, u128, u128) {
    const POOL: u128 = 1_000_000_000_000;
    let pair_type = PairType::StableSwap { amp: 100 };

    let (mut app, pair, lp) = setup(pair_type.clone(), pool_fees.clone(), [6, 6]);
    provide(&mut app, &pair, &creator(), POOL, POOL, None).unwrap();

    let a0 = native_balance(&app, &attacker(), DENOM_A);
    let b0 = native_balance(&app, &attacker(), DENOM_B);
    provide(&mut app, &pair, &attacker(), 1, deposit_b, None).unwrap();
    let minted = lp_balance(&app, &lp, &attacker());
    withdraw(&mut app, &pair, &lp, &attacker(), minted).unwrap();
    let a_gained = native_balance(&app, &attacker(), DENOM_A) - a0;
    let b_spent = b0 - native_balance(&app, &attacker(), DENOM_B);

    let (mut app, pair, _lp) = setup(pair_type, pool_fees, [6, 6]);
    provide(&mut app, &pair, &creator(), POOL, POOL, None).unwrap();
    let a0 = native_balance(&app, &attacker(), DENOM_A);
    app.execute_contract(
        attacker(),
        pair.clone(),
        &ExecuteMsg::Swap {
            offer_asset: Asset {
                info: AssetInfo::NativeToken {
                    denom: DENOM_B.to_string(),
                },
                amount: Uint128::new(b_spent),
            },
            belief_price: None,
            max_spread: Some(Decimal::percent(50)),
            to: None,
        },
        &[Coin::new(b_spent, DENOM_B)],
    )
    .unwrap();
    let a_from_swap = native_balance(&app, &attacker(), DENOM_A) - a0;

    (a_gained, b_spent, a_from_swap)
}

/// Regression for the A-2-style arbitrage with equal decimals: without an imbalance fee, an
/// imbalanced StableSwap deposit + proportional withdrawal is a swap that skips the swap fee
/// (0.4% here), i.e. ~0.4% better than a direct swap. With the Curve-style imbalance fee the
/// round trip is at best on par with a direct swap. The Curve formula (fee/2 on each side's
/// deviation from the ideal balance) is an approximation of the swap fee, and the depositor
/// earns back its own pro-rata share of the fee it just paid, so a residual edge of well under
/// 0.01% of the notional is tolerated (vs 0.4% before the fix).
#[test]
fn stableswap_imbalanced_deposit_withdraw_is_not_cheaper_than_swap() {
    let pool_fees = fees(Decimal::permille(3), Decimal::permille(1));
    for deposit_b in [
        1_000_000_000u128, // 1k tokens
        10_000_000_000,    // 10k tokens
        100_000_000_000,   // 100k tokens
        1_000_000_000_000, // 1M tokens (doubles one side of the pool)
    ] {
        let (a_gained, b_spent, a_from_swap) =
            imbalanced_round_trip_vs_swap(deposit_b, pool_fees.clone());
        // no absolute profit
        assert!(a_gained < b_spent);
        // the round trip must not meaningfully beat the direct swap (the fee-free mint used
        // to beat it by ~0.4% of the notional)
        let edge = a_gained.saturating_sub(a_from_swap);
        assert!(
            edge * 10_000 <= b_spent,
            "deposit {deposit_b}: deposit+withdraw returned {a_gained} A for {b_spent} B, \
             swap returned {a_from_swap}"
        );
    }
}

#[test]
fn stableswap_balanced_deposit_pays_no_imbalance_fee() {
    const POOL: u128 = 1_000_000_000_000;
    let (mut app, pair, lp) = setup(
        PairType::StableSwap { amp: 100 },
        fees(Decimal::permille(3), Decimal::permille(1)),
        [6, 6],
    );
    provide(&mut app, &pair, &creator(), POOL, POOL, None).unwrap();
    let total_before: cw20::TokenInfoResponse = app
        .wrap()
        .query_wasm_smart(&lp, &Cw20QueryMsg::TokenInfo {})
        .unwrap();

    // a 10% proportional deposit mints ~10% of the supply
    provide(&mut app, &pair, &alice(), POOL / 10, POOL / 10, None).unwrap();
    let minted = lp_balance(&app, &lp, &alice()).u128();
    let expected = total_before.total_supply.u128() / 10;
    assert!(
        expected - minted <= 2,
        "minted {minted}, expected ~{expected}"
    );

    // and withdrawing it right away returns ~ the deposit (no value lost to fees)
    let a0 = native_balance(&app, &alice(), DENOM_A);
    let b0 = native_balance(&app, &alice(), DENOM_B);
    withdraw(&mut app, &pair, &lp, &alice(), Uint128::new(minted)).unwrap();
    let a_back = native_balance(&app, &alice(), DENOM_A) - a0;
    let b_back = native_balance(&app, &alice(), DENOM_B) - b0;
    assert!(POOL / 10 - a_back <= 2 && POOL / 10 - b_back <= 2);
}

/// 1.3.9 -> 1.3.10 needs no data migration: the legacy sender-keyed lock keys are ignored and
/// pools that were seeded before the upgrade simply have no escrowed LP.
#[test]
fn migrate_from_1_3_9() {
    use cosmwasm_std::testing::{mock_dependencies, mock_env, mock_info};
    use cosmwasm_std::Timestamp;
    use cw_storage_plus::Item;
    use dungeon_dex_std::pool_network::pair::MigrateMsg;

    use crate::contract::{instantiate, migrate, query};

    let mut deps = mock_dependencies();
    instantiate(
        deps.as_mut(),
        mock_env(),
        mock_info("factory", &[]),
        InstantiateMsg {
            asset_infos: [
                AssetInfo::NativeToken {
                    denom: DENOM_A.to_string(),
                },
                AssetInfo::NativeToken {
                    denom: DENOM_B.to_string(),
                },
            ],
            token_code_id: 1,
            asset_decimals: [6, 6],
            pool_fees: fees(Decimal::permille(3), Decimal::zero()),
            fee_collector_addr: "collector".to_string(),
            pair_type: PairType::ConstantProduct,
            token_factory_lp: false,
        },
    )
    .unwrap();

    // simulate a 1.3.9 pair with the legacy lock state
    cw2::set_contract_version(deps.as_mut().storage, "white_whale-pool", "1.3.9").unwrap();
    Item::<Addr>::new("first_provider")
        .save(deps.as_mut().storage, &Addr::unchecked("alice"))
        .unwrap();
    Item::<Timestamp>::new("first_provider_unlock")
        .save(
            deps.as_mut().storage,
            &mock_env().block.time.plus_seconds(86_400),
        )
        .unwrap();

    migrate(deps.as_mut(), mock_env(), MigrateMsg {}).unwrap();
    assert_eq!(
        cw2::get_contract_version(deps.as_ref().storage)
            .unwrap()
            .version,
        env!("CARGO_PKG_VERSION")
    );

    let res = query(deps.as_ref(), mock_env(), QueryMsg::LockedLiquidity {}).unwrap();
    let locked: Option<LockedLiquidityResponse> = cosmwasm_std::from_json(res).unwrap();
    assert_eq!(locked, None);

    // migrating again to the same version is rejected
    migrate(deps.as_mut(), mock_env(), MigrateMsg {}).unwrap_err();
}
