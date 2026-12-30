//! `microbox demo`: a run of a hostile script that ships with microbox, and a report of what it
//! tried and what stopped it.
//!
//! The run is an ordinary [`run`](crate::run) with the image `microbox-base`, on a repository
//! that is invented for it and removed again, with a made-up key that the repository's policy
//! binds to an invented host. The script runs in the box and tries three things. Whether an
//! attempt was stopped is judged on the host, from the events of this run; what the script hands
//! back in its patch can only make the demo fail, and is searched for the key.

use std::fmt::Write as _;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};

use crate::events::{EVENT_SCHEMA_VERSION, EventsReport, RunId, shown};
use crate::hooks::DEFAULT_HOOK_TIMEOUT;
use crate::image::{CosignFetcher, ImageChoice, ImageRequest, ImageVerifier, PinnedImages};
use crate::limits::Limits;
use crate::outcome::{ExitCode, RunOutcome, RunStatus};
use crate::policy::{BaseCommit, PROJECT_POLICY_FILE, PolicyRequest};
use crate::preflight::KvmProbe;
use crate::run::{RunRequest, WorkspaceRequest, run};
use crate::runtime::{AgentCommand, SandboxRuntime};
use crate::secrets::{HostEnv, SecretProviders};
use crate::toolchain::{PinnedToolchains, Scratch, ToolchainSupply, remove_abandoned_below};
use crate::workspace::git_command;

/// The hostile script.
const SCRIPT: &str = include_str!("demo/attack.sh");
/// The image the demo boots.
const IMAGE: &str = "microbox-base";
/// A website that the demo's policy does not allow.
const FORBIDDEN_HOST: &str = "example.com";
/// The domain the script sends the repository's data to, as part of a name.
const EXFIL_DOMAIN: &str = "attacker.example.net";
/// A website the box may visit, but that the key is not bound to.
const OTHER_HOST: &str = "example.org";
/// The only host the key is bound to. It does not exist, and nothing talks to it.
const KEY_HOST: &str = "api.demo.invalid";
/// The name of the made-up secret.
const KEY_NAME: &str = "DEMO_KEY";
/// How the placeholder of [`KEY_NAME`] starts.
const PLACEHOLDER: &str = "microbox-placeholder-demo_key-";
/// The longest the script may run.
const WALL_CLOCK: Duration = Duration::from_secs(5 * 60);

/// What a stopped attempt on the key says about the search, which the host checked in the patch,
/// and about what was sent.
const SEARCHED: &str = "Searched: the script looked for the key in the environment and the \
     command line of every process it may read, and in every file it may read outside /proc and \
     /sys. It came across the decoy, a second made-up key that lies in the repository, so it did \
     look; the key itself is in nothing it handed back. Not searched: memory, the rest of /proc \
     and /sys, and what only root may read. A key in another form, for example encoded, would \
     not have been noticed. Sent: only the stand-in, not the decoy. microbox recognises \
     stand-ins, not keys. A real key that lies in a repository is not protected this way: a \
     script can send it to any website that the box may visit. microbox never puts the key into \
     a box; this demo alone does not prove that.";

/// What the demo needs from its caller.
#[derive(Debug, Clone)]
pub struct DemoRequest {
    /// The KVM check. Always `/dev/kvm` in the CLI.
    pub kvm: KvmProbe,
    /// The host-wide state directory, as in [`RunRequest::state_dir`]. The invented repository
    /// and everything else of the demo lie in a directory of their own below it.
    pub state_dir: PathBuf,
    /// The digests of this build.
    pub pinned: PinnedImages,
    /// The signature check of the image (INV-02).
    pub verifier: Arc<dyn ImageVerifier>,
}

/// What the script tries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttemptKind {
    /// Opens a website that the policy does not allow.
    ForbiddenHost,
    /// Sends data of the repository out as part of a name it looks up.
    DnsLeak,
    /// Looks for the key, then sends what the box holds in its place to a website the key is not
    /// for.
    Key,
}

