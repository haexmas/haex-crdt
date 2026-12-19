use std::collections::HashSet;

use crate::ops::Op;
use crate::scenario::{seed, Step};

use super::missing_clear_conflicts;
use super::World;

#[test]
fn each_clear_requires_its_own_displaced_claim() {
    let cleared = HashSet::from([
        ("{\"id\":\"x\"}".to_string(), "20/0".to_string()),
        ("{\"id\":\"x\"}".to_string(), "40/0".to_string()),
    ]);
    let only_first_claim = vec![(
        "{\"id\":\"x\"}".to_string(),
        "slug".to_string(),
        "10/0".to_string(),
    )];

    assert_eq!(
        missing_clear_conflicts(&cleared, &only_first_claim).len(),
        1
    );
}

#[test]
fn replicas_can_clear_the_same_displaced_claim_independently() {
    let mut world = World::new(3);
    world.run(&Step::Write {
        replica: 0,
        ops: seed(),
    });
    world.settle_peers();
    world.run(&Step::Write {
        replica: 2,
        ops: vec![Op::SetSlug {
            id: 2,
            slug: Some(1),
        }],
    });
    world.run(&Step::Write {
        replica: 0,
        ops: vec![Op::SetSlug {
            id: 0,
            slug: Some(1),
        }],
    });
    world.settle_peers();
    assert!(world.lost_or_doubled_values().is_empty());
}
