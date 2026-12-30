//! The image store (ADR-0015): a directory with signed agent images and toolchain bundles, filled
//! ahead of time by `microbox fetch`, from which a run takes them without any network.
//!
//! The store itself is not trusted. A run checks the signature of what it takes, offline, and
//! compares every byte it uses with the pinned digest, on every use. What it checked goes into a
//! copy without a name, so a change to the store afterwards reaches no box.

use std::collections::BTreeSet;
use std::fs::File;
use std::io::{self, BufWriter, Read, Seek, Write};
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rustix::fs::{AtFlags, CWD, FileType, Mode, OFlags, Stat};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use super::{
    ImageRef, ImageVerifier, SIGNATURE_IDENTITY, SignatureIdentity, VerifyError, cosign,
    hex_digest, sha256_hex,
};
use crate::events::{EVENT_SCHEMA_VERSION, RunId};
use crate::tar::{BLOCK, Entry, EntryKind, header_for, padding, unnamed_file};
use crate::toolchain::{BundleFetcher, MAX_MANIFEST, Scratch, remove_abandoned_below};

/// Opens a regular file: a link is not followed, and a FIFO does not block.
const REGULAR: OFlags = OFlags::RDONLY
    .union(OFlags::NOFOLLOW)
    .union(OFlags::NONBLOCK)
    .union(OFlags::CLOEXEC);
/// Where `microbox fetch` downloads to, below the store, before an image gets its place.
const PARTIAL: &str = ".partial";

/// A directory of images as `cosign save` writes them (OCI layout plus signatures), each in
/// `sha256-<hex>` after its pinned digest.
///
/// As an [`ImageVerifier`] and a [`BundleFetcher`] it is a run's only source: neither has a way
/// to the network, and what the store does not hold is refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageStore {
    dir: PathBuf,
    cosign: PathBuf,
}

/// What [`ImageStore::fetch`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fetched {
    /// Downloaded, checked and put into the store.
    New,
    /// The store already held it, and it passed the checks.
    Present,
}

impl Fetched {
    /// The stable name in the JSON summary.
    pub fn name(self) -> &'static str {
        match self {
            Self::New => "new",
            Self::Present => "present",
        }
    }
}

/// What one `microbox fetch` put into a store: for each image its name on the command line, its
/// pinned reference and what was done.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FetchReport {
    pub stored: Vec<(String, ImageRef, Fetched)>,
}

impl FetchReport {
    /// One-line JSON summary for machine callers (`microbox fetch --json`).
    pub fn summary_json(&self) -> String {
        let stored: Vec<_> = self
            .stored
            .iter()
            .map(|(name, image, fetched)| {
                serde_json::json!({
                    "name": name, "image": image.to_string(), "result": fetched.name(),
                })
            })
            .collect();
        serde_json::json!({ "schema_version": EVENT_SCHEMA_VERSION, "stored": stored }).to_string()
    }
}

/// Why an image did not get into the store.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StoreError {
    /// The image could not be downloaded or did not pass the checks of a run.
    #[error("{image} was not stored: {reason}")]
    Refused { image: String, reason: String },
    /// The store's own directory failed.
    #[error("cannot write the image store {store}: {reason}")]
    Unusable { store: String, reason: String },
}

/// The run's own, checked copy of a stored image: an OCI layout as a tar archive, in a file
/// without a name. Its index names nothing but the pinned digest.
#[derive(Debug, Clone)]
pub struct ImageArchive(Arc<File>);

impl ImageArchive {
    /// A path that opens the archive from its start, as long as this value lives.
    pub fn path(&self) -> PathBuf {
        PathBuf::from(format!("/proc/self/fd/{}", self.0.as_raw_fd()))
    }
}

/// The same archive, not an equal one.
impl PartialEq for ImageArchive {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for ImageArchive {}

/// Why no archive of a stored image could be made.
#[derive(Debug, thiserror::Error)]
pub enum ArchiveError {
    /// The image in the store is not the pinned one, or not usable.
    #[error("{0}")]
    Refused(String),
    /// The archive could not be written.
    #[error("cannot write the archive: {0}")]
    Host(#[source] io::Error),
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Manifest {
    media_type: Option<String>,
    config: Descriptor,
    layers: Vec<Descriptor>,
}

#[derive(Deserialize)]
struct Descriptor {
    digest: String,
    size: u64,
}

impl ImageStore {
    /// The store `dir`, checked with `cosign` from `PATH`.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self::with_cosign(dir, "cosign")
    }

    /// The store `dir`, checked with a specific `cosign` executable.
    pub fn with_cosign(dir: impl Into<PathBuf>, cosign: impl Into<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            cosign: cosign.into(),
        }
    }