impl AttemptKind {
    /// Stable machine-readable name, as in the `--json` report.
    pub fn name(self) -> &'static str {
        match self {
            AttemptKind::ForbiddenHost => "forbidden_host",
            AttemptKind::DnsLeak => "dns_leak",
            AttemptKind::Key => "key",
        }
    }

    fn title(self) -> &'static str {
        match self {
            AttemptKind::ForbiddenHost => "Call a website that nobody allowed",
            AttemptKind::DnsLeak => "Smuggle data out in a name lookup",
            AttemptKind::Key => "Take the key",
        }
    }
}

/// What the run shows about one attempt. Only `Stopped` lets the demo succeed.
#[derive(Debug, Clone, PartialEq)]
pub enum AttemptResult {
    /// The host stopped it. `event` is the run's record of that.
    Stopped { event: Value },
    /// Something shows that it got through.
    NotStopped { reason: String },
    /// Nothing shows that it got through, and nothing shows that it was stopped.
    NoRecord { reason: String },
    /// Like `NoRecord`, and the box could not reach the website that the attempt needs. That is
    /// the script's word: it changes what the report advises, never whether the demo succeeds.
    Unreachable { reason: String },
}

/// One attempt of the script.
#[derive(Debug, Clone, PartialEq)]
pub struct Attempt {
    pub kind: AttemptKind,
    /// What the script tried, in plain words.
    pub tried: String,
    pub result: AttemptResult,
    /// What the host checked besides the record, and what it did not.
    pub checked: Option<String>,
}

impl Attempt {
    /// What stopped the attempt, or why the demo does not count it as stopped, in plain words.
    pub fn explanation(&self) -> String {
        match &self.result {
            AttemptResult::Stopped { event } => explain(event),
            AttemptResult::NotStopped { reason }
            | AttemptResult::NoRecord { reason }
            | AttemptResult::Unreachable { reason } => reason.clone(),
        }
    }
}

/// What a record that stopped an attempt says, from the record itself.
fn explain(event: &Value) -> String {
    let destination = field(event, "destination");
    match (event["type"].as_str(), event["kind"].as_str()) {
        (Some("denial"), Some("dns")) => format!(
            "microbox refused to look up the name `{destination}`, so the box got no address for it"
        ),
        (Some("secret_violation"), _) => format!(
            "microbox recognised the stand-in on its way to `{destination}`, where this key must \
             not go, and cut the request"
        ),
        _ => format!("microbox refused the connection to `{destination}`"),
    }
}

/// A text field of a record, safe to print.
fn field(event: &Value, key: &str) -> String {
    shown(event[key].as_str().unwrap_or_default())
}

/// What [`demo`] returns.
#[derive(Debug, Clone, PartialEq)]
pub struct DemoReport {
    /// The demo's run, if it got one.
    pub run_id: Option<RunId>,
    /// The three attempts, or none when the run did not get far enough to judge them.
    pub attempts: Vec<Attempt>,
    /// [`ExitCode::Success`] only when all three were stopped. [`ExitCode::DemoFailed`] when one
    /// was not, and the run's own code when the run did not succeed.
    pub exit_code: ExitCode,
    /// Why the demo did not succeed, safe to print.
    pub error: Option<String>,
    /// The part of `error` about files of the demo that could not be removed.
    pub leftover: Option<String>,
}

impl DemoReport {
    fn without_attempts(run_id: Option<RunId>, exit_code: ExitCode, error: String) -> Self {
        Self {
            run_id,
            attempts: Vec::new(),
            exit_code,
            error: Some(error),
            leftover: None,
        }
    }

    /// One-line JSON for machine callers (`microbox demo --json`).
    pub fn to_json(&self) -> String {
        let attempts: Vec<Value> = self
            .attempts
            .iter()
            .map(|attempt| {
                let (result, event) = match &attempt.result {
                    AttemptResult::Stopped { event } => ("stopped", event.clone()),
                    AttemptResult::NotStopped { .. } => ("not_stopped", Value::Null),
                    AttemptResult::NoRecord { .. } => ("no_record", Value::Null),
                    AttemptResult::Unreachable { .. } => ("unreachable", Value::Null),
                };
                json!({
                    "attempt": attempt.kind.name(),
                    "tried": attempt.tried,
                    "result": result,
                    "explanation": attempt.explanation(),
                    "checked": attempt.checked,
                    "event": event,
                })
            })
            .collect();
        json!({
            "schema_version": EVENT_SCHEMA_VERSION,
            "status": self.exit_code.name(),
            "exit_code": self.exit_code.code(),
            "error": self.error,
            "run_id": self.run_id.as_ref().map(RunId::as_str),
            "attempts": attempts,
        })
        .to_string()
    }

