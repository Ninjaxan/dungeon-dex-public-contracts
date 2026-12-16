//! End-to-end tests for StableSwap pairs holding a liquid staking token (see [crate::rates]).
//! `ulst` is priced by a mock staking hub, which is always the first contract: `contract0`.

use cosmwasm_std::{
    coin, to_json_binary, Addr, Binary, Decimal, Deps, DepsMut, Empty, Env, MessageInfo, Response,
    StdError, StdResult, Uint128,
};
use cw20::{BalanceResponse, Cw20ExecuteMsg, Cw20QueryMsg};
use cw_multi_test::{App, ContractWrapper, Executor};
use cw_storage_plus::Item;
use serde_json::json;

use dungeon_dex_std::fee::Fee;
use dungeon_dex_std::pool_network::asset::{Asset, AssetInfo, PairInfo, PairType};
use dungeon_dex_std::pool_network::pair::{
    Cw20HookMsg, ExecuteMsg, InstantiateMsg, PoolFee, PoolResponse, QueryMsg,
    ReverseSimulationResponse, SimulationResponse,
};

use crate::state::FIRST_LIQUIDITY_LOCK_SECONDS;
use crate::tests::mock_app::mock_app_with_balance;
use crate::tests::store_code::{store_cw20_token_code, store_pool};

const LST: &str = "ulst";
const LUNA: &str = "uluna";
const BIG: u128 = 1_000_000_000_000_000;
const RATE: Item<String> = Item::new("rate");

fn hub_set(deps: DepsMut, _: Env, _: MessageInfo, rate: String) -> StdResult<Response> {
    RATE.save(deps.storage, &rate)?;
    Ok(Response::new())
}
fn hub_query(deps: Deps, _: Env, msg: serde_json::Value) -> StdResult<Binary> {
    assert_eq!(msg, json!({ "state": {} }));
    let rate = RATE.load(deps.storage)?;
    if rate == "broken" {
        return Err(StdError::generic_err("hub is broken"));
    }
    // Extra fields, as the real hubs have.
    to_json_binary(&json!({ "total_uluna": "1", "exchange_rate": rate, "unlocked_coins": [] }))
}

struct Pool {
    app: App,
    hub: Addr,
    pair: Addr,
    lp: Addr,
}

fn who(name: &str) -> Addr {
    Addr::unchecked(name)
}
fn asset(denom: &str, amount: u128) -> Asset {
    Asset {
        info: AssetInfo::NativeToken {
            denom: denom.to_string(),
        },
        amount: Uint128::new(amount),
    }
}

