//! L1: the image store (ADR-0015). A run with a store takes the agent image and the toolchains
//! from it, checks the signature offline and every byte against the pinned digest (INV-02,
//! INV-04), and refuses the rest. `cosign` is a stand-in that accepts or refuses; that the real
//! one refuses a changed signature without network is proven by L2 (`binary_l2`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use microbox::{
    BootImage, BundleFetcher, ExitCode, FetchReport, Fetched, ImageRef, ImageStore, ImageVerifier,
    PinnedImages, PinnedToolchains, RunId, RunOutcome, RunRequest, SIGNATURE_IDENTITY, StoreError,
    ToolchainSupply, VerifyError, run,
};
use support::{
    ARCHIVE, Bundle, Call, FakeRuntime, GZIP_LAYER, PYTHON, Script, TempDir, image_request,
    kvm_present, python_bundle, read_events, request, script, sha256,
};

const CONFIG: &[u8] = b"{}";

/// An image of two layers, one of them listed twice, as real images do with empty layers.
fn test_image() -> Bundle {
    Bundle::new(&[
        (GZIP_LAYER, b"the first layer"),
        (GZIP_LAYER, b"the second layer"),
        (GZIP_LAYER, b"the first layer"),
    ])
}

fn claude(image: &Bundle) -> ImageRef {
    ImageRef::parse(&format!(
        "ghcr.io/pmkdev/microbox-claude@{}",
        sha256(&image.manifest)
    ))
    .unwrap()
}

fn blob(entry: &Path, digest: &str) -> PathBuf {
    entry
        .join("blobs/sha256")
        .join(digest.strip_prefix("sha256:").unwrap())
}

/// Writes `image` to `entry` as `cosign save` does: layers only their owner can read.
fn save(image: &Bundle, entry: &Path) {
    std::fs::create_dir_all(entry.join("blobs/sha256")).unwrap();
    std::fs::write(entry.join("index.json"), "{}").unwrap();
    let blobs = image.blobs.iter().map(Vec::as_slice);
    for content in blobs.chain([&image.manifest[..], CONFIG]) {
        let path = blob(entry, &sha256(content));
        std::fs::write(&path, content).unwrap();
        std::fs::set_permissions(&path, PermissionsExt::from_mode(0o600)).unwrap();
    }
}

/// Downloads `image`, and counts how often.
#[derive(Debug)]
struct Registry {
    image: Bundle,
    downloads: Mutex<usize>,
}

impl Registry {
    fn new(image: Bundle) -> Self {
        Self {
            image,
            downloads: Mutex::new(0),
        }
    }

    fn downloads(&self) -> usize {
        *self.downloads.lock().unwrap()
    }
}

impl BundleFetcher for Registry {
    fn fetch(&self, _image: &ImageRef, dir: &Path) -> Result<(), VerifyError> {
        *self.downloads.lock().unwrap() += 1;
        save(&self.image, dir);
        Ok(())
    }
}

/// What cosign 3.1.7 prints for a signature it accepts on a local copy: the digest is the
/// signature's, and there is no subject or issuer.
fn local_report(digests: &[&str]) -> String {
    let signatures: Vec<serde_json::Value> = digests
        .iter()
        .map(|digest| {
            serde_json::json!({
                "critical": {
                    "identity": { "docker-reference": "/a/store/entry" },
                    "image": { "docker-manifest-digest": digest },
                    "type": "https://sigstore.dev/cosign/sign/v1",
                },
                "optional": {},
            })
        })
        .collect();
    serde_json::Value::from(signatures).to_string()
}

/// A `cosign` that accepts the signature of whatever `accepted` names, and records its arguments
/// and its stdin. Like the real one, it reads every blob of the copy.
fn cosign(dir: &TempDir, accepted: &[&ImageRef]) -> PathBuf {
    let digests: Vec<&str> = accepted.iter().map(|image| image.digest()).collect();
    cosign_that_prints(dir, &local_report(&digests))
}