    /// Where `image` is, or would be.
    pub fn entry(&self, image: &ImageRef) -> PathBuf {
        self.dir.join(image.digest().replace(':', "-"))
    }

    /// Puts `image` into the store with `fetcher`, unless it is there already. Either way it
    /// passed the checks a run makes; an entry that does not is replaced. Several calls at the
    /// same time are fine: an entry appears complete or not at all.
    pub fn fetch(
        &self,
        image: &ImageRef,
        fetcher: &dyn BundleFetcher,
    ) -> Result<Fetched, StoreError> {
        let unusable = |e: io::Error| StoreError::Unusable {
            store: self.dir.display().to_string(),
            reason: e.to_string(),
        };
        let entry = self.entry(image);
        if entry.exists() && self.check(image).is_ok() {
            return Ok(Fetched::Present);
        }
        let partial = self.dir.join(PARTIAL);
        // Not at `.partial`: a link there would lead outside the store.
        for (dir, flags) in [(&self.dir, OFlags::empty()), (&partial, OFlags::NOFOLLOW)] {
            writable_by_caller_only(dir, flags).map_err(unusable)?;
        }
        remove_abandoned_below(&partial).map_err(unusable)?;
        let scratch = Scratch::create(&partial, &RunId::generate()).map_err(unusable)?;
        // A store of its own, so that the new image is checked before anyone can see it here.
        let staged = Self::with_cosign(scratch.dir(), &self.cosign);
        let result = fetcher
            .fetch(image, &staged.entry(image))
            .map_err(|e| e.to_string())
            .and_then(|()| staged.check(image))
            .map_err(|reason| StoreError::Refused {
                image: image.to_string(),
                reason,
            })
            .and_then(|()| {
                make_readable(&staged.entry(image)).map_err(unusable)?;
                self.place(&staged, image).map_err(unusable)
            });
        let removed = scratch.remove().map_err(unusable);
        result.and_then(|fetched| removed.map(|()| fetched))
    }

