//! The progress a store reports to a peer it serves stays below every group it
//! holds, and only there (spec 008).

use super::held_support::{flat, store, GrowingSource, Store};
use crate::{ColumnChange, HeldReason, ImportedGroup, ProgressVector};

const ITEMS: (&str, &str) = (
    "0001_items",
    "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, title TEXT);",
);
const TAGS: (&str, &str) = (
    "0002_tags",
    "CREATE TABLE tags (id TEXT PRIMARY KEY NOT NULL, label TEXT);",
);

fn hlc(group: &[ColumnChange]) -> &str {
    &group[0].hlc_timestamp
}

/// Whether `a` sorts before `b`.
fn before(a: &str, b: &str) -> bool {
    crate::compare_hlc_strings(a, b) == std::cmp::Ordering::Less
}

/// An origin that wrote an item, then a tag, then another item: three groups.
fn origin_with_a_tag_between_two_items() -> (Store, Vec<Vec<ColumnChange>>) {
    let origin = store(GrowingSource::with(&[ITEMS, TAGS]));
    origin.write("INSERT INTO items (id, title) VALUES ('a', 'first')");
    origin.write("INSERT INTO tags (id, label) VALUES ('t', 'red')");
    origin.write("INSERT INTO items (id, title) VALUES ('b', 'third')");
    let groups = origin.groups(&["items", "tags"]);
    assert_eq!(groups.len(), 3);
    (origin, groups)
}

#[test]
fn a_held_group_caps_its_origin_below_it() {
    let (origin, groups) = origin_with_a_tag_between_two_items();
    let relay = store(GrowingSource::with(&[ITEMS]));
    relay.db.apply_remote_changes(flat(&groups)).unwrap();
    assert_eq!(relay.held().len(), 1, "the tag waits for its table");

    let device = origin.fx.device;
    let progress = relay.db.progress().unwrap()[&device].clone();
    let served = relay.db.served_progress().unwrap()[&device].clone();
    assert_eq!(
        progress,
        hlc(&groups[2]),
        "the held group counts as received"
    );
    assert!(before(&served, hlc(&groups[1])), "below the held group");
    assert!(
        !before(&served, hlc(&groups[0])),
        "not below what applied before it"
    );
}

#[test]
fn several_held_groups_cap_below_the_oldest_and_other_origins_stay() {
    let (origin, groups) = origin_with_a_tag_between_two_items();
    origin.write("INSERT INTO tags (id, label) VALUES ('u', 'blue')");
    let groups_with_two_tags = origin.groups(&["items", "tags"]);
    let other = store(GrowingSource::with(&[ITEMS]));
    other.write("INSERT INTO items (id, title) VALUES ('o', 'other')");
    let relay = store(GrowingSource::with(&[ITEMS]));
    relay
        .db
        .apply_remote_changes(flat(&groups_with_two_tags))
        .unwrap();
    relay
        .db
        .apply_remote_changes(flat(&other.groups(&["items"])))
        .unwrap();
    assert_eq!(relay.held().len(), 2);

    let served = relay.db.served_progress().unwrap();
    assert!(before(&served[&origin.fx.device], hlc(&groups[1])));
    assert_eq!(
        served[&other.fx.device],
        relay.db.progress().unwrap()[&other.fx.device]
    );
}