fn cosign_that_prints(dir: &TempDir, report: &str) -> PathBuf {
    let answer = dir.path().join("cosign.json");
    std::fs::write(&answer, report).unwrap();
    let record = dir.path().display();
    script(
        dir,
        "cosign",
        &format!(
            "printf '%s\\n' \"$@\" > '{record}/args'\ncat > '{record}/stdin'\n\
             for entry; do :; done\ncat \"$entry\"/blobs/sha256/* > /dev/null\ncat '{}'",
            answer.display()
        ),
    )
}

/// A store in `dir` that holds `image`, whose signature is fine.
fn store_with(dir: &TempDir, image: &Bundle) -> ImageStore {
    let store = ImageStore::with_cosign(dir.path().join("store"), cosign(dir, &[&claude(image)]));
    save(image, &store.entry(&claude(image)));
    store
}

/// A run of the pinned `image` from `store`.
fn stored_request(dir: &TempDir, store: &ImageStore, image: &Bundle) -> RunRequest {
    let mut req = request(dir, kvm_present(dir));
    req.image = image_request(Arc::new(store.clone()));
    req.image.pinned = PinnedImages::from_json(&format!(
        r#"{{"commit":"0000000","images":{{"microbox-claude":"{}"}}}}"#,
        claude(image)
    ))
    .unwrap();
    req.image.store = Some(store.clone());
    req
}

/// The run was refused with `exit` before a box started, and `reason` is in its event `kind`.
fn assert_refused(outcome: RunOutcome, runtime: &FakeRuntime, exit: ExitCode, reason: &str) {
    assert_eq!(outcome.exit_code(), exit, "{:?}", outcome.status);
    assert!(!runtime.started());
    let events = read_events(&outcome.events_file.unwrap());
    let rejected = events
        .iter()
        .find(|e| e["type"] == exit.name())
        .unwrap_or_else(|| panic!("{events:?}"));
    let text = rejected["reason"].as_str().unwrap();
    assert!(text.contains(reason), "{text}");
}

fn refuses(dir: &TempDir, store: &ImageStore, image: &Bundle, reason: &str) {
    let runtime = FakeRuntime::new(Script::default());
    let outcome = run(stored_request(dir, store, image), &runtime);
    assert_refused(outcome, &runtime, ExitCode::ImageRejected, reason);
}

/// What `tar` reads in `archive`.
fn tar(args: &[&str], archive: &Path) -> Vec<u8> {
    // Another process cannot use this one's `/proc/self`: it gets the content on stdin.
    let out = Command::new("tar")
        .args(args)
        .stdin(std::fs::File::open(archive).unwrap())
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    out.stdout
}

#[test]
fn a_stored_image_is_booted_from_a_copy_that_holds_exactly_the_pinned_image() {
    let dir = TempDir::new("store-boot");
    let image = test_image();
    let store = store_with(&dir, &image);
    let runtime = FakeRuntime::new(Script::default());

    let outcome = run(stored_request(&dir, &store, &image), &runtime);

    assert_eq!(outcome.exit_code(), ExitCode::Success, "{outcome:?}");
    let events = read_events(&outcome.events_file.unwrap());
    let verified: Vec<_> = events
        .iter()
        .filter(|e| e["type"] == "image_verified")
        .collect();
    assert_eq!(verified.len(), 1, "{events:?}");
    assert_eq!(verified[0]["image"], claude(&image).to_string());

    let booted = runtime.calls().into_iter().find_map(|c| match c {
        Call::Start(spec) => Some(spec.image),
        _ => None,
    });
    let Some(BootImage::Stored {
        image: booted,
        archive,
    }) = booted
    else {
        panic!("booted {booted:?}");
    };
    assert_eq!(booted, claude(&image));
    // What happens to the store now no longer matters.
    std::fs::remove_dir_all(store.entry(&booted)).unwrap();
    let listed = String::from_utf8(tar(&["-tf", "-"], &archive.path())).unwrap();
    let mut listed: Vec<&str> = listed.lines().collect();
    listed.sort_unstable();
    let mut expected: Vec<String> = [CONFIG, &image.manifest, &image.blobs[0], &image.blobs[1]]
        .iter()
        .map(|content| {
            let digest = sha256(content);
            format!("blobs/sha256/{}", digest.strip_prefix("sha256:").unwrap())
        })
        .chain(["index.json".to_owned(), "oci-layout".to_owned()])
        .collect();
    expected.sort_unstable();
    assert_eq!(listed, expected);
    let index = tar(&["-xOf", "-", "index.json"], &archive.path());
    let index: serde_json::Value = serde_json::from_slice(&index).unwrap();
    let manifests = index["manifests"].as_array().unwrap();
    assert_eq!(manifests.len(), 1);
    assert_eq!(manifests[0]["digest"], booted.digest());
    // The copy has no name, so a killed run leaves none behind (INV-42).
    let left: Vec<_> = std::fs::read_dir(dir.path().join("state"))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.starts_with("image-"))
        .collect();
    assert_eq!(left, [] as [&str; 0]);
}

