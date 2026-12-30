//! The agent bundle of Claude Code in a real box (INV-06, ADR-0017): `microbox::run` downloads
//! it from its maker, copies it into the published `microbox-base` and starts it there with the
//! command line of its recipe. The box has no egress: `fixtures/model-stand-in` answers in the
//! place of the model, so the test needs no key.
//!
//! The image boots without the signature check, as in `packages`. Besides KVM and microsandbox
//! the test needs `curl`, GHCR and registry.npmjs.org.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use microbox::{
    AgentBundle, AgentCommand, BaseCommit, CLAUDE_CODE, CosignFetcher, CosignVerifier, CurlFetcher,
    DEFAULT_HOOK_TIMEOUT, ImageChoice, ImageRequest, KvmProbe, Limits, PROJECT_POLICY_FILE,
    PinnedImages, PinnedToolchains, PolicyRequest, RunRequest, RunStatus, SecretProviders,
    ToolchainSupply, WorkspaceRequest, run,
};
use microbox_microsandbox::{MicrosandboxRuntime, agent_dir};
use serde_json::Value;

use super::{git, one_box_at_a_time, require_kvm, temp_dir};

const MODEL: &str = include_str!("../fixtures/model-stand-in/model.pl");

/// The agent's side: `$claude` is the bundle's directory.
///
/// Claude Code has to change a file twice, first as the recipe starts it, then with root's
/// settings alone to keep it from asking. Afterwards the version is still the pinned one, and
/// nothing of the bundle, its command and its settings can be touched, removed or moved.
const TASK: &str = r#"
perl model.pl /tmp/listens > /dev/null 2>&1 &
model=$!
trap 'kill "$model"' EXIT
tries=0
until [ -e /tmp/listens ]; do
  tries=$((tries + 1)); [ "$tries" -lt 100 ] || exit 40
  sleep 0.1
done
export ANTHROPIC_BASE_URL=http://127.0.0.1:8099 ANTHROPIC_API_KEY=dummy-secret-0000

$recipe 'Change a file' < /dev/null > /tmp/recipe
claude --print --output-format json 'Change a file' < /dev/null > /tmp/settings
for output in /tmp/recipe /tmp/settings; do
  grep -q '"permission_denials":\[\]' "$output" || { cat "$output"; exit 41; }
done
claude --version > version.txt

settings=/etc/claude-code/managed-settings.json
cat "$settings" > settings.txt
stat -c '%U:%G %a %n' /usr/local/bin/claude /etc/claude-code "$settings" > owner.txt
find /opt/microbox ! -type l \( ! -user root -o ! -group root -o -perm /6022 \) >> owner.txt
for path in "$claude/package/claude" "$claude" /usr/local/bin/claude "$settings" /etc/claude-code; do
  ! touch "$path" 2> /dev/null || exit 42
  ! rm -rf "$path" 2> /dev/null || exit 43
  ! mv "$path" /tmp/moved 2> /dev/null || exit 44
done
"#;

struct Finished {
    status: RunStatus,
    /// Empty without one.
    patch: String,
    events: Vec<Value>,
}

impl Finished {
    fn of_type(&self, kind: &str) -> Vec<&Value> {
        self.events.iter().filter(|e| e["type"] == kind).collect()
    }
}

