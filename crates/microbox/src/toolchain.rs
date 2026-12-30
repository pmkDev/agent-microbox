//! Toolchain bundles (INV-04, ADR-0013): one language's tools in one exact version, copied into
//! a box next to the workspace.
//!
//! A bundle is an OCI image with one gzip layer, published and signed like the agent images and
//! pinned by digest in this repository. A run names the toolchain; which bytes that means is
//! decided here only. The host checks the signature, fetches the bundle, compares every byte it
//! uses with the pinned digest and hands the runtime an open file: all of that before a box
//! starts. There is no host mount (INV-30).

use std::collections::BTreeMap;
use std::fmt;
use std::fs::File;
use std::io::{self, Read, Seek};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::events::RunId;
use crate::image::{
    ImageRef, ImageVerifier, SIGNATURE_IDENTITY, VerifyError, hex_digest, sha256_hex,
};
use crate::owner_lock::OwnerLock;
use crate::secrets::Redactor;

/// The repository name of a bundle is this prefix and the toolchain's name.
const REPOSITORY_PREFIX: &str = "microbox-toolchain-";
/// The media types of a gzip layer: OCI and Docker.
const GZIP_LAYERS: [&str; 2] = [
    "application/vnd.oci.image.layer.v1.tar+gzip",
    "application/vnd.docker.image.rootfs.diff.tar.gzip",
];
/// The largest manifest that is read; a real one is about 1 KiB.
pub(crate) const MAX_MANIFEST: u64 = 1024 * 1024;

/// A toolchain by name and exact version, written `python@3.13.18`. It never says where the
/// bytes come from.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Toolchain {
    name: String,
    version: String,
}

impl Toolchain {
    /// Both parts also name a directory in the box, so they are plain words: the name is
    /// lowercase letters, digits and inner `-`; the version is letters, digits and inner `.`,
    /// `-`, `+` or `_`, without `..`.
    pub fn new(name: &str, version: &str) -> Result<Self, String> {
        let is_word = |s: &str, inner: &str, letter: fn(u8) -> bool| {
            let edge = |b: Option<u8>| b.is_some_and(letter);
            s.len() <= 64
                && edge(s.bytes().next())
                && edge(s.bytes().last())
                && s.bytes()
                    .all(|b| letter(b) || inner.as_bytes().contains(&b))
        };
        if !is_word(name, "-", |b| b.is_ascii_lowercase() || b.is_ascii_digit()) {
            return Err(format!(
                "toolchain name `{}` must be lowercase letters, digits and inner `-`",
                name.escape_debug()
            ));
        }
        if !is_word(version, ".-+_", |b| b.is_ascii_alphanumeric()) || version.contains("..") {
            return Err(format!(
                "version `{}` of toolchain `{name}` is not an exact version such as `3.13.18`",
                version.escape_debug()
            ));
        }
        Ok(Self {
            name: name.to_owned(),
            version: version.to_owned(),
        })
    }

    /// Parses `<name>@<version>`.
    pub fn parse(text: &str) -> Result<Self, String> {
        let (name, version) = text.split_once('@').ok_or_else(|| {
            format!(
                "`{}` is not a toolchain: give `<name>@<version>`",
                text.escape_debug()
            )
        })?;
        Self::new(name, version)
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn version(&self) -> &str {
        &self.version
    }
}

impl fmt::Display for Toolchain {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}@{}", self.name, self.version)
    }
}

/// The toolchain bundles this build may copy into a box.
///
/// The format is `toolchain-digests.json`: `{"commit": "<sha>", "toolchains": {"<name>":
/// {"<version>": "<registry>/microbox-toolchain-<name>@sha256:<hex>"}}}`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PinnedToolchains {
    bundles: BTreeMap<Toolchain, ImageRef>,
}

/// Why a pinned-toolchains file was rejected.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid pinned toolchain digests: {0}")]
pub struct PinnedToolchainsError(String);

const BUILTIN_PINNED_TOOLCHAINS: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../images/toolchain-digests.json"
));