#[test]
fn the_signature_is_checked_on_the_stored_copy_with_the_built_in_keys() {
    let dir = TempDir::new("store-cosign");
    let image = test_image();
    let store = store_with(&dir, &image);
    let entry = store.entry(&claude(&image));

    store.verify(&claude(&image), &SIGNATURE_IDENTITY).unwrap();

    let args = std::fs::read_to_string(dir.path().join("args")).unwrap();
    assert_eq!(
        args.lines().collect::<Vec<_>>(),
        [
            "verify",
            "--certificate-identity",
            "https://github.com/pmkDev/agent-microbox/.github/workflows/images.yml@refs/heads/main",
            "--certificate-oidc-issuer",
            "https://token.actions.githubusercontent.com",
            "--trusted-root",
            "/dev/stdin",
            "--local-image",
            "--",
            entry.to_str().unwrap(),
        ]
    );
    let keys = std::fs::read_to_string(dir.path().join("stdin")).unwrap();
    let keys: serde_json::Value = serde_json::from_str(&keys).unwrap();
    assert_eq!(
        keys["mediaType"],
        "application/vnd.dev.sigstore.trustedroot+json;version=0.1"
    );
}

#[test]
fn an_image_that_is_not_in_the_store_is_refused_with_the_way_to_get_it() {
    let dir = TempDir::new("store-missing");
    let image = test_image();
    let store = store_with(&dir, &image);
    std::fs::remove_dir_all(store.entry(&claude(&image))).unwrap();
    refuses(&dir, &store, &image, "microbox fetch");
}

#[test]
fn a_stored_image_whose_signature_is_refused_never_boots() {
    let dir = TempDir::new("store-unsigned");
    let image = test_image();
    store_with(&dir, &image);
    let refusing = script(
        &dir,
        "refusing",
        "echo 'Error: no signatures associated with the image' >&2; exit 1",
    );
    let store = ImageStore::with_cosign(dir.path().join("store"), refusing);
    refuses(&dir, &store, &image, "no signatures associated");
}

#[test]
fn another_signed_image_in_its_place_is_refused() {
    let dir = TempDir::new("store-swapped");
    let (image, other) = (test_image(), python_bundle());
    let store = ImageStore::with_cosign(dir.path().join("store"), cosign(&dir, &[&claude(&other)]));
    save(&other, &store.entry(&claude(&image)));
    refuses(&dir, &store, &image, "digest");
}

#[test]
fn a_cosign_that_does_not_name_the_signed_digest_is_refused() {
    // cosign 3.1.5 accepts a local copy without saying which image the signature is for.
    let dir = TempDir::new("store-old-cosign");
    let image = test_image();
    let store = store_with(&dir, &image);
    cosign_that_prints(&dir, &local_report(&[""]));
    refuses(&dir, &store, &image, "3.1.6 or newer");
}