#[test]
fn a_receiver_that_takes_over_the_served_progress_still_gets_the_held_group() {
    let (origin, groups) = origin_with_a_tag_between_two_items();
    let relay = store(GrowingSource::with(&[ITEMS]));
    relay.db.apply_remote_changes(flat(&groups)).unwrap();
    let receiver = store(GrowingSource::with(&[ITEMS, TAGS]));

    // The relay serves what its tables hold up to its served progress.
    let served = relay.db.served_progress().unwrap();
    let cap = served[&origin.fx.device].clone();
    let from_relay: Vec<ColumnChange> = flat(&relay.groups(&["items"]))
        .into_iter()
        .filter(|c| !before(&cap, &c.hlc_timestamp))
        .collect();
    receiver.db.begin_pull().unwrap();
    receiver.db.apply_remote_changes(from_relay).unwrap();
    receiver.db.finish_pull(&served).unwrap();

    // Then the receiver pulls from the origin, from where its progress stands.
    let asked = receiver.db.begin_pull().unwrap();
    let since = asked.get(&origin.fx.device).cloned();
    let from_origin: Vec<ColumnChange> = flat(&groups)
        .into_iter()
        .filter(|c| since.as_deref().is_none_or(|s| before(s, &c.hlc_timestamp)))
        .collect();
    receiver.db.apply_remote_changes(from_origin).unwrap();
    receiver
        .db
        .finish_pull(&origin.db.progress().unwrap())
        .unwrap();

    assert_eq!(receiver.count("SELECT COUNT(*) FROM items"), 2);
    assert_eq!(
        receiver.text("SELECT label FROM tags WHERE id = 't'"),
        Some("red".into()),
        "the group the relay held arrives"
    );
}

#[test]
fn the_cap_lifts_once_the_held_group_applies() {
    let (origin, groups) = origin_with_a_tag_between_two_items();
    let source = GrowingSource::with(&[ITEMS]);
    let relay = store(source.clone());
    relay.db.apply_remote_changes(flat(&groups)).unwrap();
    assert_ne!(
        relay.db.served_progress().unwrap(),
        relay.db.progress().unwrap()
    );

    source.add(TAGS.0, TAGS.1);
    relay.db.apply_migrations().unwrap();
    assert!(relay.held().is_empty());
    assert_eq!(
        relay.db.served_progress().unwrap()[&origin.fx.device],
        hlc(&groups[2])
    );
}

#[test]
fn the_cap_lifts_once_the_held_group_is_discarded() {
    let (_origin, groups) = origin_with_a_tag_between_two_items();
    let relay = store(GrowingSource::with(&[ITEMS]));
    relay.db.apply_remote_changes(flat(&groups)).unwrap();

    relay.db.discard_held(None, hlc(&groups[2])).unwrap();
    assert!(relay.held().is_empty());
    assert_eq!(
        relay.db.served_progress().unwrap(),
        relay.db.progress().unwrap()
    );
}

#[test]
fn a_store_that_holds_nothing_serves_its_progress() {
    let (_origin, groups) = origin_with_a_tag_between_two_items();
    let receiver = store(GrowingSource::with(&[ITEMS, TAGS]));
    receiver.db.apply_remote_changes(flat(&groups)).unwrap();
    assert!(receiver.held().is_empty());
    assert_eq!(
        receiver.db.served_progress().unwrap(),
        receiver.db.progress().unwrap()
    );
}

/// `change` as the only change of a group at `hlc`.
fn imported(change: &ColumnChange, hlc: &str) -> ImportedGroup {
    ImportedGroup {
        changes: vec![ColumnChange {
            hlc_timestamp: hlc.to_string(),
            ..change.clone()
        }],
        scope: None,
        reason: HeldReason::Policy("imported".into()),
        refetch: false,
    }
}

#[test]
fn a_held_group_with_nothing_below_it_leaves_its_origin_out() {
    let (origin, groups) = origin_with_a_tag_between_two_items();
    let relay = store(GrowingSource::with(&[ITEMS]));
    relay.db.apply_remote_changes(flat(&groups[..1])).unwrap();
    let node = hlc(&groups[0]).split_once('/').unwrap().1;
    relay
        .db
        .import_held(vec![imported(&groups[1][0], &format!("0/{node}"))])
        .unwrap();

    let served = relay.db.served_progress().unwrap();
    assert!(!served.contains_key(&origin.fx.device));
}

#[test]
fn an_origin_the_progress_lacks_stays_out() {
    let (origin, groups) = origin_with_a_tag_between_two_items();
    let relay = store(GrowingSource::with(&[ITEMS]));
    relay
        .db
        .import_held(vec![imported(&groups[1][0], hlc(&groups[1]))])
        .unwrap();
    assert!(relay.db.progress().unwrap().is_empty());
    assert_eq!(
        relay.db.served_progress().unwrap(),
        ProgressVector::new(),
        "nothing of {} is claimed",
        origin.fx.device
    );
}
