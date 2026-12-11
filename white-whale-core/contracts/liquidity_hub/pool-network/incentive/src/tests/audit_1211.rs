// Audit 2026-12-11 regressions. Each test fails on the pre-fix code.
use std::cell::RefCell;

use cosmwasm_std::{coin, Addr, Decimal256, Uint128};

use white_whale_std::pool_network::asset::{Asset, AssetInfo};
use white_whale_std::pool_network::incentive::FlowIdentifier;

use crate::error::ContractError;
use crate::tests::suite::TestingSuite;

fn usdc(amount: u128) -> Asset {
    Asset {
        info: AssetInfo::NativeToken {
            denom: "usdc".to_string(),
        },
        amount: Uint128::new(amount),
    }
}

fn usdc_info() -> AssetInfo {
    AssetInfo::NativeToken {
        denom: "usdc".to_string(),
    }
}

fn setup() -> (TestingSuite, Addr) {
    let mut suite = TestingSuite::default_with_balances(vec![
        coin(5_000_000_000u128, "uwhale".to_string()),
        coin(50_000_000_000u128, "usdc".to_string()),
        coin(5_000_000_000u128, "ampWHALE".to_string()),
    ]);
    let alice = suite.creator();
    suite.instantiate_default_native_fee().create_lp_tokens();
    let lp = AssetInfo::NativeToken {
        denom: "ampWHALE".to_string(),
    };
    let incentive = RefCell::new(Addr::unchecked(""));
    suite
        .create_incentive(alice, lp.clone(), |r| {
            r.unwrap();
        })
        .query_incentive(lp, |r| {
            *incentive.borrow_mut() = r.unwrap().unwrap();
        });
    (suite, incentive.into_inner())
}

fn current_epoch(suite: &mut TestingSuite) -> u64 {
    let e = RefCell::new(0u64);
    suite.query_current_epoch(|r| *e.borrow_mut() = r.unwrap().epoch.id.u64());
    e.into_inner()
}

fn open_position(suite: &mut TestingSuite, incentive: &Addr, who: &Addr, amount: u128) {
    suite.open_incentive_position(
        who.clone(),
        incentive.clone(),
        Uint128::new(amount),
        86400u64,
        None,
        vec![coin(amount, "ampWHALE".to_string())],
        |r| {
            r.unwrap();
        },
    );
}

#[test]
// F-433876ce3b: an expansion past the limit used to reset the flow, wiping claim/emission history.
fn expand_past_limit_is_rejected_and_keeps_history() {
    let (mut suite, incentive) = setup();
    let alice = suite.creator();
    let carol = suite.senders[2].clone();
    open_position(&mut suite, &incentive, &carol, 1_000);
    suite.create_epochs_on_fee_distributor(1, vec![incentive.clone()]);
    let now = current_epoch(&mut suite);

    suite
        .open_incentive_flow(
            alice.clone(),
            incentive.clone(),
            None,
            Some(now + 10),
            None,
            usdc(10_000),
            Some("f".to_string()),
            &vec![coin(10_000u128, "usdc"), coin(1_000u128, "uwhale")],
            |r| {
                r.unwrap();
            },
        )
        .create_epochs_on_fee_distributor(3, vec![incentive.clone()])
        .claim(incentive.clone(), carol.clone(), |r| {
            r.unwrap();
        })
        .expand_flow(
            carol.clone(),
            incentive.clone(),
            FlowIdentifier::Label("f".to_string()),
            Some(now + 181),
            usdc(1_000),
            vec![coin(1_000u128, "usdc")],
            |r| {
                let err = r.unwrap_err().downcast::<ContractError>().unwrap();
                assert!(matches!(
                    err,
                    ContractError::FlowExpansionLimitExceeded { limit: 180 }
                ));
            },
        )
        .query_flow(incentive.clone(), FlowIdentifier::Label("f".to_string()), |r| {
            let flow = r.unwrap().unwrap().flow.unwrap();
            assert_eq!(flow.start_epoch, now);
            assert!(!flow.claimed_amount.is_zero());
            assert!(!flow.emitted_tokens.is_empty());
        })
        // exactly at the limit is still fine
        .expand_flow(
            carol.clone(),
            incentive.clone(),
            FlowIdentifier::Label("f".to_string()),
            Some(now + 180),
            usdc(1_000),
            vec![coin(1_000u128, "usdc")],
            |r| {
                r.unwrap();
            },
        );
}