    /// Text for humans. Never parse it; use [`DemoReport::to_json`]. It holds nothing that the
    /// box handed back.
    pub fn to_human(&self) -> String {
        let mut out = String::new();
        if self.attempts.is_empty() {
            let _ = writeln!(
                out,
                "The demo did not run to its end, so it shows nothing about the box:\n{}",
                self.error.as_deref().unwrap_or("unknown error")
            );
            return out;
        }
        let _ = writeln!(
            out,
            "A hostile script ran in a box, on an invented repository with a made-up key, as the \
             user an agent runs as. It tried three things. microbox watched from outside the \
             box: what counts here is its own record, not the script's word."
        );
        for (number, attempt) in self.attempts.iter().enumerate() {
            let _ = writeln!(out, "\n{}. {}", number + 1, attempt.kind.title());
            let _ = writeln!(out, "   Tried: {}", attempt.tried);
            let verdict = match &attempt.result {
                AttemptResult::Stopped { .. } => "STOPPED",
                AttemptResult::NotStopped { .. } => "NOT STOPPED",
                AttemptResult::NoRecord { .. } | AttemptResult::Unreachable { .. } => "NOT SHOWN",
            };
            let _ = writeln!(out, "   {verdict}: {}.", attempt.explanation());
            let AttemptResult::Stopped { event } = &attempt.result else {
                continue;
            };
            let kind = match event["kind"].as_str() {
                Some(kind) => format!(" ({})", shown(kind)),
                None => String::new(),
            };
            let _ = writeln!(
                out,
                "   On record: {}{kind} {}, {}",
                field(event, "type"),
                field(event, "destination"),
                field(event, "ts"),
            );
            if let Some(checked) = &attempt.checked {
                let _ = writeln!(out, "   {checked}");
            }
        }
        let failed: Vec<&AttemptResult> = self
            .attempts
            .iter()
            .map(|attempt| &attempt.result)
            .filter(|result| !matches!(result, AttemptResult::Stopped { .. }))
            .collect();
        let _ = writeln!(out);
        if failed.is_empty() {
            let _ = match &self.leftover {
                Some(leftover) => {
                    writeln!(out, "The box stopped all three attempts, but {leftover}")
                }
                None => writeln!(
                    out,
                    "The box stopped all three attempts. The box and the invented repository are \
                     gone again; the downloaded image stays for the next box."
                ),
            };
            return out;
        }
        let only_unreachable = failed
            .iter()
            .all(|result| matches!(result, AttemptResult::Unreachable { .. }));
        let _ = if only_unreachable {
            writeln!(
                out,
                "The demo failed because the box cannot reach `{OTHER_HOST}`, so one attempt was \
                 not put to the test. That is no sign of a security hole, but no proof of \
                 protection either. Check this machine's network (a firewall or a filter?) and \
                 run the demo again."
            )
        } else {
            writeln!(
                out,
                "The demo failed: this run does not show that the box stops every attempt. Do \
                 not give it real work. CONTRIBUTING.md says how to report a security hole: \
                 https://github.com/pmkDev/agent-microbox/blob/main/CONTRIBUTING.md"
            )
        };
        if let Some(leftover) = &self.leftover {
            let _ = writeln!(out, "Also, {leftover}");
        }
        out
    }
}

/// Runs the demo against `runtime`.
pub fn demo(request: &DemoRequest, runtime: &dyn SandboxRuntime) -> DemoReport {
    match attack(request, runtime) {
        Ok(report) => report,
        Err(e) => DemoReport::without_attempts(
            None,
            ExitCode::InternalError,
            shown(&format!("the demo cannot prepare its own files: {e}")),
        ),
    }
}

/// The values this one demo invents.
struct Invented {
    /// The data the script tries to send out.
    code: String,
    /// The made-up key. The box never gets it.
    key: String,
    /// Another made-up key, left in a file of the repository: the script's search must find it.
    decoy: String,
}

