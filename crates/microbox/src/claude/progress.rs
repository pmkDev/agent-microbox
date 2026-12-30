//! Signs of life while `run()` works: the elapsed time, what is happening, and what the host
//! refused. All of it is known to the host. The box is not asked and its output is not shown.
//!
//! The run is not changed for this. Its two partners, the runtime and the download of the agent
//! bundle, are wrapped, and what the run asks of them says how far it is.

use std::collections::BTreeSet;
use std::fs::File;
use std::io::Read;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::agent::{AgentFetcher, DownloadError};
use crate::events::{EgressEvent, RuntimeLogParser};
use crate::patch::UntrustedPatch;
use crate::runtime::{
    Activity, AgentCommand, BoxId, BoxSpec, CopyIn, ExecResult, RuntimeError, SandboxRuntime,
    SecretViolation,
};
use crate::screen::{Screen, visible};

/// How often the live line counts on.
const TICK: Duration = Duration::from_secs(1);
/// How often a line says that the agent still works, where no line can be written over.
const REMINDER: Duration = Duration::from_secs(60);
/// The shortest pause between two looks at the runtime log. A look reads the whole log, so the
/// pause grows with the time a look takes.
const LOOK: Duration = Duration::from_secs(2);
/// How many refused destinations are named. The agent chooses the names and could invent more.
const NAMED: usize = 20;

/// What the run is doing.
#[derive(Debug)]
enum Stage {
    /// Nothing is shown yet: the checks take no time, and then the run may ask for a key on the
    /// same terminal.
    Quiet,
    Preparing,
    Downloading {
        what: String,
        /// The file the download is written to; its size is the progress.
        into: Option<File>,
        size: u64,
    },
    Starting,
    Working,
    Collecting,
    Done,
}

#[derive(Debug)]
struct State {
    stage: Stage,
    /// When something was shown for the first time.
    since: Instant,
    /// Requests refused so far.
    refused: usize,
    named: BTreeSet<String>,
}

/// Where the run is, as its wrapped partners report it, and on the screen.
#[derive(Debug)]
pub(super) struct Progress {
    screen: Arc<Screen>,
    state: Mutex<State>,
    changed: Condvar,
}

impl Progress {
    /// Runs `work` and shows its progress on `screen` until it returns or panics.
    pub(super) fn show<T>(screen: &Arc<Screen>, work: impl FnOnce(&Arc<Self>) -> T) -> T {
        let progress = Arc::new(Self {
            screen: Arc::clone(screen),
            state: Mutex::new(State {
                stage: Stage::Quiet,
                since: Instant::now(),
                refused: 0,
                named: BTreeSet::new(),
            }),
            changed: Condvar::new(),
        });
        std::thread::scope(|scope| {
            scope.spawn(|| progress.tick());
            let _done = OnDrop(|| progress.enter(Stage::Done));
            work(&progress)
        })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Goes to `stage`. Where no line can be written over, that is worth a line.
    fn enter(&self, stage: Stage) {
        let mut state = self.state();
        if matches!(state.stage, Stage::Quiet) {
            state.since = Instant::now();
        }
        let same = std::mem::discriminant(&state.stage) == std::mem::discriminant(&stage);
        state.stage = stage;
        if !same
            && !self.screen.is_live()
            && let Some(text) = state.text()
        {
            self.screen.say(&text);
        }
        drop(state);
        self.changed.notify_all();
    }

    /// Shows the time go by, until the stage is `Done`.
    fn tick(&self) {
        let live = self.screen.is_live();
        let pause = if live { TICK } else { REMINDER };
        let mut state = self.state();
        loop {
            match (state.text(), &state.stage) {
                (_, Stage::Done) => break,
                (Some(text), _) if live => self.screen.live_line(&text),
                _ => {}
            }
            let (next, waited) = self
                .changed
                .wait_timeout(state, pause)
                .unwrap_or_else(|e| e.into_inner());
            state = next;
            if waited.timed_out()
                && !live
                && let Some(text) = state.text()
            {
                self.screen.say(&text);
            }
        }
        drop(state);
        self.screen.end_live_line();
    }

    /// Takes over what the host refused so far, and names each new destination once.
    fn refused(&self, lines: &[String], violations: &[SecretViolation]) {
        let events = RuntimeLogParser::new().parse_lines(lines.iter().map(String::as_str));
        let mut messages = Vec::new();
        for event in &events {
            if let EgressEvent::Denial(denial) = event {
                messages.push(format!("refused: {}", visible(&denial.destination)));
            }
        }
        for violation in violations {
            messages.push(format!(
                "refused: the stand-in for {} on its way to {}",
                violation.secret,
                visible(&violation.destination)
            ));
        }
        let mut state = self.state();
        state.refused = messages.len();
        for message in messages {
            if state.named.len() >= NAMED {
                break;
            }
            if state.named.insert(message.clone()) {
                self.screen.say(&message);
            }
        }
    }

    pub(super) fn elapsed(&self) -> Duration {
        self.state().since.elapsed()
    }
}

impl State {
    /// The one line that says what is happening; `None` while there is nothing to say.
    fn text(&self) -> Option<String> {
        let doing = match &self.stage {
            Stage::Quiet | Stage::Done => return None,
            Stage::Preparing => {
                "preparing the box. The first time, its image is downloaded".to_owned()
            }
            Stage::Downloading { what, into, size } => {
                let there = into.as_ref().and_then(|file| file.metadata().ok());
                let there = there.map_or(0, |file| file.len());
                format!(
                    "downloading {what}, only this once: {} of {} MB",
                    megabytes(there),
                    megabytes(*size)
                )
            }
            Stage::Starting => "starting the box".to_owned(),
            Stage::Working => "Claude Code works in the box".to_owned(),
            Stage::Collecting => "collecting the changes".to_owned(),
        };
        let refused = match self.refused {
            0 => String::new(),
            n => format!(", {n} request(s) refused"),
        };
        Some(format!(
            "[{}] {doing}{refused}",
            minutes(self.since.elapsed())
        ))
    }
}

fn megabytes(bytes: u64) -> u64 {
    bytes / 1_000_000
}

/// `<minutes>:<seconds>`
pub(super) fn minutes(time: Duration) -> String {
    let seconds = time.as_secs();
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

/// Runs its closure when it is dropped, a panic included.
struct OnDrop<F: FnMut()>(F);

impl<F: FnMut()> Drop for OnDrop<F> {
    fn drop(&mut self) {
        (self.0)();
    }
}

/// The runtime of the run, with [`Progress`] looking on. Every call goes to `inner` unchanged.
pub(super) struct WatchedRuntime<'a> {
    pub(super) inner: &'a dyn SandboxRuntime,
    pub(super) progress: &'a Progress,
}

impl WatchedRuntime<'_> {
    /// Reads what the host refused until `ended`.
    fn look_for_refusals(&self, id: &BoxId, ended: &(Mutex<bool>, Condvar)) {
        let (ended, wake) = ended;
        let mut pause = LOOK;
        let mut done = ended.lock().unwrap_or_else(|e| e.into_inner());
        while !*done {
            done = wake
                .wait_timeout(done, pause)
                .unwrap_or_else(|e| e.into_inner())
                .0;
            if *done {
                break;
            }
            drop(done);
            let started = Instant::now();
            // The run reads both again at the end, and there an error counts.
            if let Ok(lines) = self.inner.runtime_log(id) {
                let violations = self.inner.secret_violations(id).unwrap_or_default();
                self.progress.refused(&lines, &violations);
            }
            pause = LOOK.max(started.elapsed() * 20);
            done = ended.lock().unwrap_or_else(|e| e.into_inner());
        }
    }
}