#[test]
// F-f3be9b9284: a CW20 expansion must actually pull the tokens.
fn cw20_expand_transfers_tokens() {
    let (mut suite, incentive) = setup();
    let alice = suite.creator();
    let carol = suite.senders[2].clone();
    let token = suite.cw20_tokens.last().unwrap().clone();
    let token_info = AssetInfo::Token {
        contract_addr: token.to_string(),
    };
    let now = current_epoch(&mut suite);

    suite
        .increase_allowance(carol.clone(), token.clone(), Uint128::new(2_000), incentive.clone())
        .open_incentive_flow(
            carol.clone(),
            incentive.clone(),
            None,
            Some(now + 9),
            None,
            Asset {
                info: token_info.clone(),
                amount: Uint128::new(2_000),
            },
            None,
            &vec![coin(1_000u128, "uwhale")],
            |r| {
                r.unwrap();
            },
        );

    let before = RefCell::new(Uint128::zero());
    suite.query_funds(incentive.clone(), token_info.clone(), |b| *before.borrow_mut() = b);

    suite
        .increase_allowance(carol.clone(), token.clone(), Uint128::new(5_000), incentive.clone())
        .expand_flow(
            carol.clone(),
            incentive.clone(),
            FlowIdentifier::Id(1),
            Some(now + 9),
            Asset {
                info: token_info.clone(),
                amount: Uint128::new(5_000),
            },
            vec![],
            |r| {
                r.unwrap();
            },
        );

    let after = RefCell::new(Uint128::zero());
    suite.query_funds(incentive.clone(), token_info.clone(), |b| *after.borrow_mut() = b);
    assert_eq!(after.into_inner() - before.into_inner(), Uint128::new(5_000));
    let _ = alice;
}

#[test]
// F-95b2fad508 / F-eca67cc52b: a close before the permissionless snapshot must not shrink the
// epoch's denominator.
fn close_before_snapshot_keeps_epoch_start_weight() {
    let (mut suite, incentive) = setup();
    let carol = suite.senders[2].clone();
    let bob = suite.senders[1].clone();
    open_position(&mut suite, &incentive, &carol, 1_000);
    open_position(&mut suite, &incentive, &bob, 1_000);

    suite
        .create_epochs_on_fee_distributor(1, vec![incentive.clone()])
        .create_epochs_on_fee_distributor_without_snapshot_on_incentive(1);
    let now = current_epoch(&mut suite);

    suite
        .close_incentive_position(bob.clone(), incentive.clone(), 86400u64, |r| {
            r.unwrap();
        })
        // the keeper's snapshot arrives after the close
        .take_global_weight_snapshot(incentive.clone(), |_| {})
        .query_incentive_global_weight(incentive.clone(), now, |r| {
            assert_eq!(r.unwrap().global_weight, Uint128::new(2_000));
        });
}

#[test]
// F-7d59527944: closed/expired flows must not hold concurrent-flow slots forever.
fn expired_flows_free_their_slots() {
    let (mut suite, incentive) = setup();
    let alice = suite.creator();
    let now = current_epoch(&mut suite);

    // max_concurrent_flows is 7 in the default suite
    for _ in 0..7 {
        suite.open_incentive_flow(
            alice.clone(),
            incentive.clone(),
            None,
            Some(now + 2),
            None,
            usdc(1_000),
            None,
            &vec![coin(1_000u128, "usdc"), coin(1_000u128, "uwhale")],
            |r| {
                r.unwrap();
            },
        );
    }
    let open_one = |suite: &mut TestingSuite, ok: bool| {
        let end = current_epoch(suite) + 5;
        suite.open_incentive_flow(
            alice.clone(),
            incentive.clone(),
            None,
            Some(end),
            None,
            usdc(1_000),
            None,
            &vec![coin(1_000u128, "usdc"), coin(1_000u128, "uwhale")],
            move |r| {
                if ok {
                    r.unwrap();
                } else {
                    let err = r.unwrap_err().downcast::<ContractError>().unwrap();
                    assert!(matches!(err, ContractError::TooManyFlows { .. }));
                }
            },
        );
    };
    open_one(&mut suite, false);
    suite.create_epochs_on_fee_distributor(3, vec![incentive.clone()]);
    open_one(&mut suite, true);
}