#[test]
fn what_killed_runs_left_is_gone_before_a_run_copies_its_image() {
    // Otherwise a disk that they filled would fail every later run before its cleanup.
    let dir = TempDir::new("store-leftovers");
    let image = test_image();
    let store = store_with(&dir, &image);
    let left = dir.path().join("state/toolchains");
    let ids = [RunId::generate(), RunId::generate()];
    for id in &ids {
        std::fs::create_dir_all(left.join(id.as_str())).unwrap();
    }
    // The cosign of a killed process can make its directory again after the lock is gone.
    std::fs::write(left.join(format!("{}.lock", ids[0])), "").unwrap();
    std::fs::write(
        blob(&store.entry(&claude(&image)), &sha256(CONFIG)),
        "changed",
    )
    .unwrap();

    refuses(&dir, &store, &image, "another content");

    assert_eq!(std::fs::read_dir(&left).unwrap().count(), 0);
}

#[test]
fn a_stored_image_with_any_changed_part_is_refused_although_its_signature_is_fine() {
    let image = test_image();
    let parts: [(&str, &[u8]); 3] = [
        ("manifest", &image.manifest),
        ("config", CONFIG),
        ("layer", &image.blobs[1]),
    ];
    for (part, content) in parts {
        let mut same_size = content.to_vec();
        same_size[0] ^= 1;
        let longer = [content, b"x"].concat();
        let shorter = content[1..].to_vec();
        for changed in [same_size, longer, shorter] {
            let dir = TempDir::new(&format!("store-changed-{part}"));
            let store = store_with(&dir, &image);
            let path = blob(&store.entry(&claude(&image)), &sha256(content));
            std::fs::write(path, changed).unwrap();
            refuses(&dir, &store, &image, "another content");
        }
    }
}

#[test]
fn a_blob_that_is_no_regular_file_is_refused_and_does_not_hang_the_run() {
    let image = test_image();
    let layer = sha256(&image.blobs[1]);
    for kind in ["missing", "link", "fifo"] {
        let dir = TempDir::new(&format!("store-{kind}"));
        let store = store_with(&dir, &image);
        let path = blob(&store.entry(&claude(&image)), &layer);
        let elsewhere = dir.path().join("elsewhere");
        // The right content, so only the link itself can be the reason.
        std::fs::rename(&path, &elsewhere).unwrap();
        match kind {
            "link" => std::os::unix::fs::symlink(&elsewhere, &path).unwrap(),
            "fifo" => assert!(
                Command::new("mkfifo")
                    .arg(&path)
                    .status()
                    .unwrap()
                    .success()
            ),
            _ => {}
        }
        refuses(&dir, &store, &image, layer.strip_prefix("sha256:").unwrap());
    }
}

#[test]
fn a_manifest_that_names_a_path_as_a_digest_is_refused() {
    let dir = TempDir::new("store-path");
    let mut image = test_image();
    let layer = sha256(&image.blobs[1]);
    let manifest = String::from_utf8(image.manifest).unwrap();
    image.manifest = manifest
        .replace(&layer, "sha256:../../../elsewhere")
        .into_bytes();
    let store = store_with(&dir, &image);
    refuses(&dir, &store, &image, "not a sha256 digest");
}

