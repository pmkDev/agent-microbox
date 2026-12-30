//! Image verification (INV-02, ADR-0008): a box boots only an image whose digest is pinned in
//! this repository and whose cosign signature identity is this repository's release workflow on
//! `main`. `--dev-image` is the only exception and is refused in CI.
//!
//! The check itself sits behind [`ImageVerifier`]: L1 tests use fakes, the CLI uses
//! [`CosignVerifier`], which runs the `cosign` CLI, or an [`ImageStore`], which does so without
//! network (ADR-0015).

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;
use std::sync::Arc;

use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::events::RunId;
use crate::secrets::Redactor;

mod cosign;
mod store;

pub(crate) use cosign::verify_blob;
pub use cosign::{CosignFetcher, CosignVerifier};
pub(crate) use store::open_regular;
pub use store::{ArchiveError, FetchReport, Fetched, ImageArchive, ImageStore, StoreError};

/// A container image reference pinned by digest: `<name>@sha256:<64 hex>`, without a tag.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ImageRef {
    name: String,
    digest: String,
}

/// Why a string is not an image reference pinned by digest.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{reference}` is not an image reference pinned by digest: {reason}")]
pub struct ImageRefError {
    reference: String,
    reason: &'static str,
}

impl ImageRef {
    /// Parses `<name>@sha256:<64 lowercase hex>`. The name is a lowercase repository path (an
    /// optional registry port is allowed) and carries no tag; a reference that could be read as
    /// a command-line option is rejected.
    pub fn parse(reference: &str) -> Result<Self, ImageRefError> {
        let fail = |reason| ImageRefError {
            reference: reference.to_owned(),
            reason,
        };
        let (name, digest) = reference
            .rsplit_once('@')
            .ok_or_else(|| fail("no `@sha256:` digest"))?;
        if sha256_hex(digest).is_none() {
            return Err(fail(
                "the digest is not `sha256:` and 64 lowercase hex characters",
            ));
        }
        if !name
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        {
            return Err(fail("the name must start with a lowercase letter or digit"));
        }
        let allowed = |b: u8| {
            b.is_ascii_lowercase()
                || b.is_ascii_digit()
                || matches!(b, b'.' | b'_' | b'-' | b'/' | b':')
        };
        if !name.bytes().all(allowed) || name.split('/').any(str::is_empty) {
            return Err(fail("the name is not a lowercase repository path"));
        }
        // A colon is allowed only as the registry port, never as a tag in the last segment.
        if name
            .rsplit('/')
            .next()
            .is_some_and(|last| last.contains(':'))
        {
            return Err(fail("the name carries a tag"));
        }
        Ok(Self {
            name: name.to_owned(),
            digest: digest.to_owned(),
        })
    }

    /// The repository, e.g. `ghcr.io/pmkdev/microbox-claude`.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The manifest digest, e.g. `sha256:…`.
    pub fn digest(&self) -> &str {
        &self.digest
    }
}

impl fmt::Display for ImageRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}@{}", self.name, self.digest)
    }
}

/// The digest `hasher` came to, as lowercase hex.
pub(crate) fn hex_digest(hasher: Sha256) -> String {
    hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The hex part of `sha256:<64 lowercase hex>`; `None` for anything else.
pub(crate) fn sha256_hex(digest: &str) -> Option<&str> {
    let is_hex = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
    digest
        .strip_prefix("sha256:")
        .filter(|hex| hex.len() == 64 && hex.bytes().all(is_hex))
}

/// The digests this build may boot, by image name (`microbox-claude`, …).
///
/// The format is `image-digests.json` as the `publish` job of `.github/workflows/images.yml`
/// records it: `{"commit": "<sha>", "images": {"<name>": "<repository>@sha256:<hex>"}}`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PinnedImages {
    images: BTreeMap<String, ImageRef>,
}

/// Why a pinned-digests file was rejected.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid pinned image digests: {0}")]
pub struct PinnedImagesError(String);

/// The pinned-digests file compiled into this binary, filled from the job summary of a
/// publish by `images.yml` on `main`.
const BUILTIN_PINNED_IMAGES: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../images/image-digests.json"
));