/// The compiler misses only a method without a default. For the others clippy does: `inner` might
/// answer something else than the default.
#[deny(clippy::missing_trait_methods)]
impl SandboxRuntime for WatchedRuntime<'_> {
    fn version(&self) -> Result<String, RuntimeError> {
        self.inner.version()
    }

    fn check_host(&self) -> Result<(), RuntimeError> {
        self.inner.check_host()
    }

    fn start(&self, spec: &BoxSpec) -> Result<BoxId, RuntimeError> {
        self.progress.enter(Stage::Starting);
        self.inner.start(spec)
    }

    fn copy_in(
        &self,
        id: &BoxId,
        what: CopyIn<'_>,
        archive: &mut dyn Read,
    ) -> Result<(), RuntimeError> {
        self.inner.copy_in(id, what, archive)
    }

    fn exec(
        &self,
        id: &BoxId,
        command: &AgentCommand,
        activity: &Activity,
    ) -> Result<ExecResult, RuntimeError> {
        self.progress.enter(Stage::Working);
        let ended = (Mutex::new(false), Condvar::new());
        std::thread::scope(|scope| {
            scope.spawn(|| self.look_for_refusals(id, &ended));
            let _done = OnDrop(|| {
                *ended.0.lock().unwrap_or_else(|e| e.into_inner()) = true;
                ended.1.notify_all();
            });
            self.inner.exec(id, command, activity)
        })
    }

    fn collect_patch(&self, id: &BoxId, limit_bytes: u64) -> Result<UntrustedPatch, RuntimeError> {
        self.progress.enter(Stage::Collecting);
        self.inner.collect_patch(id, limit_bytes)
    }

    fn runtime_log(&self, id: &BoxId) -> Result<Vec<String>, RuntimeError> {
        self.inner.runtime_log(id)
    }

    fn secret_violations(&self, id: &BoxId) -> Result<Vec<SecretViolation>, RuntimeError> {
        self.inner.secret_violations(id)
    }

    fn login_state(&self, id: &BoxId) -> Result<Vec<String>, RuntimeError> {
        self.inner.login_state(id)
    }

    /// The run's first question after it has loaded the secrets: from here on nobody is asked, so
    /// the terminal is free.
    fn leftovers(&self) -> Result<Vec<BoxId>, RuntimeError> {
        self.progress.enter(Stage::Preparing);
        self.inner.leftovers()
    }

    fn box_home(&self, id: &BoxId) -> Result<PathBuf, RuntimeError> {
        self.inner.box_home(id)
    }

    fn destroy(&self, id: &BoxId) -> Result<(), RuntimeError> {
        self.inner.destroy(id)
    }
}

/// The download of the agent bundle, with [`Progress`] looking on.
#[derive(Debug)]
pub(super) struct WatchedFetcher {
    pub(super) inner: Arc<dyn AgentFetcher>,
    /// What is downloaded, for people.
    pub(super) what: String,
    pub(super) progress: Arc<Progress>,
}

impl AgentFetcher for WatchedFetcher {
    fn fetch(&self, url: &str, size: u64, out: File) -> Result<(), DownloadError> {
        self.progress.enter(Stage::Downloading {
            what: self.what.clone(),
            into: out.try_clone().ok(),
            size,
        });
        let done = self.inner.fetch(url, size, out);
        self.progress.enter(Stage::Preparing);
        done
    }
}
