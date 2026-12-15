//! The default `SignatureProvider::sign_columns` (spec 009, US2, FR-006):
//! in order, on the calling thread below the threshold, on several threads
//! above it, with the error of the earliest failing part.

use std::collections::HashSet;
use std::sync::Mutex;
use std::thread::{self, ThreadId};

use serde_json::Value as JsonValue;

use crate::error::{Error, Result};
use crate::signature::{AuthorId, SignatureProvider, Verdict, PARALLEL_SIGNING_THRESHOLD};

/// Signs a preimage as its own bytes reversed, notes the signing thread and
/// fails for the preimages it is told to.
struct Probe {
    threads: Mutex<Vec<ThreadId>>,
    fail: Vec<usize>,
}

impl Probe {
    fn new(fail: Vec<usize>) -> Self {
        Probe {
            threads: Mutex::new(Vec::new()),
            fail,
        }
    }

    fn threads(&self) -> HashSet<ThreadId> {
        self.threads.lock().unwrap().iter().copied().collect()
    }
}

fn preimage(n: usize) -> Vec<u8> {
    n.to_string().into_bytes()
}

impl SignatureProvider for Probe {
    fn sign_column(&self, preimage: &[u8]) -> Result<Vec<u8>> {
        self.threads.lock().unwrap().push(thread::current().id());
        let n: usize = std::str::from_utf8(preimage).unwrap().parse().unwrap();
        if self.fail.contains(&n) {
            return Err(Error::consumer(format!("column {n}")));
        }
        Ok(preimage.iter().rev().copied().collect())
    }
    fn verify_column(&self, _preimage: &[u8], _sig: &JsonValue) -> Verdict {
        Verdict::Valid
    }
    fn author_id(&self) -> AuthorId {
        AuthorId::anonymous()
    }
}

fn cores() -> usize {
    thread::available_parallelism().map_or(1, |n| n.get())
}

#[test]
fn many_preimages_are_signed_in_order() {
    let probe = Probe::new(Vec::new());
    let preimages: Vec<Vec<u8>> = (0..10_000).map(preimage).collect();
    let signatures = probe.sign_columns(&preimages).unwrap();
    assert_eq!(signatures.len(), preimages.len());
    for (preimage, signature) in preimages.iter().zip(&signatures) {
        assert_eq!(signature, &probe.sign_column(preimage).unwrap());
    }
}

#[test]
fn a_few_preimages_are_signed_on_the_calling_thread() {
    let probe = Probe::new(Vec::new());
    let preimages: Vec<Vec<u8>> = (0..PARALLEL_SIGNING_THRESHOLD - 1).map(preimage).collect();
    probe.sign_columns(&preimages).unwrap();
    assert_eq!(probe.threads(), HashSet::from([thread::current().id()]));
}

#[test]
fn many_preimages_are_signed_on_several_threads() {
    let probe = Probe::new(Vec::new());
    let preimages: Vec<Vec<u8>> = (0..PARALLEL_SIGNING_THRESHOLD).map(preimage).collect();
    probe.sign_columns(&preimages).unwrap();
    let threads = probe.threads();
    if cores() > 1 {
        assert!(threads.len() > 1, "{threads:?}");
        assert!(!threads.contains(&thread::current().id()));
    } else {
        assert_eq!(threads, HashSet::from([thread::current().id()]));
    }
}

#[test]
fn the_error_of_the_earliest_failing_part_is_returned() {
    let count = 10_000;
    let probe = Probe::new(vec![count - 1, 7]);
    let preimages: Vec<Vec<u8>> = (0..count).map(preimage).collect();
    let err = probe.sign_columns(&preimages).unwrap_err();
    assert_eq!(err.to_string(), Error::consumer("column 7").to_string());
}

/// Fails for one preimage and panics for another, later one.
struct FailThenPanic;

impl SignatureProvider for FailThenPanic {
    fn sign_column(&self, preimage: &[u8]) -> Result<Vec<u8>> {
        match std::str::from_utf8(preimage).unwrap() {
            "3" => Err(Error::consumer("column 3")),
            "9999" => panic!("a later part panics"),
            _ => Ok(preimage.to_vec()),
        }
    }
    fn verify_column(&self, _preimage: &[u8], _sig: &JsonValue) -> Verdict {
        Verdict::Valid
    }
    fn author_id(&self) -> AuthorId {
        AuthorId::anonymous()
    }
}

#[test]
fn an_earlier_error_wins_over_a_later_panic() {
    if cores() == 1 {
        return;
    }
    let preimages: Vec<Vec<u8>> = (0..10_000).map(preimage).collect();
    let err = FailThenPanic.sign_columns(&preimages).unwrap_err();
    assert_eq!(err.to_string(), Error::consumer("column 3").to_string());
}

#[test]
fn a_panic_without_an_earlier_error_is_resumed() {
    if cores() == 1 {
        return;
    }
    let preimages: Vec<Vec<u8>> = (4..10_000).map(preimage).collect();
    let outcome = std::panic::catch_unwind(|| FailThenPanic.sign_columns(&preimages));
    assert!(outcome.is_err());
}