#[test]
// F-e48c7c9566: the rewards query is capped like claim, so it is bounded and equals what claim pays.
fn rewards_query_is_capped_like_claim() {
    let (mut suite, incentive) = setup();
    let alice = suite.creator();
    let carol = suite.senders[2].clone();
    open_position(&mut suite, &incentive, &carol, 1_000);
    suite.create_epochs_on_fee_distributor(1, vec![incentive.clone()]);
    let now = current_epoch(&mut suite);

    suite
        .open_incentive_flow(
            alice.clone(),
            incentive.clone(),
            None,
            Some(now + 200),
            None,
            usdc(1_000_000),
            None,
            &vec![coin(1_000_000u128, "usdc"), coin(1_000u128, "uwhale")],
            |r| {
                r.unwrap();
            },
        )
        .create_epochs_on_fee_distributor(130, vec![incentive.clone()]);

    let queried = RefCell::new(Uint128::zero());
    suite.query_rewards(incentive.clone(), carol.clone(), |r| {
        *queried.borrow_mut() = r.unwrap().rewards.iter().map(|a| a.amount).sum();
    });

    let before = RefCell::new(Uint128::zero());
    let after = RefCell::new(Uint128::zero());
    suite
        .query_funds(carol.clone(), usdc_info(), |b| *before.borrow_mut() = b)
        .claim(incentive.clone(), carol.clone(), |r| {
            r.unwrap();
        })
        .query_funds(carol.clone(), usdc_info(), |b| *after.borrow_mut() = b);

    let paid = after.into_inner() - before.into_inner();
    assert!(!paid.is_zero());
    assert_eq!(queried.into_inner(), paid);
}

#[test]
// F-8dba967509: a zero global-weight snapshot is a zero share, not a panic.
fn rewards_share_with_zero_global_weight() {
    let (mut suite, incentive) = setup();
    let carol = suite.senders[2].clone();
    // the instantiate snapshot for this epoch is 0; carol's weight starts next epoch
    open_position(&mut suite, &incentive, &carol, 1_000);
    suite.query_current_epoch_rewards_share(incentive.clone(), carol.clone(), |r| {
        let share = r.unwrap();
        assert_eq!(share.global_weight, Uint128::zero());
        assert_eq!(share.share, Decimal256::zero());
    });
}

fn flow_claimed(suite: &mut TestingSuite, incentive: &Addr, label: &str) -> Uint128 {
    let claimed = RefCell::new(Uint128::zero());
    suite.query_flow(
        incentive.clone(),
        FlowIdentifier::Label(label.to_string()),
        |r| *claimed.borrow_mut() = r.unwrap().unwrap().flow.unwrap().claimed_amount,
    );
    claimed.into_inner()
}

#[test]
// Claim walked at most 100 epochs and then marked everything up to now as claimed, so a staker
// who waited longer than 100 epochs lost the rest. Now the next claim carries on.
fn claim_after_more_than_cap_epochs_pays_everything() {
    let (mut suite, incentive) = setup();
    let alice = suite.creator();
    let carol = suite.senders[2].clone();
    open_position(&mut suite, &incentive, &carol, 1_000);
    suite.create_epochs_on_fee_distributor(1, vec![incentive.clone()]);
    let now = current_epoch(&mut suite);

    suite
        .open_incentive_flow(
            alice.clone(),
            incentive.clone(),
            None,
            Some(now + 150),
            None,
            usdc(15_000),
            Some("long".to_string()),
            &vec![coin(15_000u128, "usdc"), coin(1_000u128, "uwhale")],
            |r| {
                r.unwrap();
            },
        )
        .create_epochs_on_fee_distributor(160, vec![incentive.clone()])
        .claim(incentive.clone(), carol.clone(), |r| {
            r.unwrap();
        });
    let after_first = flow_claimed(&mut suite, &incentive, "long");
    assert!(after_first < Uint128::new(15_000), "one claim walks at most 100 epochs");

    // carol is the only staker, so after a second claim she has the whole flow (bar rounding)
    suite.claim(incentive.clone(), carol.clone(), |r| {
        r.unwrap();
    });
    let total = flow_claimed(&mut suite, &incentive, "long");
    assert!(total > after_first);
    assert!(
        total >= Uint128::new(14_900),
        "second claim must pay the epochs past the cap, got {total}"
    );
}