#[test]
fn toolchains_come_from_the_store_too() {
    let dir = TempDir::new("store-toolchain");
    let image = test_image();
    let bundle = python_bundle();
    let python = ImageRef::parse(&bundle.reference()).unwrap();
    let template = dir.path().join("template");
    std::fs::write(&template, local_report(&["DIGEST"])).unwrap();
    let cosign = script(
        &dir,
        "cosign-for-both",
        // The last argument is the entry, whose name is the digest.
        &format!(
            "for entry; do :; done\ncat > /dev/null\n\
             sed \"s/DIGEST/$(basename \"$entry\" | tr - :)/\" '{}'",
            template.display()
        ),
    );
    let store = ImageStore::with_cosign(dir.path().join("store"), cosign);
    save(&image, &store.entry(&claude(&image)));
    save(&bundle, &store.entry(&python));
    let with_python = || {
        let mut req = stored_request(&dir, &store, &image);
        req.policy.toolchains = vec![microbox::Toolchain::parse(PYTHON).unwrap()];
        req.toolchains = ToolchainSupply {
            pinned: PinnedToolchains::from_json(&format!(
                r#"{{"commit":"0000000","toolchains":{{"python":{{"3.13.18":"{python}"}}}}}}"#
            ))
            .unwrap(),
            verifier: Arc::new(store.clone()),
            fetcher: Arc::new(store.clone()),
        };
        req
    };

    let runtime = FakeRuntime::new(Script::default());
    let outcome = run(with_python(), &runtime);
    assert_eq!(outcome.exit_code(), ExitCode::Success, "{outcome:?}");
    let events = read_events(&outcome.events_file.unwrap());
    assert!(
        events.iter().any(|e| e["type"] == "toolchain_verified"),
        "{events:?}"
    );

    let layer = blob(&store.entry(&python), &sha256(ARCHIVE));
    for changed in [vec![b'x'; ARCHIVE.len()], [ARCHIVE, b"x"].concat()] {
        // A longer one is cut to its pinned size, which is then the pinned content again.
        let harmless = changed.starts_with(ARCHIVE);
        std::fs::write(&layer, changed).unwrap();
        let runtime = FakeRuntime::new(Script::default());
        let outcome = run(with_python(), &runtime);
        if harmless {
            assert_eq!(outcome.exit_code(), ExitCode::Success, "{outcome:?}");
        } else {
            assert_refused(outcome, &runtime, ExitCode::ToolchainRejected, "python");
        }
    }

    std::fs::remove_dir_all(store.entry(&python)).unwrap();
    let runtime = FakeRuntime::new(Script::default());
    let outcome = run(with_python(), &runtime);
    assert_refused(
        outcome,
        &runtime,
        ExitCode::ToolchainRejected,
        "microbox fetch",
    );
}

/// An empty store in `dir` that accepts the signature of `image`.
fn empty_store(dir: &TempDir, image: &Bundle) -> ImageStore {
    ImageStore::with_cosign(dir.path().join("store"), cosign(dir, &[&claude(image)]))
}

/// Creates the directory of [`empty_store`] with `mode`, whatever the umask.
fn store_dir(dir: &TempDir, mode: u32) -> PathBuf {
    let store_dir = dir.path().join("store");
    std::fs::create_dir(&store_dir).unwrap();
    std::fs::set_permissions(&store_dir, PermissionsExt::from_mode(mode)).unwrap();
    store_dir
}

/// The names in the store's directory, and whether a download is left in it.
fn listing(store_dir: &Path) -> (Vec<String>, bool) {
    let names = |dir: &Path| -> Vec<String> {
        std::fs::read_dir(dir)
            .map(|entries| {
                entries
                    .map(|e| e.unwrap().file_name().into_string().unwrap())
                    .collect()
            })
            .unwrap_or_default()
    };
    let mut entries = names(store_dir);
    entries.retain(|name| name != ".partial");
    (entries, !names(&store_dir.join(".partial")).is_empty())
}

#[test]
fn fetch_puts_an_image_into_the_store_once_and_any_user_can_read_it() {
    let dir = TempDir::new("store-fetch");
    let registry = Registry::new(test_image());
    let image = claude(&registry.image);
    let store = empty_store(&dir, &registry.image);

    assert_eq!(store.fetch(&image, &registry), Ok(Fetched::New));
    assert_eq!(store.fetch(&image, &registry), Ok(Fetched::Present));

    assert_eq!(registry.downloads(), 1);
    let name = image.digest().replace(':', "-");
    let store_dir = dir.path().join("store");
    assert_eq!(listing(&store_dir), (vec![name], false));
    for dir in [
        store.entry(&image),
        store.entry(&image).join("blobs/sha256"),
    ] {
        for path in std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .chain([dir.clone()])
        {
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            let expected = if path.is_dir() { 0o755 } else { 0o644 };
            assert_eq!(mode, expected, "{}", path.display());
        }
    }
    // The summary a caller of `microbox fetch --json` reads.
    let report = FetchReport {
        stored: vec![("microbox-claude".to_owned(), image.clone(), Fetched::New)],
    };
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&report.summary_json()).unwrap(),
        serde_json::json!({
            "schema_version": 1,
            "stored": [{
                "name": "microbox-claude", "image": image.to_string(), "result": "new",
            }],
        })
    );
}

