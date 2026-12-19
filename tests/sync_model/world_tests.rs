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

#[test]
fn contacts_made_apart_with_one_email_merge_and_notes_follow() {
    let mut world = World::new(2);
    world.run(&Step::Write {
        replica: 0,
        ops: seed(),
    });
    world.settle_peers();
    for (replica, id) in [(1, 1), (0, 0)] {
        world.run(&Step::Write {
            replica,
            ops: vec![
                Op::AddContact {
                    id,
                    email: 0,
                    name: Some(replica),
                },
                Op::Link {
                    note: replica,
                    contact: id,
                },
            ],
        });
    }
    world.settle_peers();
    assert!(world.references_to_merged_rows().is_empty());
    let states: Vec<_> = world.replicas.iter().map(|r| r.state()).collect();
    assert_eq!(states[0], states[1]);
    let contacts = &states[0]
        .0
        .iter()
        .find(|(t, _)| *t == "contacts")
        .unwrap()
        .1;
    assert_eq!(contacts.len(), 1, "the two contacts merged: {contacts:?}");
    assert!(world.replicas.iter().all(|r| r.held().is_empty()));
    for replica in &world.replicas {
        assert!(replica.unsigned_or_invented(&world.written).is_empty());
    }
}

#[test]
fn a_merge_shipped_with_its_survivor_cells_is_not_held_over_the_relay() {
    let mut world = World::new(2);
    for (replica, id) in [(1, 0), (0, 1)] {
        world.run(&Step::Write {
            replica,
            ops: vec![Op::AddContact {
                id,
                email: 0,
                name: None,
            }],
        });
    }
    world.run(&Step::Push { replica: 0 });
    world.run(&Step::Replay { replica: 1 });
    world.settle_relay();
    for replica in &world.replicas {
        assert_eq!(replica.held(), Vec::new());
    }
    assert_eq!(world.replicas[0].state(), world.replicas[1].state());
}

#[test]
fn a_contact_recreated_under_a_merged_key_is_a_new_row_on_every_replica() {
    let mut world = World::new(3);
    world.run(&Step::Write {
        replica: 0,
        ops: seed(),
    });
    world.settle_peers();
    for (replica, id) in [(1, 1), (0, 0)] {
        world.run(&Step::Write {
            replica,
            ops: vec![Op::AddContact {
                id,
                email: 0,
                name: Some(replica),
            }],
        });
    }
    world.run(&Step::Exchange { from: 1, to: 0 });
    let merged = world.replicas[0].state().0;
    let merged = &merged.iter().find(|(t, _)| *t == "contacts").unwrap().1;
    assert_eq!(merged.len(), 1, "c1 merged into c0: {merged:?}");
    world.run(&Step::Write {
        replica: 0,
        ops: vec![
            Op::RecreateContact {
                id: 1,
                email: 1,
                name: None,
            },
            Op::Link {
                note: 0,
                contact: 1,
            },
        ],
    });
    world.settle_relay();
    let contacts: Vec<_> = world
        .replicas
        .iter()
        .map(|r| {
            r.state()
                .0
                .into_iter()
                .find(|(t, _)| *t == "contacts")
                .unwrap()
                .1
        })
        .collect();
    assert_eq!(contacts[0].len(), 2, "c0 and the new c1: {:?}", contacts[0]);
    assert!(contacts.iter().all(|c| *c == contacts[0]), "{contacts:#?}");
    assert!(world.references_to_merged_rows().is_empty());
    for replica in &world.replicas {
        assert!(replica.held().is_empty());
        assert!(replica.unsigned_or_invented(&world.written).is_empty());
    }
}