#[test]
// Claim used to rewrite the weight history with the weight it last read while walking a flow.
// If the flow had ended before the user closed their position, the old weight came back and a
// closed position kept earning from later flows.
fn closed_position_does_not_regain_weight_after_claim() {
    let (mut suite, incentive) = setup();
    let alice = suite.creator();
    let bob = suite.senders[1].clone();
    let carol = suite.senders[2].clone();
    open_position(&mut suite, &incentive, &bob, 1_000);
    open_position(&mut suite, &incentive, &carol, 1_000);
    suite.create_epochs_on_fee_distributor(1, vec![incentive.clone()]);
    let now = current_epoch(&mut suite);

    // flow A ends; bob never claims, so it stays open
    suite
        .open_incentive_flow(
            alice.clone(),
            incentive.clone(),
            None,
            Some(now + 5),
            None,
            usdc(5_000),
            Some("a".to_string()),
            &vec![coin(5_000u128, "usdc"), coin(1_000u128, "uwhale")],
            |r| {
                r.unwrap();
            },
        )
        .create_epochs_on_fee_distributor(8, vec![incentive.clone()])
        .claim(incentive.clone(), carol.clone(), |r| {
            r.unwrap();
        })
        // close in a later epoch than the claim, so the claim's weight entry stays behind it
        .create_epochs_on_fee_distributor(1, vec![incentive.clone()])
        .close_incentive_position(carol.clone(), incentive.clone(), 86400u64, |r| {
            r.unwrap();
        })
        .create_epochs_on_fee_distributor(1, vec![incentive.clone()])
        .claim(incentive.clone(), carol.clone(), |_| {});

    // flow B starts after carol closed: she must earn nothing from it
    let later = current_epoch(&mut suite);
    suite
        .open_incentive_flow(
            alice.clone(),
            incentive.clone(),
            None,
            Some(later + 5),
            None,
            usdc(5_000),
            Some("b".to_string()),
            &vec![coin(5_000u128, "usdc"), coin(1_000u128, "uwhale")],
            |r| {
                r.unwrap();
            },
        )
        .create_epochs_on_fee_distributor(3, vec![incentive.clone()])
        .query_rewards(incentive.clone(), carol.clone(), |r| {
            assert_eq!(r.unwrap().rewards, vec![], "closed position earned from flow B");
        });
}

#[test]
// Found 12-11 on live state: a first claim started its 100-epoch window at the oldest flow's start,
// so an address that staked 100+ epochs later got nothing from its first claim.
fn first_claim_starts_at_the_first_staked_epoch() {
    let (mut suite, incentive) = setup();
    let alice = suite.creator();
    let bob = suite.senders[1].clone();
    let carol = suite.senders[2].clone();
    open_position(&mut suite, &incentive, &bob, 1_000);
    suite.create_epochs_on_fee_distributor(1, vec![incentive.clone()]);
    let now = current_epoch(&mut suite);

    suite
        .open_incentive_flow(
            alice.clone(),
            incentive.clone(),
            None,
            Some(now + 200),
            None,
            usdc(20_000),
            Some("long".to_string()),
            &vec![coin(20_000u128, "usdc"), coin(1_000u128, "uwhale")],
            |r| {
                r.unwrap();
            },
        )
        .create_epochs_on_fee_distributor(150, vec![incentive.clone()]);
    open_position(&mut suite, &incentive, &carol, 1_000);
    suite.create_epochs_on_fee_distributor(10, vec![incentive.clone()]);

    let before = flow_claimed(&mut suite, &incentive, "long");
    suite.claim(incentive.clone(), carol.clone(), |r| {
        r.unwrap();
    });
    let paid = flow_claimed(&mut suite, &incentive, "long") - before;
    // about 10 epochs at half the weight of a 100/epoch flow
    assert!(paid >= Uint128::new(400), "carol's first claim must pay her epochs, got {paid}");
}