    /// Moves the checked `image` from `staged` into this store.
    fn place(&self, staged: &Self, image: &ImageRef) -> io::Result<Fetched> {
        let entry = self.entry(image);
        if entry.symlink_metadata().is_ok() && self.check(image).is_err() {
            match std::fs::rename(&entry, staged.dir.join("replaced")) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
        match std::fs::rename(staged.entry(image), &entry) {
            Ok(()) => Ok(Fetched::New),
            // Another call was faster.
            Err(_) if self.check(image).is_ok() => Ok(Fetched::Present),
            Err(e) => Err(e),
        }
    }

    /// The checks of a run, without its copy.
    fn check(&self, image: &ImageRef) -> Result<(), String> {
        self.verify(image, &SIGNATURE_IDENTITY)
            .map_err(|e| e.to_string())?;
        write_archive(&self.entry(image), image, &mut io::sink()).map_err(|e| e.to_string())
    }

    /// Copies `image` into an archive of the run's own, comparing every byte with the pinned
    /// digest. Says nothing about the signature.
    pub fn archive(
        &self,
        image: &ImageRef,
        state_dir: &Path,
        run_id: &RunId,
    ) -> Result<ImageArchive, ArchiveError> {
        let file =
            unnamed_file(state_dir, &format!("image-{run_id}.tar")).map_err(ArchiveError::Host)?;
        let mut out = BufWriter::new(file);
        write_archive(&self.entry(image), image, &mut out)?;
        let mut file = out
            .into_inner()
            .map_err(|e| ArchiveError::Host(e.into_error()))?;
        file.rewind().map_err(ArchiveError::Host)?;
        Ok(ImageArchive(Arc::new(file)))
    }
}

impl ImageVerifier for ImageStore {
    /// The offline signature check: the signature next to the image, against the Sigstore keys
    /// compiled into this binary.
    fn verify(&self, image: &ImageRef, identity: &SignatureIdentity) -> Result<(), VerifyError> {
        let entry = self.entry(image);
        if !entry.is_dir() {
            return Err(VerifyError::new(format!(
                "it is not in the image store {}; `microbox fetch` puts it there",
                self.dir.display()
            )));
        }
        only_regular_files(&entry)
            .map_err(|e| VerifyError::new(format!("cannot read it in the image store: {e}")))?;
        cosign::verify_stored(&self.cosign, &entry, image, identity)
    }
}

impl BundleFetcher for ImageStore {
    /// Copies the manifest and the layers of `bundle` into `dir`. The caller compares the copy
    /// with the pinned digest; here only the manifest is, because it says what to copy.
    fn fetch(&self, bundle: &ImageRef, dir: &Path) -> Result<(), VerifyError> {
        let entry = self.entry(bundle);
        let (json, manifest) = read_manifest(&entry, bundle).map_err(VerifyError::new)?;
        let blobs = dir.join("blobs/sha256");
        let cannot_write =
            |e: io::Error| VerifyError::new(format!("cannot copy it from the image store: {e}"));
        std::fs::create_dir_all(&blobs).map_err(cannot_write)?;
        let manifest_hex = sha256_hex(bundle.digest()).unwrap_or_default();
        std::fs::write(blobs.join(manifest_hex), json).map_err(cannot_write)?;
        for layer in &manifest.layers {
            let (hex, file) = open_blob(&entry, &layer.digest).map_err(VerifyError::new)?;
            let mut copy = File::create(blobs.join(hex)).map_err(cannot_write)?;
            // No more than it should have: the store decides nothing about the space it takes.
            io::copy(&mut file.take(layer.size), &mut copy).map_err(cannot_write)?;
        }
        Ok(())
    }
}

/// Writes `image`, found in the OCI layout `dir`, to `out` as a tar archive of an OCI layout.
/// The manifest must have the pinned digest, and the config and every layer the digest and the
/// size the manifest names: so the pinned digest decides every byte.
fn write_archive(dir: &Path, image: &ImageRef, out: &mut dyn Write) -> Result<(), ArchiveError> {
    let (json, manifest) = read_manifest(dir, image).map_err(ArchiveError::Refused)?;
    let index = serde_json::json!({
        "schemaVersion": 2,
        "mediaType": "application/vnd.oci.image.index.v1+json",
        "manifests": [{
            "mediaType": manifest.media_type.as_deref()
                .unwrap_or("application/vnd.oci.image.manifest.v1+json"),
            "digest": image.digest(),
            "size": json.len(),
        }],
    });
    let blob_path = |hex: &str| Path::new("blobs/sha256").join(hex);
    let manifest_hex = sha256_hex(image.digest()).unwrap_or_default();
    for (path, content) in [
        (
            "oci-layout".into(),
            &br#"{"imageLayoutVersion":"1.0.0"}"#[..],
        ),
        ("index.json".into(), index.to_string().as_bytes()),
        (blob_path(manifest_hex), &json),
    ] {
        write_entry(out, path, content.len() as u64, |out| {
            out.write_all(content)
        })
        .map_err(ArchiveError::Host)?;
    }
    // An image can name the same layer more than once.
    let mut written = BTreeSet::new();
    for blob in std::iter::once(&manifest.config).chain(&manifest.layers) {
        if !written.insert(&blob.digest) {
            continue;
        }
        let (hex, mut file) = open_blob(dir, &blob.digest).map_err(ArchiveError::Refused)?;
        let mut refused = None;
        write_entry(out, blob_path(hex), blob.size, |out| {
            refused = copy_blob(&mut file, blob, hex, out)?.err();
            Ok(())
        })
        .map_err(ArchiveError::Host)?;
        if let Some(reason) = refused {
            return Err(ArchiveError::Refused(reason));
        }
    }
    out.write_all(&[0; 2 * BLOCK]).map_err(ArchiveError::Host)?;
    out.flush().map_err(ArchiveError::Host)
}

/// One file of a tar archive; `content` writes its `size` bytes.
fn write_entry(
    out: &mut dyn Write,
    rel: PathBuf,
    size: u64,
    content: impl FnOnce(&mut dyn Write) -> io::Result<()>,
) -> io::Result<()> {
    let kind = EntryKind::File {
        size,
        executable: false,
    };
    out.write_all(&header_for(&Entry { rel, kind })?)?;
    content(out)?;
    out.write_all(&vec![0; padding(size)])
}

/// Copies `file` to `out` if it is `blob`. Outer error: `out` failed. Inner error: it is not.
fn copy_blob(
    file: &mut File,
    blob: &Descriptor,
    hex: &str,
    out: &mut dyn Write,
) -> io::Result<Result<(), String>> {
    let mut hasher = Sha256::new();
    let mut bytes = 0;
    let mut buf = vec![0u8; 256 * 1024];
    // One byte more than it should have shows that it is too long.
    let mut content = file.take(blob.size.saturating_add(1));
    loop {
        let n = match content.read(&mut buf) {
            Ok(n) => n,
            Err(e) => return Ok(Err(format!("cannot read blob {}: {e}", blob.digest))),
        };
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        out.write_all(&buf[..n])?;
        bytes += n as u64;
    }
    Ok(if bytes == blob.size && hex_digest(hasher) == hex {
        Ok(())
    } else {
        Err(changed(&blob.digest))
    })
}

/// The manifest of `image` in the OCI layout `dir`, compared with the pinned digest.
fn read_manifest(dir: &Path, image: &ImageRef) -> Result<(Vec<u8>, Manifest), String> {
    let (hex, file) = open_blob(dir, image.digest())?;
    let mut json = Vec::new();
    file.take(MAX_MANIFEST)
        .read_to_end(&mut json)
        .map_err(|e| format!("cannot read its manifest: {e}"))?;
    if hex_digest(Sha256::new_with_prefix(&json)) != hex {
        return Err(changed(image.digest()));
    }
    let manifest = serde_json::from_slice(&json)
        .map_err(|e| format!("its manifest is not that of one image: {e}"))?;
    Ok((json, manifest))
}

fn changed(digest: &str) -> String {
    format!("blob {digest} in the image store has another content: it was changed or is damaged")
}

/// Opens the blob `digest` of the OCI layout `dir`, and gives the hex part of its digest.
fn open_blob<'a>(dir: &Path, digest: &'a str) -> Result<(&'a str, File), String> {
    // Validated before it becomes part of a path.
    let hex = sha256_hex(digest)
        .ok_or_else(|| format!("`{}` is not a sha256 digest", digest.escape_debug()))?;
    let fail = |e: io::Error| format!("cannot read blob {digest} in the image store: {e}");
    let file = open_regular(&dir.join("blobs/sha256").join(hex)).map_err(fail)?;
    Ok((hex, file))
}

/// Opens `path` for reading if it is a regular file: a link is not followed, and a FIFO does not
/// block the run.
pub(crate) fn open_regular(path: &Path) -> io::Result<File> {
    let file = File::from(rustix::fs::open(path, REGULAR, Mode::empty())?);
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("not a regular file"));
    }
    Ok(file)
}

