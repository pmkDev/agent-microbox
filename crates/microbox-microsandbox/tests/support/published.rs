//! The published toolchain bundles the L2 test boots (`contract`, module `toolchain_bundle`).
//! The L1 test `published_bundles` holds this list against `images/toolchain-digests.json`.

/// A pinned toolchain and what proves it in a box.
#[derive(Clone, Copy)]
pub struct Published {
    pub name: &'static str,
    pub version: &'static str,
    /// Below `images/toolchains/`. `images.yml` runs its `smoke.sh` before it publishes the bundle.
    pub directory: &'static str,
    /// One of the toolchain's programs.
    pub program: &'static str,
}

/// The pinned toolchains, in the order of `PinnedToolchains::available`. A run checks and copies
/// its own in this order too.
pub const PUBLISHED: [Published; 4] = [
    Published {
        name: "node",
        version: "22.24.0",
        directory: "node-22",
        program: "tsc",
    },
    Published {
        name: "python",
        version: "3.13.18",
        directory: "python-3.13",
        program: "python3",
    },
    Published {
        name: "rust",
        version: "1.100.1",
        directory: "rust-1.100",
        program: "cargo",
    },
    Published {
        name: "rust",
        version: "1.97.0",
        directory: "rust-1.97",
        program: "cargo",
    },
];
