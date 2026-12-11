// v1.0.14 regressions (2026-11-14).
use std::cell::RefCell;

use cosmwasm_std::{coin, Addr, Uint128};

use white_whale_std::pool_network::asset::{Asset, AssetInfo};
use white_whale_std::pool_network::incentive::FlowIdentifier;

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

#[test]
// Audit 2026-11-11 CRITICAL: open_flow(tiny, span > 180) + expand_flow(X) reset the flow with the
// NEW amount as its base, recording X twice; 1.0.12's close_flow then paid 2X. The attacker must
// never get back more than it put in, and an honest flow's funds must stay in the contract.
fn expand_reset_then_close_cannot_pay_twice() {
    let (mut suite, incentive) = setup();
    let alice = suite.creator();
    let bob = suite.senders[1].clone();
    let current = RefCell::new(0u64);
    suite
        .create_epochs_on_fee_distributor(10, vec![])
        .query_current_epoch(|r| *current.borrow_mut() = r.unwrap().epoch.id.u64());
    let now = current.into_inner();

    // An honest flow whose funds must survive the attack.
    suite.open_incentive_flow(
        alice.clone(),
        incentive.clone(),
        None,
        Some(now + 10),
        None,
        usdc(50_000),
        Some("honest".to_string()),
        &vec![coin(50_000u128, "usdc"), coin(1_000u128, "uwhale")],
        |r| {
            r.unwrap();
        },
    );

    let bob_before = RefCell::new(Uint128::zero());
    suite.query_funds(bob.clone(), usdc_info(), |b| *bob_before.borrow_mut() = b);

    suite
        .open_incentive_flow(
            bob.clone(),
            incentive.clone(),
            None,
            Some(now + 200),
            None,
            usdc(1_000),
            Some("attack".to_string()),
            &vec![coin(1_000u128, "usdc"), coin(1_000u128, "uwhale")],
            |r| {
                r.unwrap();
            },
        )
        // audit 2026-12-11: an expansion past the 180-epoch limit is now rejected outright
        .expand_flow(
            bob.clone(),
            incentive.clone(),
            FlowIdentifier::Label("attack".to_string()),
            None,
            usdc(1_000_000),
            vec![coin(1_000_000u128, "usdc")],
            |r| {
                assert!(r.is_err());
            },
        )
        .close_incentive_flow(
            bob.clone(),
            incentive.clone(),
            FlowIdentifier::Label("attack".to_string()),
            |r| {
                r.unwrap();
            },
        );

    let bob_after = RefCell::new(Uint128::zero());
    let held = RefCell::new(Uint128::zero());
    suite
        .query_funds(bob.clone(), usdc_info(), |b| *bob_after.borrow_mut() = b)
        .query_funds(incentive.clone(), usdc_info(), |b| *held.borrow_mut() = b);
    assert!(
        bob_after.into_inner() <= bob_before.into_inner(),
        "attacker got back more than it paid in"
    );
    assert!(
        held.into_inner() >= Uint128::new(50_000),
        "honest flow funds left the contract"
    );
}

#[test]
// Closing mid-flow stops future emissions only: stakers keep and can claim what was emitted up to
// now, the creator gets the rest, and together that is exactly the flow amount.
fn close_mid_flow_keeps_earned_rewards_claimable() {
    let (mut suite, incentive) = setup();
    let alice = suite.creator();
    let carol = suite.senders[2].clone();

    suite.open_incentive_position(
        carol.clone(),
        incentive.clone(),
        Uint128::new(1_000u128),
        86400u64,
        None,
        vec![coin(1_000u128, "ampWHALE".to_string())],
        |r| {
            r.unwrap();
        },
    );
    let current = RefCell::new(0u64);
    suite
        .create_epochs_on_fee_distributor(10, vec![incentive.clone()])
        .query_current_epoch(|r| *current.borrow_mut() = r.unwrap().epoch.id.u64());
    let now = current.into_inner();

    let alice_before = RefCell::new(Uint128::zero());
    suite
        .open_incentive_flow(
            alice.clone(),
            incentive.clone(),
            None,
            Some(now + 11),
            None,
            usdc(10_000),
            Some("stream".to_string()),
            &vec![coin(10_000u128, "usdc"), coin(1_000u128, "uwhale")],
            |r| {
                r.unwrap();
            },
        )
        .query_funds(alice.clone(), usdc_info(), |b| *alice_before.borrow_mut() = b)
        .create_epochs_on_fee_distributor(5, vec![incentive.clone()])
        .close_incentive_flow(
            alice.clone(),
            incentive.clone(),
            FlowIdentifier::Label("stream".to_string()),
            |r| {
                r.unwrap();
            },
        )
        .query_flow(
            incentive.clone(),
            FlowIdentifier::Label("stream".to_string()),
            |r| assert!(r.unwrap().is_some(), "closed flow must stay claimable"),
        );

    let alice_after = RefCell::new(Uint128::zero());
    suite.query_funds(alice.clone(), usdc_info(), |b| *alice_after.borrow_mut() = b);
    let alice_start = alice_before.into_inner();
    let refund = alice_after.into_inner() - alice_start;

    let carol_before = RefCell::new(Uint128::zero());
    suite
        .query_funds(carol.clone(), usdc_info(), |b| *carol_before.borrow_mut() = b)
        .claim(incentive.clone(), carol.clone(), |r| {
            r.unwrap();
        })
        // Nothing more is emitted after the close.
        .create_epochs_on_fee_distributor(10, vec![incentive.clone()])
        .claim(incentive.clone(), carol.clone(), |_| {});
    let carol_after = RefCell::new(Uint128::zero());
    suite.query_funds(carol.clone(), usdc_info(), |b| *carol_after.borrow_mut() = b);
    let earned = carol_after.into_inner() - carol_before.into_inner();

    assert!(refund > Uint128::zero() && earned > Uint128::zero(), "refund {refund} earned {earned}");
    assert_eq!(refund + earned, Uint128::new(10_000), "refund {refund} + earned {earned}");

    // Closing twice returns nothing more.
    let again = RefCell::new(Uint128::zero());
    suite
        .close_incentive_flow(
            alice.clone(),
            incentive.clone(),
            FlowIdentifier::Label("stream".to_string()),
            |r| {
                r.unwrap();
            },
        )
        .query_funds(alice.clone(), usdc_info(), |b| *again.borrow_mut() = b);
    assert_eq!(again.into_inner(), alice_start + refund);
}