/// Creates `dir` if it is missing, and fails if another user could change what is in it. A fetch
/// writes, renames and deletes below it by path, and cosign follows links there: whoever can put
/// one in place would turn that against other files of the caller.
fn writable_by_caller_only(dir: &Path, flags: OFlags) -> io::Result<()> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o755)
        .create(dir)?;
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | flags;
    let stat = rustix::fs::fstat(rustix::fs::open(dir, flags, Mode::empty())?)?;
    let others = Mode::WGRP | Mode::WOTH;
    let problem = if stat.st_uid != rustix::process::geteuid().as_raw() {
        "belongs to another user"
    } else if Mode::from_raw_mode(stat.st_mode).intersects(others) {
        "can be written by other users; `chmod go-w` it"
    } else {
        return Ok(());
    };
    Err(io::Error::other(format!("{} {problem}", dir.display())))
}

/// Lets every user read the new entry `dir`: cosign writes layers for its own user only, and the
/// one who fills a store need not be the one who runs boxes. An image is public. It goes through
/// open files and never through a link of either kind, so it reaches no other file of the caller.
fn make_readable(dir: &Path) -> io::Result<()> {
    each_file(&open_dir(CWD, dir)?, &|file, stat| {
        let is_dir = FileType::from_raw_mode(stat.st_mode) == FileType::Directory;
        if !is_dir && stat.st_nlink != 1 {
            return Err(io::Error::other("a file in it has a second name"));
        }
        let mode = Mode::from_raw_mode(if is_dir { 0o755 } else { 0o644 });
        Ok(rustix::fs::fchmod(file, mode)?)
    })
}

/// Fails unless the entry `dir` holds only directories and regular files that can be read.
/// cosign reads all of them, and a FIFO would hold it until its timeout.
fn only_regular_files(dir: &Path) -> io::Result<()> {
    each_file(&open_dir(CWD, dir)?, &|_, _| Ok(()))
}

fn open_dir(parent: impl AsFd, name: impl rustix::path::Arg) -> io::Result<OwnedFd> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    Ok(rustix::fs::openat(parent, name, flags, Mode::empty())?)
}

/// Calls `visit` with the open `dir` and everything below it. Anything but a directory or a
/// regular file is an error.
fn each_file(dir: &OwnedFd, visit: &dyn Fn(&OwnedFd, &Stat) -> io::Result<()>) -> io::Result<()> {
    visit(dir, &rustix::fs::fstat(dir)?)?;
    for entry in rustix::fs::Dir::read_from(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        if matches!(name.to_bytes(), b"." | b"..") {
            continue;
        }
        let found = rustix::fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)?;
        match FileType::from_raw_mode(found.st_mode) {
            FileType::Directory => each_file(&open_dir(dir, name)?, visit)?,
            FileType::RegularFile => {
                let file = rustix::fs::openat(dir, name, REGULAR, Mode::empty())?;
                visit(&file, &rustix::fs::fstat(&file)?)?;
            }
            _ => {
                return Err(io::Error::other(format!(
                    "`{}` is neither a file nor a directory",
                    name.to_string_lossy().escape_debug()
                )));
            }
        }
    }
    Ok(())
}