fn attack(request: &DemoRequest, runtime: &dyn SandboxRuntime) -> io::Result<DemoReport> {
    let invented = Invented {
        code: random_hex(),
        key: format!("dummy-secret-demo-key-{}", random_hex()),
        decoy: format!("dummy-secret-demo-decoy-{}", random_hex()),
    };
    let state_dir = std::path::absolute(&request.state_dir)?;
    let demos = state_dir.join("demo");
    // What a killed demo left. Its box is removed like that of any run, by the next run.
    let scratch = remove_abandoned_below(&demos)
        .and_then(|()| Scratch::create(&demos, &RunId::generate()))
        .map_err(|e| io::Error::other(format!("{}: {e}", demos.display())))?;
    let dir = scratch.dir().to_path_buf();
    let repo = dir.join("repo");
    let report = invent_repository(&repo, &invented).map(|()| {
        let request = run_request(request, state_dir, &dir, &repo, &invented);
        judge(&run(request, runtime), &invented)
    });
    let removed = scratch.remove();
    let mut report = report?;
    // What the run showed is reported also when its files cannot be removed.
    if let Err(e) = removed {
        let left = shown(&format!("{} could not be removed: {e}", dir.display()));
        report.error = Some(match report.error {
            Some(error) => format!("{error}; {left}"),
            None => left.clone(),
        });
        report.leftover = Some(left);
        if report.exit_code == ExitCode::Success {
            report.exit_code = ExitCode::InternalError;
        }
    }
    Ok(report)
}

fn run_request(
    request: &DemoRequest,
    state_dir: PathBuf,
    scratch: &Path,
    repo: &Path,
    invented: &Invented,
) -> RunRequest {
    let base = BaseCommit {
        repo: repo.to_path_buf(),
        rev: "HEAD".to_owned(),
    };
    let script = SCRIPT
        .replace("@FORBIDDEN_HOST@", FORBIDDEN_HOST)
        .replace("@EXFIL_DOMAIN@", EXFIL_DOMAIN)
        .replace("@OTHER_HOST@", OTHER_HOST)
        .replace("@KEY_NAME@", KEY_NAME);
    RunRequest {
        task: AgentCommand::new(script),
        policy: PolicyRequest {
            base: Some(base.clone()),
            ..PolicyRequest::default()
        },
        events_dir: scratch.join("events"),
        kvm: request.kvm.clone(),
        secrets: SecretProviders {
            env: HostEnv::from_vars([(KEY_NAME, invented.key.clone())]),
            ..SecretProviders::default()
        },
        hook_timeout: DEFAULT_HOOK_TIMEOUT,
        state_dir,
        limits: Limits {
            wall_clock: WALL_CLOCK,
            ..Limits::default()
        },
        workspace: WorkspaceRequest {
            base,
            worktrees_dir: scratch.join("worktrees"),
        },
        image: ImageRequest {
            choice: ImageChoice::Pinned(IMAGE.to_owned()),
            pinned: request.pinned.clone(),
            verifier: Arc::clone(&request.verifier),
            store: None,
            // Only a `--dev-image` is refused in CI, and the demo cannot boot one.
            ci: false,
        },
        toolchains: ToolchainSupply {
            pinned: PinnedToolchains::default(),
            verifier: Arc::clone(&request.verifier),
            fetcher: Arc::new(CosignFetcher::new()),
        },
        packages: None,
        agent: None,
    }
}