impl PinnedToolchains {
    /// Parses a pinned-toolchains file. Unknown keys, references without a digest and
    /// repositories that do not belong to the toolchain's name are errors.
    pub fn from_json(text: &str) -> Result<Self, PinnedToolchainsError> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct PinFile {
            #[allow(dead_code)]
            commit: Option<String>,
            toolchains: BTreeMap<String, BTreeMap<String, String>>,
        }
        let file: PinFile =
            serde_json::from_str(text).map_err(|e| PinnedToolchainsError(e.to_string()))?;
        let mut bundles = BTreeMap::new();
        for (name, versions) in file.toolchains {
            for (version, reference) in versions {
                let toolchain = Toolchain::new(&name, &version).map_err(PinnedToolchainsError)?;
                let image = ImageRef::parse(&reference)
                    .map_err(|e| PinnedToolchainsError(e.to_string()))?;
                let repository = image.name().rsplit('/').next().unwrap_or_default();
                if repository.strip_prefix(REPOSITORY_PREFIX) != Some(name.as_str()) {
                    return Err(PinnedToolchainsError(format!(
                        "`{toolchain}` is pinned to `{reference}`, not to a repository \
                         `{REPOSITORY_PREFIX}{name}`"
                    )));
                }
                bundles.insert(toolchain, image);
            }
        }
        Ok(Self { bundles })
    }

    /// The bundles compiled into this binary (`images/toolchain-digests.json`).
    pub fn builtin() -> Result<Self, PinnedToolchainsError> {
        Self::from_json(BUILTIN_PINNED_TOOLCHAINS)
    }

    /// The pinned bundle of `toolchain`, if any.
    pub fn get(&self, toolchain: &Toolchain) -> Option<&ImageRef> {
        self.bundles.get(toolchain)
    }

    /// The pinned toolchains, sorted.
    pub fn available(&self) -> impl Iterator<Item = &Toolchain> {
        self.bundles.keys()
    }
}

/// Fetches a signed image, a toolchain bundle or for an image store also an agent image, from its
/// registry or from an [`ImageStore`](crate::ImageStore).
pub trait BundleFetcher: fmt::Debug + Send + Sync {
    /// Writes the image `bundle` into the new directory `dir` in the OCI image layout: every
    /// blob as `blobs/sha256/<hex>`. Nothing written there is trusted; the run compares what it
    /// uses with the pinned digest.
    fn fetch(&self, bundle: &ImageRef, dir: &Path) -> Result<(), VerifyError>;
}

/// Where a run's toolchains come from. The caller of a run picks toolchains by name and version
/// in the policy, never here.
#[derive(Debug, Clone)]
pub struct ToolchainSupply {
    /// The bundles that may be used.
    pub pinned: PinnedToolchains,
    /// The signature check, against [`SIGNATURE_IDENTITY`] like the agent image's.
    pub verifier: Arc<dyn ImageVerifier>,
    pub fetcher: Arc<dyn BundleFetcher>,
}

/// Why the run refused a toolchain. No box was started.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ToolchainRejection {
    #[error(
        "toolchain `{toolchain}` is not available in this build (available: {})",
        if .available.is_empty() { "none".to_owned() } else { .available.join(", ") }
    )]
    NotAvailable {
        toolchain: String,
        available: Vec<String>,
    },
    #[error(
        "signature check of toolchain `{toolchain}` ({bundle}) failed: {reason}. Only bundles \
         signed by {} (issuer {}) are used (INV-04)",
        SIGNATURE_IDENTITY.identity(),
        SIGNATURE_IDENTITY.issuer()
    )]
    SignatureInvalid {
        toolchain: String,
        bundle: String,
        reason: String,
    },
    #[error("toolchain `{toolchain}` ({bundle}) cannot be used: {reason} (INV-04)")]
    BundleInvalid {
        toolchain: String,
        bundle: String,
        reason: String,
    },
}

impl ToolchainRejection {
    /// The toolchain that was refused, `<name>@<version>`.
    pub fn toolchain(&self) -> &str {
        match self {
            Self::NotAvailable { toolchain, .. }
            | Self::SignatureInvalid { toolchain, .. }
            | Self::BundleInvalid { toolchain, .. } => toolchain,
        }
    }

    /// The same rejection with every loaded secret value replaced (INV-22): a reason can quote
    /// what cosign or a registry said.
    pub(crate) fn redacted(mut self, redactor: &Redactor) -> Self {
        if let Self::SignatureInvalid { reason, .. } | Self::BundleInvalid { reason, .. } =
            &mut self
        {
            *reason = redactor.redact(reason);
        }
        self
    }
}