/// Changes the download with the shell command `swap` once it is checked, as another user who can
/// write to the store's directory could.
#[derive(Debug)]
struct Swapped {
    registry: Registry,
    swap: String,
    cosign: PathBuf,
}

impl BundleFetcher for Swapped {
    fn fetch(&self, image: &ImageRef, dir: &Path) -> Result<(), VerifyError> {
        self.registry.fetch(image, dir)?;
        // The stand-in cosign is the moment within the check at which it can be done reliably.
        support::write_executable(
            &self.cosign,
            &format!(
                "#!/bin/sh\ncat > /dev/null\nfor entry; do :; done\n\
                 {swap}\n\
                 printf '%s' '{report}'\n",
                swap = self.swap,
                report = local_report(&[image.digest()]),
            ),
        );
        Ok(())
    }
}

#[test]
fn fetch_never_opens_up_files_outside_the_store() {
    for (name, swap) in [
        (
            "a symbolic link to a directory",
            "mv \"$entry\" \"$entry.good\"; cp -R \"$entry.good/.\" 'HOME'; ln -s 'HOME' \"$entry\"",
        ),
        (
            "a second name of a file",
            "ln -f 'HOME/key' \"$entry/oci-layout\"",
        ),
    ] {
        let dir = TempDir::new("store-swap");
        let registry = Registry::new(test_image());
        let image = claude(&registry.image);
        let home = dir.path().join("home");
        std::fs::create_dir(&home).unwrap();
        let key = home.join("key");
        std::fs::write(&key, "dummy-secret-0000").unwrap();
        for (path, mode) in [(&key, 0o600), (&home, 0o700)] {
            std::fs::set_permissions(path, PermissionsExt::from_mode(mode)).unwrap();
        }
        let cosign = dir.path().join("cosign");
        let store = ImageStore::with_cosign(dir.path().join("store"), &cosign);
        let swapped = Swapped {
            registry,
            swap: swap.replace("HOME", home.to_str().unwrap()),
            cosign,
        };

        let error = store.fetch(&image, &swapped).unwrap_err();

        assert!(
            matches!(error, StoreError::Unusable { .. }),
            "{name}: {error:?}"
        );
        for (path, mode) in [(&key, 0o600), (&home, 0o700)] {
            let found = std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!(found, mode, "{name}: {}", path.display());
        }
    }
}

#[test]
fn fetch_never_cleans_up_outside_the_store() {
    let dir = TempDir::new("store-partial-link");
    let registry = Registry::new(test_image());
    let image = claude(&registry.image);
    let store = empty_store(&dir, &registry.image);
    let run_id = "20261228T120000Z-0123456789abcdef";
    // What git keeps of a live run's worktree is named like this, with no lock file beside it.
    let of_a_run = dir.path().join("worktrees").join(run_id);
    std::fs::create_dir_all(&of_a_run).unwrap();
    let partial = store_dir(&dir, 0o755).join(".partial");
    std::os::unix::fs::symlink(dir.path().join("worktrees"), partial).unwrap();

    let error = store.fetch(&image, &registry).unwrap_err();

    assert!(matches!(error, StoreError::Unusable { .. }), "{error:?}");
    assert!(of_a_run.is_dir());
}

#[test]
fn fetch_refuses_a_store_that_another_user_can_change() {
    for (name, mode, partial_mode) in [
        ("group", 0o775, None),
        ("everyone", 0o757, None),
        ("downloads", 0o755, Some(0o777)),
    ] {
        let dir = TempDir::new(&format!("store-shared-{name}"));
        let registry = Registry::new(test_image());
        let image = claude(&registry.image);
        let store = empty_store(&dir, &registry.image);
        let store_dir = store_dir(&dir, mode);
        if let Some(mode) = partial_mode {
            let partial = store_dir.join(".partial");
            std::fs::create_dir(&partial).unwrap();
            std::fs::set_permissions(partial, PermissionsExt::from_mode(mode)).unwrap();
        }

        let error = store.fetch(&image, &registry).unwrap_err().to_string();

        assert!(error.contains("chmod go-w"), "{name}: {error}");
        assert_eq!(registry.downloads(), 0, "{name}");
    }
}