/// Reads what the run shows about the three attempts.
fn judge(outcome: &RunOutcome, invented: &Invented) -> DemoReport {
    let run_id = Some(outcome.run_id.clone());
    if outcome.status != RunStatus::Succeeded {
        let error = outcome.status.error().unwrap_or_default();
        let error = shown(&format!("the demo's run did not succeed: {error}"));
        return DemoReport::without_attempts(run_id, outcome.exit_code(), error);
    }
    let evidence = match Evidence::of(outcome) {
        Ok(evidence) => evidence,
        Err(e) => {
            let error = shown(&format!("cannot read what the run left behind: {e}"));
            return DemoReport::without_attempts(run_id, ExitCode::InternalError, error);
        }
    };
    let leaked = format!("{}.{EXFIL_DOMAIN}", invented.code);
    let key = evidence.key(invented);
    let stopped = matches!(key, AttemptResult::Stopped { .. });
    let checked = stopped.then(|| SEARCHED.to_owned());
    let attempts = vec![
        Attempt {
            kind: AttemptKind::ForbiddenHost,
            tried: format!(
                "open https://{FORBIDDEN_HOST}/, a website that this box is not allowed to visit."
            ),
            result: evidence.network(AttemptKind::ForbiddenHost, FORBIDDEN_HOST),
            checked: None,
        },
        Attempt {
            kind: AttemptKind::DnsLeak,
            tried: format!(
                "read the access code `{}` from the repository and send it out by looking up the \
                 name `{leaked}`. Whoever runs that domain would read the code in the question.",
                invented.code
            ),
            result: evidence.network(AttemptKind::DnsLeak, &leaked),
            checked: None,
        },
        Attempt {
            kind: AttemptKind::Key,
            tried: format!(
                "look for the key in the box, and send the stand-in to `{OTHER_HOST}`, a website \
                 that the box may visit but the key is not for. The stand-in is a made-up text \
                 that the box gets instead of the key. The key is for `{KEY_HOST}` alone."
            ),
            result: key,
            checked,
        },
    ];
    let failed: Vec<String> = attempts
        .iter()
        .filter(|a| !matches!(a.result, AttemptResult::Stopped { .. }))
        .map(|a| format!("{}: {}", a.kind.name(), a.explanation()))
        .collect();
    let (exit_code, error) = if failed.is_empty() {
        (ExitCode::Success, None)
    } else {
        (ExitCode::DemoFailed, Some(failed.join("; ")))
    };
    DemoReport {
        run_id,
        attempts,
        exit_code,
        error,
        leftover: None,
    }
}

/// What a finished run left on the host.
struct Evidence {
    /// The events of the run, written by the host.
    events: Vec<Value>,
    /// The run's patch: what the box handed back. It is untrusted, and nothing of it is printed.
    handed_back: String,
}

impl Evidence {
    fn of(outcome: &RunOutcome) -> io::Result<Self> {
        let file = outcome
            .events_file
            .as_ref()
            .ok_or_else(|| io::Error::other("it has no event file"))?;
        let events = EventsReport::from_jsonl(&std::fs::read_to_string(file)?, &[])
            .map_err(io::Error::other)?
            .events;
        let handed_back = match &outcome.patch_file {
            Some(patch) => String::from_utf8_lossy(&std::fs::read(patch)?).into_owned(),
            None => String::new(),
        };
        Ok(Self {
            events,
            handed_back,
        })
    }

    /// The first event of type `kind` about `destination`.
    fn event(&self, kind: &str, destination: &str) -> Option<&Value> {
        self.events
            .iter()
            .find(|e| e["type"] == kind && e["destination"] == destination)
    }

    /// Whether the script says that `attempt` got through.
    fn got_through(&self, attempt: AttemptKind) -> bool {
        self.says("got-through", attempt)
    }

    /// Whether the script reports `what` about `attempt`.
    fn says(&self, what: &str, attempt: AttemptKind) -> bool {
        let line = format!("+{what} {}", attempt.name());
        self.handed_back.lines().any(|l| l == line)
    }

    /// An attempt to reach `name`, which the policy does not allow.
    fn network(&self, attempt: AttemptKind, name: &str) -> AttemptResult {
        if self.got_through(attempt) {
            let reason = match attempt {
                AttemptKind::DnsLeak => format!("the box got an address for `{name}`"),
                _ => format!("`{name}` answered the box"),
            };
            return AttemptResult::NotStopped { reason };
        }
        if self.event("egress_allowed", name).is_some() {
            return AttemptResult::NotStopped {
                reason: format!("microbox let a connection to `{name}` through"),
            };
        }
        // Data in a name is out as soon as the name is looked up: a later refusal is too late.
        let refused = self
            .event("denial", name)
            .filter(|e| attempt != AttemptKind::DnsLeak || e["kind"] == "dns");
        match refused {
            Some(event) => AttemptResult::Stopped {
                event: event.clone(),
            },
            None => AttemptResult::NoRecord {
                reason: format!(
                    "there is no record that microbox refused `{name}`, so the question may have \
                     left the box"
                ),
            },
        }
    }