impl Pool {
    fn new(rate: &str, fee: Decimal) -> Self {
        let mut app = mock_app_with_balance(
            ["owner", "alice"]
                .map(|a| (who(a), vec![coin(BIG, LST), coin(BIG, LUNA)]))
                .to_vec(),
        );
        let hub_id = app.store_code(Box::new(
            ContractWrapper::<_, _, _, _, _, _, Empty, Empty>::new(hub_set, hub_set, hub_query),
        ));
        let hub = app
            .instantiate_contract(hub_id, who("owner"), &rate.to_string(), &[], "hub", None)
            .unwrap();
        assert_eq!(hub, "contract0");
        let pool_id = store_pool(&mut app);
        let token_code_id = store_cw20_token_code(&mut app);
        let pair = app
            .instantiate_contract(
                pool_id,
                who("owner"),
                &InstantiateMsg {
                    asset_infos: [asset(LUNA, 0).info, asset(LST, 0).info],
                    token_code_id,
                    asset_decimals: [6, 6],
                    pool_fees: PoolFee {
                        protocol_fee: Fee { share: fee },
                        swap_fee: Fee { share: fee },
                        burn_fee: Fee {
                            share: Decimal::zero(),
                        },
                    },
                    fee_collector_addr: "owner".to_string(),
                    pair_type: PairType::StableSwap { amp: 100 },
                    token_factory_lp: false,
                },
                &[],
                "pair",
                None,
            )
            .unwrap();
        let info: PairInfo = app
            .wrap()
            .query_wasm_smart(&pair, &QueryMsg::Pair {})
            .unwrap();
        let AssetInfo::Token { contract_addr } = info.liquidity_token else {
            panic!("cw20 LP expected")
        };
        Pool {
            app,
            hub,
            pair,
            lp: Addr::unchecked(contract_addr),
        }
    }
    fn set_rate(&mut self, rate: &str) {
        self.app
            .execute_contract(who("owner"), self.hub.clone(), &rate.to_string(), &[])
            .unwrap();
    }
    fn provide(&mut self, user: &str, luna: u128, lst: u128) -> anyhow::Result<()> {
        self.app.execute_contract(
            who(user),
            self.pair.clone(),
            &ExecuteMsg::ProvideLiquidity {
                assets: [asset(LUNA, luna), asset(LST, lst)],
                slippage_tolerance: None,
                receiver: None,
            },
            &[coin(luna, LUNA), coin(lst, LST)],
        )?;
        Ok(())
    }
    fn swap(&mut self, user: &str, denom: &str, amount: u128) -> anyhow::Result<u128> {
        let ask = if denom == LUNA { LST } else { LUNA };
        let before = self.balance(user, ask);
        self.app.execute_contract(
            who(user),
            self.pair.clone(),
            &ExecuteMsg::Swap {
                offer_asset: asset(denom, amount),
                belief_price: None,
                max_spread: Some(Decimal::percent(50)),
                to: None,
            },
            &[coin(amount, denom)],
        )?;
        Ok(self.balance(user, ask) - before)
    }
    fn withdraw(&mut self, user: &str, amount: u128) -> anyhow::Result<()> {
        self.app.execute_contract(
            who(user),
            self.lp.clone(),
            &Cw20ExecuteMsg::Send {
                contract: self.pair.to_string(),
                amount: Uint128::new(amount),
                msg: to_json_binary(&Cw20HookMsg::WithdrawLiquidity {})?,
            },
            &[],
        )?;
        Ok(())
    }
    fn balance(&self, user: &str, denom: &str) -> u128 {
        self.app
            .wrap()
            .query_balance(user, denom)
            .unwrap()
            .amount
            .u128()
    }
    fn lp_of(&self, user: &str) -> u128 {
        let r: BalanceResponse = self
            .app
            .wrap()
            .query_wasm_smart(
                &self.lp,
                &Cw20QueryMsg::Balance {
                    address: user.to_string(),
                },
            )
            .unwrap();
        r.balance.u128()
    }
    fn simulate(&self, denom: &str, amount: u128) -> SimulationResponse {
        self.app
            .wrap()
            .query_wasm_smart(
                &self.pair,
                &QueryMsg::Simulation {
                    offer_asset: asset(denom, amount),
                },
            )
            .unwrap()
    }
    /// Pool worth and user worth in LUNA at the given rate.
    fn worth(&self, rate: f64, user: &str) -> f64 {
        self.balance(user, LUNA) as f64 + self.balance(user, LST) as f64 * rate
    }
}

#[test]
fn lst_trades_at_its_hub_rate() {
    let mut pool = Pool::new("2.5", Decimal::zero());
    // Equal value: 2.5M LUNA and 1M LST.
    pool.provide("owner", 2_500_000_000_000, 1_000_000_000_000)
        .unwrap();

    let to_luna = pool.simulate(LST, 1_000_000_000).return_amount.u128();
    assert!(
        (2_499_000_000..=2_500_000_000).contains(&to_luna),
        "{to_luna}"
    );
    let to_lst = pool.simulate(LUNA, 2_500_000_000).return_amount.u128();
    assert!((999_600_000..=1_000_000_000).contains(&to_lst), "{to_lst}");
    // The spread is measured against the hub rate, not against 1:1.
    assert!(pool.simulate(LST, 1_000_000_000).spread_amount.u128() < 1_000_000);

    // Execution pays exactly what the simulation promised.
    assert_eq!(pool.swap("alice", LST, 1_000_000_000).unwrap(), to_luna);

    // A staking reward reprices the pool without a trade.
    pool.set_rate("2.6");
    let after = pool.simulate(LST, 1_000_000_000).return_amount.u128();
    assert!((2_595_000_000..=2_600_000_000).contains(&after), "{after}");
}

#[test]
fn reverse_simulation_covers_the_asked_amount() {
    let mut pool = Pool::new("2.528544441959481086", Decimal::permille(1));
    pool.provide("owner", 2_500_000_000_000, 1_000_000_000_000)
        .unwrap();
    for (ask, offer) in [(LST, LUNA), (LUNA, LST)] {
        for amount in [1_000u128, 777_777, 5_000_000_000, 100_000_000_000] {
            let r: ReverseSimulationResponse = pool
                .app
                .wrap()
                .query_wasm_smart(
                    &pool.pair,
                    &QueryMsg::ReverseSimulation {
                        ask_asset: asset(ask, amount),
                    },
                )
                .unwrap();
            let got = pool
                .simulate(offer, r.offer_amount.u128())
                .return_amount
                .u128();
            assert!(got.abs_diff(amount) <= 5, "{ask} {amount}: got {got}");
        }
    }
}