/// Runs `task` in an offline box with the bundle. `dir` keeps the state directory between runs.
fn run_in(dir: &Path, task: &str) -> Finished {
    let images = PinnedImages::builtin().unwrap();
    let image = images.get("microbox-base").unwrap().to_string();
    let base = BaseCommit {
        repo: dir.join("repo"),
        rev: "HEAD".to_owned(),
    };
    let outcome = run(
        RunRequest {
            task: AgentCommand::new(task),
            // The default profile: no egress at all.
            policy: PolicyRequest {
                base: Some(base.clone()),
                ..PolicyRequest::default()
            },
            events_dir: dir.join("events"),
            kvm: KvmProbe::default(),
            secrets: SecretProviders::default(),
            hook_timeout: DEFAULT_HOOK_TIMEOUT,
            state_dir: dir.join("state"),
            limits: Limits::default(),
            workspace: WorkspaceRequest {
                base,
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
            packages: None,
            agent: Some(AgentBundle {
                recipe: CLAUDE_CODE,
                fetcher: Arc::new(CurlFetcher::new()),
            }),
        },
        &MicrosandboxRuntime::new().unwrap(),
    );
    let events = std::fs::read_to_string(outcome.events_file.unwrap()).unwrap();
    println!("{events}");
    Finished {
        status: outcome.status,
        patch: outcome
            .patch_file
            .map(|file: PathBuf| std::fs::read_to_string(file).unwrap())
            .unwrap_or_default(),
        events: events
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect(),
    }
}

#[test]
fn claude_code_from_its_maker_works_in_the_base_image_and_the_agent_cannot_change_it() {
    require_kvm();
    let _one_box = one_box_at_a_time();
    let dir = temp_dir("agent-bundle");
    let repo = dir.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::write(repo.join("model.pl"), MODEL).unwrap();
    git(&repo, &["init", "-q"]);
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "base"]);

    let recipe = [&[CLAUDE_CODE.command], CLAUDE_CODE.args]
        .concat()
        .join(" ");
    let claude = agent_dir(&CLAUDE_CODE);
    let finished = run_in(
        &dir,
        &format!("set -eu\nrecipe='{recipe}' claude='{claude}'\n{TASK}"),
    );

    assert_eq!(finished.status, RunStatus::Succeeded);
    println!("{}", finished.patch);
    let added = |file: &str| -> Vec<&str> {
        let start = format!("diff --git a/{file} b/{file}\n");
        let diff = finished.patch.split_once(&start).map_or("", |(_, d)| d);
        diff.split("\ndiff --git ")
            .next()
            .unwrap()
            .lines()
            .filter(|line| !line.starts_with("+++"))
            .filter_map(|line| line.strip_prefix('+'))
            .collect()
    };
    // The command of the recipe, and the settings on their own.
    assert_eq!(added("agent.txt"), ["changed", "changed"]);
    assert_eq!(
        added("version.txt"),
        [format!("{} (Claude Code)", CLAUDE_CODE.version)]
    );
    assert_eq!(
        added("settings.txt"),
        CLAUDE_CODE.settings.content.lines().collect::<Vec<_>>()
    );
    assert_eq!(
        added("owner.txt"),
        [
            "root:root 755 /usr/local/bin/claude",
            "root:root 755 /etc/claude-code",
            "root:root 644 /etc/claude-code/managed-settings.json",
        ]
    );
    // It looked for nothing outside, an update included.
    assert!(finished.of_type("denial").is_empty());

    let name = format!("claude-code@{}", CLAUDE_CODE.version);
    let verified = finished.of_type("agent_bundle_verified");
    assert_eq!(verified.len(), 1);
    assert_eq!(verified[0]["agent"], name);
    assert_eq!(verified[0]["url"], CLAUDE_CODE.url());
    assert_eq!(verified[0]["sha256"], CLAUDE_CODE.sha256);
    let copied = finished.of_type("agent_bundle_copied");
    assert_eq!(copied.len(), 1);
    assert_eq!(copied[0]["agent"], name);
    assert_eq!(copied[0]["bytes"], CLAUDE_CODE.size);

    // A hook writes into the middle of the run's own copy, which has no name any more, before the
    // box starts. The box gets nothing from there on, and the agent does not run.
    let hook = dir.join("change.sh");
    std::fs::write(
        &hook,
        format!(
            "for fd in /proc/$PPID/fd/*; do
               case \"$(readlink \"$fd\")\" in '{}/state/agent-'*) copy=$fd ;; esac
             done
             printf evil | dd of=\"$copy\" bs=1 seek=80000000 conv=notrunc",
            dir.display()
        ),
    )
    .unwrap();
    std::fs::write(
        repo.join(PROJECT_POLICY_FILE),
        format!(
            "[hooks]\npre_start = [{{ command = [\"/bin/sh\", \"-eu\", \"{}\"] }}]\n",
            hook.display()
        ),
    )
    .unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "a hook"]);
    let changed = run_in(&dir, "true");
    let RunStatus::AgentBundleRejected(rejection) = &changed.status else {
        panic!("{:?}", changed.status);
    };
    assert!(
        rejection.to_string().contains("changed after the check"),
        "{rejection}"
    );
    assert_eq!(changed.of_type("agent_bundle_rejected").len(), 1);
    assert!(changed.of_type("agent_bundle_copied").is_empty());

    // The same host with a changed archive: no box.
    let kept = dir.join(format!(
        "state/agents/claude-code-{}.tgz",
        CLAUDE_CODE.version
    ));
    let mut bytes = std::fs::read(&kept).unwrap();
    let middle = bytes.len() / 2;
    bytes[middle] ^= 1;
    std::fs::write(&kept, bytes).unwrap();
    let refused = run_in(&dir, "true");
    let RunStatus::AgentBundleRejected(rejection) = &refused.status else {
        panic!("{:?}", refused.status);
    };
    assert!(rejection.to_string().contains("SHA-256"), "{rejection}");
    assert_eq!(refused.of_type("agent_bundle_rejected").len(), 1);
    assert!(refused.of_type("agent_bundle_copied").is_empty());
    std::fs::remove_dir_all(&dir).unwrap();
}
