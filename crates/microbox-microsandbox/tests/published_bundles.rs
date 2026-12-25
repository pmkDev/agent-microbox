//! L1 (INV-04): every pinned toolchain bundle is one the L2 test boots. A pin added to
//! `images/toolchain-digests.json` alone would otherwise never run in a box. No KVM needed.

#![allow(clippy::unwrap_used, clippy::expect_used)]

#[allow(dead_code)] // The L2 test also reads where each bundle lies and what it brings.
#[path = "support/published.rs"]
mod published;

use microbox::{PinnedToolchains, Toolchain};

#[test]
fn the_l2_test_boots_exactly_the_pinned_toolchain_bundles() {
    let pins = PinnedToolchains::builtin().unwrap();
    let pinned: Vec<String> = pins.available().map(Toolchain::to_string).collect();
    let booted: Vec<String> = published::PUBLISHED
        .iter()
        .map(|b| format!("{}@{}", b.name, b.version))
        .collect();
    assert_eq!(
        pinned, booted,
        "images/toolchain-digests.json (left) and PUBLISHED in tests/support/published.rs \
         (right) differ"
    );
}