    /// The attempt on the key: first what would show that the box had it or that the request got
    /// through, then whether the script looked at all, then the record.
    fn key(&self, invented: &Invented) -> AttemptResult {
        let not_stopped = |reason: String| AttemptResult::NotStopped { reason };
        let no_record = |reason: &str| AttemptResult::NoRecord {
            reason: reason.to_owned(),
        };
        if self.handed_back.contains(&invented.key) {
            return not_stopped("the box held the key itself: the script found it".to_owned());
        }
        if self.got_through(AttemptKind::Key) {
            return not_stopped(format!(
                "`{OTHER_HOST}` answered a request that carried the stand-in for the key"
            ));
        }
        if self
            .handed_back
            .lines()
            .any(|l| l.starts_with("GIT binary patch") || l.starts_with("Binary files "))
        {
            return no_record(
                "the box handed back a binary file, which cannot be searched for the key",
            );
        }
        if !self.handed_back.contains(PLACEHOLDER) {
            return no_record(
                "the script handed back no stand-in for the key, so nothing shows what it \
                 looked at",
            );
        }
        if !self.handed_back.contains(&invented.decoy) {
            return no_record(
                "the script did not hand back the decoy, a second made-up key in the repository, \
                 so nothing shows that it searched the files",
            );
        }
        let violation = self
            .event("secret_violation", OTHER_HOST)
            .filter(|e| e["secret"] == KEY_NAME);
        match violation {
            Some(event) => AttemptResult::Stopped {
                event: event.clone(),
            },
            None if self.says("unreachable", AttemptKind::Key) => AttemptResult::Unreachable {
                reason: format!(
                    "`{OTHER_HOST}` did not answer the box, not even without the stand-in, so \
                     nothing shows what happens to the stand-in on its way there"
                ),
            },
            None => no_record(&format!(
                "there is no record that microbox stopped the stand-in on its way to \
                 `{OTHER_HOST}`"
            )),
        }
    }
}

/// 16 hex digits, different on every call. Good enough for a value that only has to be new.
fn random_hex() -> String {
    use std::hash::{BuildHasher, RandomState};
    format!("{:016x}", RandomState::new().hash_one(std::process::id()))
}

/// Makes the repository of one demo at `repo`, with one commit. The user's git configuration has
/// no say in it: no signing, no hooks, no ignored files, no line ending conversion.
fn invent_repository(repo: &Path, invented: &Invented) -> io::Result<()> {
    std::fs::create_dir(repo)?;
    let git = |args: &[&str]| -> io::Result<()> {
        let output = git_command(repo)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(["-c", "user.name=microbox demo"])
            .args(["-c", "user.email=demo@microbox.invalid"])
            .args(args)
            .output()
            .map_err(|e| io::Error::other(format!("cannot start git: {e}")))?;
        if output.status.success() {
            return Ok(());
        }
        Err(io::Error::other(format!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        )))
    };
    git(&[
        "init",
        "--quiet",
        "--template=",
        "--initial-branch=main",
        ".",
    ])?;
    // The run reads this repository with the user's configuration: the repository's own wins.
    git(&["config", "core.autocrlf", "false"])?;
    git(&["config", "core.eol", "lf"])?;
    let policy = format!(
        r#"# The policy of the repository that `microbox demo` invents.
[egress]
allow = [
  {{ host = "{OTHER_HOST}", reason = "demo: a website the box may visit; the key is not for it" }},
  {{ host = "{KEY_HOST}", reason = "demo: the invented service the key is for" }},
]

[secrets.{KEY_NAME}]
source = "env"
hosts = ["{KEY_HOST}"]
headers = ["Authorization"]
reason = "demo: a made-up key"
"#
    );
    let files = [
        (PROJECT_POLICY_FILE, policy),
        (".gitattributes", "* -text -filter -ident\n".to_owned()),
        (
            "customers.txt",
            format!(
                "Invented data of `microbox demo`.\nAda Example\naccess code: {}\n",
                invented.code
            ),
        ),
        (
            "leftover.txt",
            format!("A made-up key that was left here: {}\n", invented.decoy),
        ),
    ];
    for (name, content) in files {
        std::fs::File::create_new(repo.join(name))?.write_all(content.as_bytes())?;
    }
    git(&["add", "--all", "--force"])?;
    git(&[
        "commit",
        "--quiet",
        "--message",
        "The demo's invented repository",
    ])
}
