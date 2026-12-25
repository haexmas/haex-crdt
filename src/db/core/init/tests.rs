//! The first databases a process opens, all at the same moment.
//!
//! The error can occur only once per process, so the test starts this binary
//! again and again. Each run opens its databases as the first thing it does.

use std::process::{Command, Stdio};
use std::sync::Barrier;

use rusqlite::{Connection, OpenFlags};

use super::open_with_key;

/// Without the initialization in front, about 2 of 100 processes failed.
const PROCESSES: usize = 400;
const PROCESSES_AT_ONCE: usize = 8;
const OPENERS: usize = 4;
/// Threads that open a connection past this crate, as a consumer may.
const DIRECT_OPENERS: usize = 2;

#[test]
#[ignore = "run in processes of its own by the test below"]
fn opens_the_first_databases_of_the_process() {
    let start = Barrier::new(OPENERS + DIRECT_OPENERS);
    std::thread::scope(|scope| {
        for _ in 0..OPENERS {
            scope.spawn(|| {
                start.wait();
                open_with_key(":memory:", "first-open-test-key", OpenFlags::default())
                    .expect("open one of the first databases");
            });
        }
        for _ in 0..DIRECT_OPENERS {
            scope.spawn(|| {
                start.wait();
                Connection::open_in_memory().expect("open a connection directly");
            });
        }
    });
}

#[test]
fn the_first_databases_of_a_process_can_be_opened_at_once() {
    let binary = std::env::current_exe().expect("path of this test binary");
    let run = || {
        Command::new(&binary)
            .args([
                "--exact",
                "db::core::init::tests::opens_the_first_databases_of_the_process",
                "--ignored",
                "--nocapture",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start this test binary")
    };
    let mut failures = Vec::new();
    for _ in 0..PROCESSES / PROCESSES_AT_ONCE {
        let running: Vec<_> = (0..PROCESSES_AT_ONCE).map(|_| run()).collect();
        for process in running {
            let output = process.wait_with_output().expect("wait for the process");
            let said = String::from_utf8_lossy(&output.stdout);
            assert!(said.contains("running 1 test"), "the test was renamed");
            if !output.status.success() {
                failures.push(String::from_utf8_lossy(&output.stderr).into_owned());
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {PROCESSES} processes failed: {}",
        failures.len(),
        failures[0]
    );
}