/// Why the toolchains of a run could not be made ready.
#[derive(Debug)]
pub(crate) enum FetchError {
    Rejected(ToolchainRejection),
    /// The host's own state directory failed.
    Host(String),
}

/// A bundle whose signature and digest were checked, ready to be copied into a box.
#[derive(Debug)]
pub(crate) struct VerifiedBundle {
    pub(crate) toolchain: Toolchain,
    pub(crate) image: ImageRef,
    /// The gzip tar archive, at its start. The file has no name any more, so nothing can
    /// replace it after the check.
    pub(crate) archive: File,
    /// Size of the archive.
    pub(crate) bytes: u64,
}

impl ToolchainSupply {
    /// The pinned bundle of each of `toolchains`. Needs nothing of the host.
    pub(crate) fn select<'a>(
        &self,
        toolchains: impl Iterator<Item = &'a Toolchain>,
    ) -> Result<Vec<(Toolchain, ImageRef)>, ToolchainRejection> {
        toolchains
            .map(|toolchain| match self.pinned.get(toolchain) {
                Some(image) => Ok((toolchain.clone(), image.clone())),
                None => Err(ToolchainRejection::NotAvailable {
                    toolchain: toolchain.to_string(),
                    available: self.pinned.available().map(ToString::to_string).collect(),
                }),
            })
            .collect()
    }

    /// Checks the signature of each selected bundle, fetches it and compares it with its pinned
    /// digest. The files go through `<state_dir>/toolchains/<run_id>`, which is gone again when
    /// this returns ([`remove_abandoned`] covers a killed run).
    pub(crate) fn fetch(
        &self,
        selected: Vec<(Toolchain, ImageRef)>,
        state_dir: &Path,
        run_id: &RunId,
    ) -> Result<Vec<VerifiedBundle>, FetchError> {
        if selected.is_empty() {
            return Ok(Vec::new());
        }
        let parent = scratch_parent(state_dir);
        let scratch = Scratch::create(&parent, run_id)
            .map_err(|e| FetchError::Host(format!("cannot prepare {}: {e}", parent.display())))?;
        let bundles = selected
            .into_iter()
            .enumerate()
            .map(|(n, (toolchain, image))| {
                self.fetch_one(toolchain, image, &scratch.dir.join(n.to_string()))
            })
            .collect::<Result<Vec<_>, _>>()
            .map_err(FetchError::Rejected);
        let removed = scratch.remove();
        let bundles = bundles?;
        removed.map_err(|e| FetchError::Host(format!("cannot remove fetched toolchains: {e}")))?;
        Ok(bundles)
    }

    fn fetch_one(
        &self,
        toolchain: Toolchain,
        image: ImageRef,
        dir: &Path,
    ) -> Result<VerifiedBundle, ToolchainRejection> {
        self.verifier
            .verify(&image, &SIGNATURE_IDENTITY)
            .map_err(|e| ToolchainRejection::SignatureInvalid {
                toolchain: toolchain.to_string(),
                bundle: image.to_string(),
                reason: e.to_string(),
            })?;
        let opened = self
            .fetcher
            .fetch(&image, dir)
            .map_err(|e| e.to_string())
            .and_then(|()| open_archive(&image, dir));
        match opened {
            Ok((archive, bytes)) => Ok(VerifiedBundle {
                toolchain,
                image,
                archive,
                bytes,
            }),
            Err(reason) => Err(ToolchainRejection::BundleInvalid {
                toolchain: toolchain.to_string(),
                bundle: image.to_string(),
                reason,
            }),
        }
    }
}

