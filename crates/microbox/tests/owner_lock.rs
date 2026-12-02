//! L1: ownership locks of per-run host state (INV-23, INV-42). State whose lock a live owner
//! holds is never taken for a leftover; state of a dead owner is.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use microbox::OwnerLock;
use support::TempDir;

#[test]
fn state_a_live_owner_holds_cannot_be_claimed() {
    let dir = TempDir::new("ol-live");
    let path = dir.path().join("x.lock");
    let _owner = OwnerLock::create(&path).unwrap();

    assert!(OwnerLock::claim_abandoned(&path).unwrap().is_none());
}

#[test]
fn state_whose_owner_is_gone_can_be_claimed_and_released() {
    let dir = TempDir::new("ol-gone");
    let path = dir.path().join("x.lock");
    // The kernel drops the lock when the owner's file is closed (process death included).
    drop(OwnerLock::create(&path).unwrap());

    let claimed = OwnerLock::claim_abandoned(&path).unwrap().unwrap();
    claimed.release().unwrap();

    assert!(!path.exists());
}

#[test]
fn state_without_a_lock_file_counts_as_abandoned() {
    let dir = TempDir::new("ol-missing");
    let path = dir.path().join("x.lock");

    let claimed = OwnerLock::claim_abandoned(&path).unwrap();

    assert!(claimed.is_some());
}

#[test]
fn an_owner_cannot_create_a_lock_that_already_exists() {
    let dir = TempDir::new("ol-exists");
    let path = dir.path().join("x.lock");
    std::fs::write(&path, "").unwrap();

    assert!(OwnerLock::create(&path).is_err());
}