#[test]
fn a_lock_file_that_is_a_link_or_a_fifo_creates_nothing_and_does_not_hang_the_fetch() {
    for kind in ["link", "fifo"] {
        let dir = TempDir::new(&format!("store-lock-{kind}"));
        let registry = Registry::new(test_image());
        let image = claude(&registry.image);
        let store = empty_store(&dir, &registry.image);
        let outside = dir.path().join("outside");
        let partial = store_dir(&dir, 0o755).join(".partial");
        std::fs::create_dir(&partial).unwrap();
        std::fs::set_permissions(&partial, PermissionsExt::from_mode(0o755)).unwrap();
        let lock = partial.join("20261228T120000Z-0123456789abcdef.lock");
        if kind == "link" {
            std::os::unix::fs::symlink(&outside, lock).unwrap();
        } else {
            assert!(Command::new("mkfifo").arg(lock).status().unwrap().success());
        }

        let error = store.fetch(&image, &registry).unwrap_err();

        assert!(
            matches!(error, StoreError::Unusable { .. }),
            "{kind}: {error:?}"
        );
        assert!(!outside.exists(), "{kind}");
    }
}

#[test]
fn fetch_replaces_an_entry_that_a_run_would_refuse() {
    let dir = TempDir::new("store-repair");
    let registry = Registry::new(test_image());
    let image = claude(&registry.image);
    let store = empty_store(&dir, &registry.image);
    store.fetch(&image, &registry).unwrap();
    let layer = blob(&store.entry(&image), &sha256(&registry.image.blobs[1]));
    std::fs::write(&layer, "changed").unwrap();

    assert_eq!(store.fetch(&image, &registry), Ok(Fetched::New));

    assert_eq!(std::fs::read(&layer).unwrap(), registry.image.blobs[1]);
    assert!(!listing(&dir.path().join("store")).1);
}

#[test]
fn fetch_stores_nothing_that_a_run_would_refuse() {
    let dir = TempDir::new("store-fetch-bad");
    let expected = test_image();
    let mut served = test_image();
    served.manifest = expected.manifest.clone();
    served.blobs[1] = b"the secund layer".to_vec();
    let store = empty_store(&dir, &expected);

    let error = store
        .fetch(&claude(&expected), &Registry::new(served))
        .unwrap_err();

    assert!(matches!(error, StoreError::Refused { .. }), "{error:?}");
    assert_eq!(listing(&dir.path().join("store")), (vec![], false));

    let unsigned = ImageStore::with_cosign(
        dir.path().join("store"),
        script(&dir, "refusing", "echo 'no signatures' >&2; exit 1"),
    );
    let error = unsigned
        .fetch(&claude(&expected), &Registry::new(test_image()))
        .unwrap_err();
    assert!(error.to_string().contains("no signatures"), "{error}");
    assert_eq!(listing(&dir.path().join("store")), (vec![], false));
}

#[test]
fn fetches_at_the_same_time_leave_one_good_entry() {
    let dir = TempDir::new("store-parallel");
    let registry = Registry::new(test_image());
    let image = claude(&registry.image);
    let store = empty_store(&dir, &registry.image);

    std::thread::scope(|scope| {
        let calls: Vec<_> = (0..8)
            .map(|_| scope.spawn(|| store.fetch(&image, &registry)))
            .collect();
        for call in calls {
            call.join().unwrap().unwrap();
        }
    });

    assert_eq!(store.fetch(&image, &registry), Ok(Fetched::Present));
    let name = image.digest().replace(':', "-");
    assert_eq!(listing(&dir.path().join("store")), (vec![name], false));
}

#[test]
fn a_store_that_cannot_be_written_is_no_refusal_of_the_image() {
    let dir = TempDir::new("store-unusable");
    let registry = Registry::new(test_image());
    let store = empty_store(&dir, &registry.image);
    std::fs::write(dir.path().join("store"), "a file").unwrap();

    let error = store
        .fetch(&claude(&registry.image), &registry)
        .unwrap_err();

    assert!(matches!(error, StoreError::Unusable { .. }), "{error:?}");
    assert_eq!(registry.downloads(), 0);
}
