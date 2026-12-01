//! The choice of account (D-191): over any accounts, any reports of their use and any time, the
//! agent never moves to an account it cannot use, always moves off one it cannot use when another
//! can be used, moves by its own choice only between turns and at most once an hour, and with
//! nothing reported takes the accounts in turn.

use marmot_agent::accounts::{Choice, MOVE_GAP_SECS, Rotation, Standing};
use marmot_agent_driver::{Quota, Window};
use proptest::prelude::*;

const NOW: u64 = 1_800_000_000;

/// One account's standing: limited or not, logged out or not, and a report of its use, maybe old.
fn standing() -> impl Strategy<Value = Standing> {
    let window = (
        prop_oneof![Just(300u64), Just(10_080u64)],
        0.0..=110.0f64,
        0..8 * 24 * 3600u64,
    );
    (
        prop::option::of(0..10 * 3600u64),
        prop::bool::weighted(0.1),
        prop::collection::vec(window, 0..=2),
        prop::option::of(any::<bool>()),
        0..3600u64,
    )
        .prop_map(|(limited, logged_out, windows, usable, age)| {
            let mut standing = Standing {
                // A limit from up to an hour ago to nine hours on.
                limited_until: limited.map(|l| NOW - 3600 + l),
                logged_out,
                ..Standing::default()
            };
            let windows = (windows.into_iter())
                .map(|(minutes, used_percent, reset)| Window {
                    minutes,
                    used_percent,
                    resets_at: NOW - 3600 + reset,
                })
                .collect();
            standing.reported(&Quota { windows, usable }, NOW - age);
            standing
        })
}

fn rotation() -> impl Strategy<Value = (Vec<String>, Rotation)> {
    (1..6usize)
        .prop_flat_map(|n| {
            (
                Just(n),
                prop::collection::vec(standing(), n),
                0..n,
                prop::option::of(0..2 * MOVE_GAP_SECS),
            )
        })
        .prop_map(|(n, standings, current, moved)| {
            let names: Vec<String> = (0..n).map(|i| format!("a{i}")).collect();
            let rotation = Rotation {
                current: Some(names[current].clone()),
                accounts: names.iter().cloned().zip(standings).collect(),
                moved_at: moved.map(|ago| NOW - ago),
                ..Rotation::default()
            };
            (names, rotation)
        })
}

proptest! {
    #[test]
    fn d191_never_moves_to_an_account_it_cannot_use(
        (names, rotation) in rotation(),
        idle in any::<bool>(),
    ) {
        let current = rotation.current(&names).expect("one").to_string();
        let usable = |name: &str| rotation.standing(name).usable_at(NOW);
        let others = names.iter().any(|n| *n != current && usable(n));
        match rotation.choose(&names, NOW, idle) {
            Choice::Move { to, forced } => {
                prop_assert!(to != current, "moves to itself");
                prop_assert!(usable(&to), "moves to an account it cannot use");
                prop_assert_eq!(forced, !usable(&current));
                if !forced {
                    prop_assert!(idle, "moves by its own choice during a turn");
                    let since = rotation.moved_at.map_or(u64::MAX, |at| NOW - at);
                    prop_assert!(since >= MOVE_GAP_SECS, "moves again within the hour");
                }
            }
            Choice::Stay => prop_assert!(
                usable(&current) || !others,
                "stays on an account it cannot use while another can be used"
            ),
        }
    }

    #[test]
    fn d191_with_nothing_reported_the_accounts_take_turns(
        n in 2..6usize,
        current in 0..6usize,
        limited in prop::collection::vec(any::<bool>(), 6),
    ) {
        let current = current % n;
        let names: Vec<String> = (0..n).map(|i| format!("a{i}")).collect();
        let mut rotation = Rotation {
            current: Some(names[current].clone()),
            ..Rotation::default()
        };
        rotation.limited(&names[current], None, NOW);
        for (name, limited) in names.iter().zip(&limited) {
            if *limited {
                rotation.limited(name, None, NOW);
            }
        }
        // The next one after the current, in the settings' order, that is not limited.
        let next = (1..n)
            .map(|i| &names[(current + i) % n])
            .find(|name| rotation.standing(name).usable_at(NOW));
        let chosen = match rotation.choose(&names, NOW, true) {
            Choice::Move { to, forced: true } => Some(to),
            Choice::Stay => None,
            Choice::Move { forced: false, .. } => return Err(TestCaseError::fail("not forced")),
        };
        prop_assert_eq!(chosen.as_ref(), next);
    }

    #[test]
    fn d191_a_report_with_nothing_in_it_changes_nothing(
        standing in standing(),
        later in 0..3600u64,
    ) {
        let mut after = standing.clone();
        after.reported(&Quota::default(), NOW + later);
        prop_assert_eq!(after, standing);
    }
}
