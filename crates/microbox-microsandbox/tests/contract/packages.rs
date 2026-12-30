//! Prepared packages in a real box (INV-05): `microbox::run` copies a folder in, and a project
//! installs from it offline.
//!
//! The box boots the published `microbox-claude`, which brings npm, without the signature check:
//! that has tests of its own, and this module needs no cosign that way. Besides KVM and
//! microsandbox it needs `tar`, `openssl` and GHCR.

use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use microbox::{
    AgentCommand, BaseCommit, CosignFetcher, CosignVerifier, DEFAULT_HOOK_TIMEOUT, ImageChoice,
    ImageRequest, KvmProbe, Limits, PinnedImages, PinnedToolchains, PolicyRequest, RunRequest,
    RunStatus, SecretProviders, ToolchainSupply, WorkspaceRequest, run,
};
use microbox_microsandbox::MicrosandboxRuntime;
use serde_json::{Value, json};

use super::{git, one_box_at_a_time, require_kvm, snapshot, temp_dir};

/// What a package fetch leaves in `$1`: one npm package as its registry would serve it. Prints
/// the integrity value a lockfile holds for it.
const FETCH: &str = r#"
mkdir -p "$1/npm" "$1/../unpacked/package"
cd "$1/../unpacked"
printf '{"name":"greeting","version":"1.0.0","main":"index.js"}' > package/package.json
echo "module.exports = 'hello from a package';" > package/index.js
tar -czf "$1/npm/greeting-1.0.0.tgz" package
printf 'sha512-%s' "$(openssl dgst -sha512 -binary "$1/npm/greeting-1.0.0.tgz" | base64 -w 0)"
"#;

/// The agent: installs with the lockfile, uses the package, shows what it may do with its copy,
/// and that there is neither a network nor a host file system behind it.
const TASK: &str = r#"set -eu
npm ci --offline --no-audit --no-fund --cache /tmp/npm-cache >&2
node -p "require('greeting')" > installed.txt
cd /opt/microbox/packages
find . -exec stat -c '%U:%G %a %n' {} \; | sort -k 3 > /workspace/owner.txt
echo changed > npm/greeting-1.0.0.tgz
echo new > npm/new
cd /workspace
if curl --silent --max-time 10 https://registry.npmjs.org/greeting; then exit 41; fi
awk '$3 ~ /^(virtiofs|9p|fuse.*|nfs.*|cifs)$/ {print $1, $2, $3}' /proc/mounts > mounts.txt
"#;

/// A project whose lockfile names the package, committed at the base commit.
fn project(repo: &Path, integrity: &str) {
    let resolved = "file:/opt/microbox/packages/npm/greeting-1.0.0.tgz";
    let manifest = json!({
        "name": "project", "version": "1.0.0", "dependencies": {"greeting": resolved},
    });
    let lock = json!({
        "name": "project", "version": "1.0.0", "lockfileVersion": 3, "requires": true,
        "packages": {
            "": manifest,
            "node_modules/greeting": {
                "version": "1.0.0", "resolved": resolved, "integrity": integrity,
            },
        },
    });
    std::fs::create_dir_all(repo).unwrap();
    std::fs::write(repo.join("package.json"), manifest.to_string()).unwrap();
    std::fs::write(repo.join("package-lock.json"), lock.to_string()).unwrap();
    std::fs::write(repo.join(".gitignore"), "node_modules/\n").unwrap();
    git(repo, &["init", "-q"]);
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "-q", "-m", "base"]);
}

#[test]
fn a_project_installs_its_packages_offline_from_the_folder_copied_into_the_box() {
    require_kvm();
    let _one_box = one_box_at_a_time();
    let dir = temp_dir("packages");
    let folder = dir.join("packages");
    let fetched = Command::new("sh")
        .args(["-euc", FETCH, "sh"])
        .arg(&folder)
        .output()
        .unwrap();
    assert!(fetched.status.success(), "{fetched:?}");
    let repo = dir.join("repo");
    project(&repo, &String::from_utf8(fetched.stdout).unwrap());
    let before = snapshot(&folder);
    let size = std::fs::metadata(folder.join("npm/greeting-1.0.0.tgz"))
        .unwrap()
        .len();

    let images = PinnedImages::builtin().unwrap();
    let image = images.get("microbox-claude").unwrap().to_string();
    let outcome = run(
        RunRequest {
            task: AgentCommand::new(TASK),
            // The default profile: no egress at all.
            policy: PolicyRequest::default(),
            events_dir: dir.join("events"),
            kvm: KvmProbe::default(),
            secrets: SecretProviders::default(),
            hook_timeout: DEFAULT_HOOK_TIMEOUT,
            state_dir: dir.join("state"),
            limits: Limits::default(),
            workspace: WorkspaceRequest {
                base: BaseCommit {
                    repo,
                    rev: "HEAD".to_owned(),
                },
                worktrees_dir: dir.join("worktrees"),
            },
            image: ImageRequest {
                choice: ImageChoice::Dev(image),
                pinned: images,
                verifier: Arc::new(CosignVerifier::new()),
                store: None,
                ci: false,
            },
            toolchains: ToolchainSupply {
                pinned: PinnedToolchains::default(),
                verifier: Arc::new(CosignVerifier::new()),
                fetcher: Arc::new(CosignFetcher::new()),
            },
            packages: Some(folder.clone()),
            agent: None,
        },
        &MicrosandboxRuntime::new().unwrap(),
    );

    let events = std::fs::read_to_string(outcome.events_file.unwrap()).unwrap();
    println!("{events}");
    assert_eq!(outcome.status, RunStatus::Succeeded);
    let patch = std::fs::read_to_string(outcome.patch_file.unwrap()).unwrap();
    println!("{patch}");
    let events: Vec<Value> = events
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();

    // Installed, from files the agent owns.
    let added: Vec<&str> = patch
        .lines()
        .filter(|line| line.starts_with('+') && !line.starts_with("+++"))
        .collect();
    assert_eq!(
        added,
        [
            "+hello from a package",
            // The runtime's own channel is the only host file system, as without packages.
            "+msb_runtime /.msb virtiofs",
            "+agent:agent 755 .",
            "+agent:agent 755 ./npm",
            "+agent:agent 644 ./npm/greeting-1.0.0.tgz",
        ]
    );
    assert!(!patch.contains("opt/microbox"), "{patch}");

    // Offline: the one request of the task is a denial, and nothing was let through.
    let of_type =
        |kind: &str| -> Vec<&Value> { events.iter().filter(|e| e["type"] == kind).collect() };
    assert!(
        of_type("denial")
            .iter()
            .any(|e| e["destination"] == "registry.npmjs.org"),
        "no denial for registry.npmjs.org"
    );
    assert!(of_type("egress_allowed").is_empty());

    let copied = of_type("packages_copied");
    assert_eq!(copied.len(), 1);
    assert_eq!(copied[0]["files"], 1);
    assert_eq!(copied[0]["bytes"], size);

    // The agent changed its copy only.
    assert!(
        snapshot(&folder) == before,
        "the folder on the host was changed"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}