impl PinnedImages {
    /// Parses a pinned-digests file. Unknown keys, references without a digest and names that
    /// differ from the reference's last path segment are errors.
    pub fn from_json(text: &str) -> Result<Self, PinnedImagesError> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct File {
            #[allow(dead_code)]
            commit: Option<String>,
            images: BTreeMap<String, String>,
        }
        let file: File =
            serde_json::from_str(text).map_err(|e| PinnedImagesError(e.to_string()))?;
        let mut images = BTreeMap::new();
        for (name, reference) in file.images {
            let image =
                ImageRef::parse(&reference).map_err(|e| PinnedImagesError(e.to_string()))?;
            if image.name().rsplit('/').next() != Some(name.as_str()) {
                return Err(PinnedImagesError(format!(
                    "`{name}` is pinned to `{reference}`, a different repository"
                )));
            }
            images.insert(name, image);
        }
        Ok(Self { images })
    }

    /// The digests compiled into this binary (`images/image-digests.json`).
    pub fn builtin() -> Result<Self, PinnedImagesError> {
        Self::from_json(BUILTIN_PINNED_IMAGES)
    }

    /// The pinned reference of `name`, if any.
    pub fn get(&self, name: &str) -> Option<&ImageRef> {
        self.images.get(name)
    }

    /// The pinned image names, sorted.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.images.keys().map(String::as_str)
    }
}

/// The certificate identity and OIDC issuer a signature must carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SignatureIdentity {
    identity: &'static str,
    issuer: &'static str,
}

impl SignatureIdentity {
    /// Another identity, for checking an [`ImageVerifier`] against it (the L2 wrong-identity
    /// test). It cannot reach a run: `run()` always checks [`SIGNATURE_IDENTITY`] and
    /// `RunRequest` has no identity to set (INV-02).
    pub const fn new(identity: &'static str, issuer: &'static str) -> Self {
        Self { identity, issuer }
    }

    /// The certificate identity (subject), matched exactly.
    pub fn identity(&self) -> &'static str {
        self.identity
    }

    /// The OIDC issuer, matched exactly.
    pub fn issuer(&self) -> &'static str {
        self.issuer
    }
}

/// The only signature identity a booted image may carry: the `images.yml` workflow of this
/// repository on `main`, keyless through GitHub's OIDC issuer (INV-02).
pub const SIGNATURE_IDENTITY: SignatureIdentity = SignatureIdentity {
    identity: "https://github.com/pmkDev/agent-microbox/.github/workflows/images.yml@refs/heads/main",
    issuer: "https://token.actions.githubusercontent.com",
};

/// Why a signature check did not pass. Carries a message only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifyError(String);

impl VerifyError {
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl fmt::Display for VerifyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for VerifyError {}

/// Checks the cosign signature of an image. Must fail closed: anything but a positive proof
/// that `image` (exactly this digest) is signed by `identity` is an error.
pub trait ImageVerifier: fmt::Debug + Send + Sync {
    fn verify(&self, image: &ImageRef, identity: &SignatureIdentity) -> Result<(), VerifyError>;
}

/// Which image the run asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageChoice {
    /// A pinned image by name (`microbox-claude`): booted by its pinned digest after the
    /// signature check.
    Pinned(String),
    /// `--dev-image <reference>`: booted unverified, every event is tagged, refused in CI.
    Dev(String),
}

/// Everything the run needs to pick and check its image.
#[derive(Debug, Clone)]
pub struct ImageRequest {
    pub choice: ImageChoice,
    /// The digests that may be booted.
    pub pinned: PinnedImages,
    /// The signature check.
    pub verifier: Arc<dyn ImageVerifier>,
    /// Where a pinned image is taken from. Without it, the runtime downloads the image.
    pub store: Option<ImageStore>,
    /// Whether the `CI` environment variable is set. A dev image is refused then.
    pub ci: bool,
}

/// The image a box boots, as handed to the runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BootImage {
    /// Pinned and signature-verified; the runtime boots exactly this digest.
    Verified(ImageRef),
    /// The same, from the image store: the runtime boots what `archive` holds and downloads
    /// nothing. Every byte in it was compared with the pinned digest.
    Stored {
        image: ImageRef,
        archive: ImageArchive,
    },
    /// `--dev-image`: not verified.
    Dev(String),
}

