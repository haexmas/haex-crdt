//! Model-based sync tests: random local writes, restarts and sync steps
//! between two or three replicas, over a relay and peer to peer.
//!
//! Five properties are checked for every generated scenario:
//!
//! - **Convergence.** Once every replica has received everything, all
//!   replicas hold the same rows, however the writes overlapped and in
//!   whatever order and page size the batches arrived.
//! - **Signed and written.** Every value every replica offers verifies,
//!   and carries an HLC one of the scenario's writes made, or a store's
//!   clear of a `UNIQUE` collision or merge record: nothing else is stamped
//!   anew on the way.
//! - **No displaced value lost.** Every value a `UNIQUE` collision cleared
//!   is in exactly one conflict, the same on every replica.
//! - **No reference to a merged row.** Once synced, no note refers to a
//!   contact that merged into another on the merge index.
//! - **Sequential equivalence.** When every replica catches up before it
//!   writes, so no two writes are concurrent, the replicas end with exactly
//!   the rows a plain SQLite store holds after running the same writes in
//!   the same order.
//!
//! The stores hold back what cannot apply yet (a row whose NOT NULL cells
//! arrive in different batches, a UNIQUE value still taken) and retry it by
//! themselves; once everything is delivered, nothing may still be held.
//!
//! A failing case is shrunk to a minimal scenario and printed. `PROPTEST_CASES`
//! raises the number of scenarios per property (default 32) for a deeper run.

mod ops;
mod replica;
mod scenario;
mod schema;
mod world;

use proptest::prelude::*;
use proptest::test_runner::TestCaseError;

use scenario::{scenario, seed, Reference, Scenario, Step};
use world::World;

fn config() -> ProptestConfig {
    let cases = std::env::var("PROPTEST_CASES")
        .ok()
        .and_then(|cases| cases.parse().ok())
        .unwrap_or(32);
    ProptestConfig {
        cases,
        ..ProptestConfig::default()
    }
}

fn settle(world: &mut World, relay: bool) {
    if relay {
        world.settle_relay();
    } else {
        world.settle_peers();
    }
}

/// Once everything is delivered, no store may still hold a group back:
/// every row found its missing cells, every constraint cleared.
fn check_nothing_held(world: &World) -> Result<(), TestCaseError> {
    for (index, replica) in world.replicas.iter().enumerate() {
        let held = replica.held();
        prop_assert!(held.is_empty(), "replica {} still holds {:#?}", index, held);
    }
    Ok(())
}

/// Every value on every replica verifies and carries an HLC a write made
/// (spec 003, SC-003, SC-006).
fn check_signed_and_written(world: &World) -> Result<(), TestCaseError> {
    for (index, replica) in world.replicas.iter().enumerate() {
        let bad = replica.unsigned_or_invented(&world.written);
        prop_assert!(
            bad.is_empty(),
            "replica {} offers changes that do not verify or no write made: {:?}",
            index,
            bad
        );
    }
    Ok(())
}

/// Every value a collision cleared is in exactly one conflict, the same on
/// every replica (spec 011, SC-002).
fn check_no_value_lost(world: &World) -> Result<(), TestCaseError> {
    let broken = world.lost_or_doubled_values();
    prop_assert!(broken.is_empty(), "{:#?}", broken);
    Ok(())
}

/// No row refers to a merged row once synced (spec 011, SC-003).
fn check_no_merged_reference(world: &World) -> Result<(), TestCaseError> {
    let broken = world.references_to_merged_rows();
    prop_assert!(broken.is_empty(), "{:#?}", broken);
    Ok(())
}

fn check_converged(world: &World) -> Result<(), TestCaseError> {
    check_nothing_held(world)?;
    check_signed_and_written(world)?;
    check_no_value_lost(world)?;
    check_no_merged_reference(world)?;
    let first = world.replicas[0].state();
    for (index, replica) in world.replicas.iter().enumerate().skip(1) {
        prop_assert_eq!(
            &replica.state(),
            &first,
            "replica {} diverged from replica 0",
            index
        );
    }
    Ok(())
}

/// A world of `scenario.replicas` replicas, seeded and settled if the
/// scenario asks for it, with the seed also written to `reference`.
fn start(scenario: &Scenario, relay: bool, reference: &Reference) -> World {
    let mut world = World::new(scenario.replicas);
    if scenario.seeded {
        world.run(&Step::Write {
            replica: 0,
            ops: seed(),
        });
        reference.write(&seed());
        settle(&mut world, relay);
    }
    world
}

fn concurrent_run(scenario: &Scenario, relay: bool) -> Result<(), TestCaseError> {
    let mut world = start(scenario, relay, &Reference::new());
    for step in &scenario.steps {
        world.run(step);
    }
    settle(&mut world, relay);
    check_converged(&world)
}

fn sequential_run(scenario: &Scenario, relay: bool) -> Result<(), TestCaseError> {
    let reference = Reference::new();
    let mut world = start(scenario, relay, &reference);
    for step in &scenario.steps {
        if let Step::Write { ops, .. } = step {
            settle(&mut world, relay);
            reference.write(ops);
        }
        world.run(step);
    }
    settle(&mut world, relay);
    check_nothing_held(&world)?;
    check_signed_and_written(&world)?;
    check_no_value_lost(&world)?;
    check_no_merged_reference(&world)?;
    let expected = reference.state();
    for (index, replica) in world.replicas.iter().enumerate() {
        prop_assert_eq!(
            &replica.state(),
            &expected,
            "replica {} differs from the reference",
            index
        );
    }
    Ok(())
}

proptest! {
    #![proptest_config(config())]

    #[test]
    fn relay_replicas_converge(scenario in scenario(true)) {
        concurrent_run(&scenario, true)?;
    }

    #[test]
    fn peer_replicas_converge(scenario in scenario(false)) {
        concurrent_run(&scenario, false)?;
    }

    #[test]
    fn relay_matches_sequential_reference(scenario in scenario(true)) {
        sequential_run(&scenario, true)?;
    }

    #[test]
    fn peer_matches_sequential_reference(scenario in scenario(false)) {
        sequential_run(&scenario, false)?;
    }
}