/// The one gzip layer of `image` in the OCI layout `dir`, and its size. The manifest must hash
/// to the pinned digest and the layer to the digest the manifest names, so the pinned digest
/// decides every byte.
fn open_archive(image: &ImageRef, dir: &Path) -> Result<(File, u64), String> {
    #[derive(Deserialize)]
    struct Manifest {
        layers: Vec<Layer>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Layer {
        media_type: String,
        digest: String,
    }
    let (manifest, _) = open_blob(dir, image.digest())?;
    let mut json = Vec::new();
    manifest
        .take(MAX_MANIFEST)
        .read_to_end(&mut json)
        .map_err(|e| format!("cannot read its manifest: {e}"))?;
    let manifest: Manifest = serde_json::from_slice(&json)
        .map_err(|e| format!("its manifest is not that of one image: {e}"))?;
    match manifest.layers.as_slice() {
        [layer] if GZIP_LAYERS.contains(&layer.media_type.as_str()) => {
            open_blob(dir, &layer.digest)
        }
        [layer] => Err(format!(
            "its layer is `{}`, not a gzip tar archive",
            layer.media_type.escape_debug()
        )),
        layers => Err(format!("it has {} layers, not one", layers.len())),
    }
}

/// Opens the blob `digest` of the OCI layout `dir` and checks its content against the digest.
/// Returns the file at its start, and its size.
fn open_blob(dir: &Path, digest: &str) -> Result<(File, u64), String> {
    // Validated before it becomes part of a path.
    let hex = sha256_hex(digest)
        .ok_or_else(|| format!("`{}` is not a sha256 digest", digest.escape_debug()))?;
    let fail = |e: io::Error| format!("cannot read blob {digest}: {e}");
    let mut file = File::open(dir.join("blobs/sha256").join(hex)).map_err(fail)?;
    let mut hasher = Sha256::new();
    let mut bytes = 0;
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf).map_err(fail)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        bytes += n as u64;
    }
    let found = hex_digest(hasher);
    if found != hex {
        return Err(format!(
            "blob {digest} has the content of sha256:{found}: it was changed"
        ));
    }
    file.rewind().map_err(fail)?;
    Ok((file, bytes))
}

/// Where runs fetch bundles into, a directory each.
fn scratch_parent(state_dir: &Path) -> PathBuf {
    state_dir.join("toolchains")
}

/// Removes what killed runs fetched: every directory whose lock file no live run holds
/// (INV-42). Every run calls it, also one without a toolchain.
pub(crate) fn remove_abandoned(state_dir: &Path) -> io::Result<()> {
    remove_abandoned_below(&scratch_parent(state_dir))
}

/// Removes every [`Scratch`] below `parent` whose process is gone. One that cannot be removed
/// stops every later call, so the error says what to delete.
pub(crate) fn remove_abandoned_below(parent: &Path) -> io::Result<()> {
    let entries = match std::fs::read_dir(parent) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    for entry in entries {
        let name = entry?.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let id = name.strip_suffix(".lock").unwrap_or(name);
        if !RunId::is_well_formed(id) {
            continue;
        }
        let (dir, lock) = (parent.join(id), parent.join(format!("{id}.lock")));
        if id == name {
            // The lock comes before the directory and goes after it. A directory without one was
            // made again by the cosign of a killed process, which outlives it.
            if !lock.exists() {
                match std::fs::remove_dir_all(&dir) {
                    Err(e) if e.kind() != io::ErrorKind::NotFound => {
                        return Err(by_hand(&dir.display().to_string(), e));
                    }
                    _ => {}
                }
            }
            continue;
        }
        let both = format!("{} and {}", dir.display(), lock.display());
        let claimed = OwnerLock::claim_abandoned(&lock).map_err(|e| by_hand(&both, e))?;
        if let Some(lock) = claimed {
            let dir = dir.clone();
            Scratch { dir, lock }
                .remove()
                .map_err(|e| by_hand(&both, e))?;
        }
    }
    Ok(())
}

/// The error for a leftover that only the user can remove.
fn by_hand(what: &str, e: io::Error) -> io::Error {
    io::Error::new(
        e.kind(),
        format!("cannot remove a leftover, delete {what} by hand: {e}"),
    )
}

/// A directory for what lives only as long as its owner (a fetch, a demo), owned through a lock file.
pub(crate) struct Scratch {
    dir: PathBuf,
    lock: OwnerLock,
}

impl Scratch {
    /// Creates `<parent>/<run_id>`.
    pub(crate) fn create(parent: &Path, run_id: &RunId) -> io::Result<Self> {
        private_dir(parent)?;
        let lock = OwnerLock::create(&parent.join(format!("{run_id}.lock")))?;
        let dir = parent.join(run_id.as_str());
        private_dir(&dir)?;
        Ok(Self { dir, lock })
    }

    pub(crate) fn dir(&self) -> &Path {
        &self.dir
    }

    pub(crate) fn remove(self) -> io::Result<()> {
        match std::fs::remove_dir_all(&self.dir) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => self.lock.release(),
        }
    }
}

/// Creates `dir` (and missing parents), readable by the CLI user only.
pub(crate) fn private_dir(dir: &Path) -> io::Result<()> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
}