/// Why the run refused its image. No box was started.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ImageRejection {
    #[error("image `{name}` is not pinned in this build (pinned: {})", pinned_list(.pinned))]
    NotPinned { name: String, pinned: Vec<String> },
    #[error("--dev-image is refused when the CI environment variable is set (INV-02)")]
    DevImageInCi,
    #[error(
        "signature check of {image} failed: {reason}. Only images signed by {} (issuer {}) are \
         booted (INV-02)",
        SIGNATURE_IDENTITY.identity,
        SIGNATURE_IDENTITY.issuer
    )]
    SignatureInvalid { image: String, reason: String },
    #[error("{image} in the image store cannot be used: {reason} (INV-02)")]
    StoredImageInvalid { image: String, reason: String },
}

/// Why there is no image to boot.
#[derive(Debug)]
pub(crate) enum ResolveError {
    Rejected(ImageRejection),
    /// The host's own state directory failed.
    Host(String),
}

impl From<ImageRejection> for ResolveError {
    fn from(rejection: ImageRejection) -> Self {
        Self::Rejected(rejection)
    }
}

impl ImageRejection {
    /// The same rejection with every loaded secret value replaced (INV-22). Cosign's reason and
    /// the requested names are outside the CLI's control.
    pub(crate) fn redacted(self, redactor: &Redactor) -> Self {
        match self {
            ImageRejection::NotPinned { name, pinned } => ImageRejection::NotPinned {
                name: redactor.redact(&name),
                pinned: pinned.iter().map(|p| redactor.redact(p)).collect(),
            },
            ImageRejection::DevImageInCi => ImageRejection::DevImageInCi,
            ImageRejection::SignatureInvalid { image, reason } => {
                ImageRejection::SignatureInvalid {
                    image: redactor.redact(&image),
                    reason: redactor.redact(&reason),
                }
            }
            ImageRejection::StoredImageInvalid { image, reason } => {
                ImageRejection::StoredImageInvalid {
                    image: redactor.redact(&image),
                    reason: redactor.redact(&reason),
                }
            }
        }
    }
}

fn pinned_list(pinned: &[String]) -> String {
    if pinned.is_empty() {
        "none".to_owned()
    } else {
        pinned.join(", ")
    }
}

impl ImageRequest {
    /// The image as the user named it, for events.
    pub(crate) fn requested(&self) -> String {
        match &self.choice {
            ImageChoice::Pinned(name) => name.clone(),
            ImageChoice::Dev(reference) => reference.clone(),
        }
    }

    pub(crate) fn is_dev(&self) -> bool {
        matches!(self.choice, ImageChoice::Dev(_))
    }

    /// Refuses a dev image in CI. Cheap and needs no host: runs before anything else.
    pub(crate) fn admit(&self) -> Result<(), ImageRejection> {
        if self.is_dev() && self.ci {
            Err(ImageRejection::DevImageInCi)
        } else {
            Ok(())
        }
    }

    /// Resolves the pinned digest and checks its signature; a dev image passes unverified. A
    /// stored image is also compared with its digest, and copied through `state_dir`.
    pub(crate) fn resolve(
        &self,
        state_dir: &Path,
        run_id: &RunId,
    ) -> Result<BootImage, ResolveError> {
        self.admit()?;
        match &self.choice {
            ImageChoice::Dev(reference) => Ok(BootImage::Dev(reference.clone())),
            ImageChoice::Pinned(name) => {
                let image = self
                    .pinned
                    .get(name)
                    .ok_or_else(|| ImageRejection::NotPinned {
                        name: name.clone(),
                        pinned: self.pinned.names().map(str::to_owned).collect(),
                    })?;
                self.verifier
                    .verify(image, &SIGNATURE_IDENTITY)
                    .map_err(|e| ImageRejection::SignatureInvalid {
                        image: image.to_string(),
                        reason: e.to_string(),
                    })?;
                let image = image.clone();
                let Some(store) = &self.store else {
                    return Ok(BootImage::Verified(image));
                };
                match store.archive(&image, state_dir, run_id) {
                    Ok(archive) => Ok(BootImage::Stored { image, archive }),
                    Err(ArchiveError::Refused(reason)) => Err(ImageRejection::StoredImageInvalid {
                        image: image.to_string(),
                        reason,
                    }
                    .into()),
                    Err(ArchiveError::Host(e)) => Err(ResolveError::Host(format!(
                        "cannot copy {image} from the image store to {}: {e}",
                        state_dir.display()
                    ))),
                }
            }
        }
    }
}