#[test]
fn lp_shares_follow_value_not_token_count() {
    let mut pool = Pool::new("2.5", Decimal::permille(1));
    pool.provide("owner", 2_500_000_000, 1_000_000_000).unwrap();
    pool.provide("alice", 250_000_000, 100_000_000).unwrap();
    // 250 LUNA + 100 LST = 500 LUNA of value, a tenth of the first deposit.
    let lp = pool.lp_of("alice");
    assert!(lp.abs_diff(500_000_000) < 10, "{lp}");
}

#[test]
fn broken_or_absurd_hub_stops_trading_but_not_withdrawals() {
    let mut pool = Pool::new("2.5", Decimal::permille(1));
    pool.provide("owner", 2_500_000_000, 1_000_000_000).unwrap();
    pool.provide("alice", 250_000_000, 100_000_000).unwrap();
    for rate in ["broken", "0", "0.99", "100.1"] {
        pool.set_rate(rate);
        assert!(pool.swap("alice", LST, 1_000_000).is_err(), "{rate}");
        assert!(pool.swap("alice", LUNA, 1_000_000).is_err(), "{rate}");
        assert!(
            pool.provide("alice", 2_500_000, 1_000_000).is_err(),
            "{rate}"
        );
    }
    let lp = pool.lp_of("alice");
    pool.withdraw("alice", lp).unwrap();
    assert!(pool.worth(2.5, "alice") > 2.5 * BIG as f64 + BIG as f64 - 100.0);
}

/// 4,000 random swaps, deposits and withdrawals: with zero fees, at a fixed rate, the trader must
/// never end up richer and everything must stay withdrawable.
#[test]
fn random_trading_never_takes_value_from_the_pool() {
    for (seed, rate) in [(1u64, "1.769853481779779292"), (2, "2.528544441959481086")] {
        let mut pool = Pool::new(rate, Decimal::zero());
        let r: f64 = rate.parse().unwrap();
        pool.provide("owner", 2_000_000_000, 1_000_000_000).unwrap();
        let start = pool.worth(r, "alice");
        let mut x = seed;
        let mut next = |n: u128| {
            x = x
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (x >> 33) as u128 % n
        };
        let mut accepted = 0;
        for _ in 0..2_000 {
            // Sizes from dust to a third of the pool. Refused trades are fine.
            let digits = 1 + next(9) as u32;
            // Under ~10 units the existing spread check divides by zero, which just refuses the trade on chain.
            let size = 10 + next(10u128.pow(digits)) / 3;
            let done = match next(4) {
                0 => pool.swap("alice", LUNA, size).map(|_| ()),
                1 => pool.swap("alice", LST, size).map(|_| ()),
                2 => pool.provide("alice", size, 1 + next(size)),
                _ => {
                    let lp = pool.lp_of("alice");
                    pool.withdraw("alice", 1 + next(lp.max(1)))
                }
            };
            accepted += u32::from(done.is_ok());
        }
        assert!(accepted > 1_000, "only {accepted} trades went through");
        let lp = pool.lp_of("alice");
        if lp > 0 {
            pool.withdraw("alice", lp).unwrap();
        }
        // Float tolerance: 2.5e15 has about half a unit of precision.
        let profit = pool.worth(r, "alice") - start;
        assert!(profit <= 1.0, "seed {seed}: trader gained {profit}");

        // The first provider can still take everything out once the lock ends.
        pool.app
            .update_block(|b| b.time = b.time.plus_seconds(FIRST_LIQUIDITY_LOCK_SECONDS));
        pool.app
            .execute_contract(
                who("alice"),
                pool.pair.clone(),
                &ExecuteMsg::ClaimLockedLiquidity {},
                &[],
            )
            .unwrap();
        let lp = pool.lp_of("owner");
        pool.withdraw("owner", lp).unwrap();
        let left: PoolResponse = pool
            .app
            .wrap()
            .query_wasm_smart(&pool.pair, &QueryMsg::Pool {})
            .unwrap();
        assert!(
            left.assets.iter().all(|a| a.amount.u128() < 5_000),
            "{left:?}"
        );
    }
}
