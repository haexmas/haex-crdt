//! A provider that cannot sign fails the upgrade and with it the open,
//! saying why (spec 003, edge case: key unavailable; T041).

use std::sync::atomic::Ordering;

use super::super::*;
use super::sign_upgrade::{downgrade, written_by_three_origins, ITEMS, NOTES, TABLES};
use super::signed_write_errors::Flaky;
use super::{source, Fixture};

#[test]
fn a_provider_that_cannot_sign_fails_the_open() {
    let mut fx = Fixture::with_source(source(&[ITEMS, NOTES]));
    written_by_three_origins(&fx);
    downgrade(&fx, &TABLES);
    let flaky = Flaky::new(false);
    flaky.fail.store(true, Ordering::SeqCst);
    fx.config.signature_provider = flaky.clone();

    let Err(error) = Database::open(fx.config.clone()) else {
        panic!("the open must fail");
    };

    assert!(error.to_string().contains("key locked"), "{error}");
    // With the key back, the next open upgrades.
    flaky.fail.store(false, Ordering::SeqCst);
    Database::open(fx.config.clone()).unwrap();
}
