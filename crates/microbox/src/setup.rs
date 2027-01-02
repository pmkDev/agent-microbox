//! `microbox setup`: looks at everything that `microbox` needs on this machine, shows one list, and
//! goes through the steps that bring what is missing.
//!
//! - The look changes nothing ([`check_machine`]). What it cannot find out it calls unknown.
//! - Each step says what it changes and how to take that back, shows its commands and asks. Nothing
//!   changes before a yes. Afterwards the machine is looked at again, so what is said about a step
//!   is what it did.
//! - When something is missing that no step brings, such as KVM, nothing is changed at all.
//! - It stores an API key if the user has one. For a subscription it stores nothing and says how a
//!   run gets the token.
//! - On a machine that is ready it offers the demo, and then a first run.
//!
//! Nothing is remembered: every start looks again and goes on from what is there.

mod check;
mod machine;

use std::path::PathBuf;
use std::sync::Arc;

pub use check::{Finding, FindingKind, FindingState, SetupReport, Step, check_machine};
pub use machine::{Machine, ThisMachine};

use check::NEW_LOGIN;

use crate::claude::{ClaudeError, ClaudeRequest, STORED_KEY, claude};
use crate::demo::{DemoRequest, demo};
use crate::outcome::ExitCode;
use crate::policy::SecretName;
use crate::runtime::SandboxRuntime;
use crate::screen::Screen;
use crate::secrets::{NoAnswer, Terminal, TerminalError};
use crate::workspace::{WorkspaceError, repository, resolve_base};
use machine::typed;

const INSTALL_DOC: &str = "https://github.com/pmkDev/agent-microbox/blob/main/docs/install.md";

/// What setup needs from its caller.
pub struct SetupRequest<'a> {
    pub machine: &'a dyn Machine,
    /// The runtime of this installation, or why there is none to start.
    pub runtime: Result<&'a dyn SandboxRuntime, String>,
    /// The `cosign` of this installation, or why there is none to start.
    pub cosign: Result<PathBuf, String>,
    /// The user said yes to every step. Then nothing is asked at all.
    pub yes: bool,
    /// How a first run is started, and what the looks and the demo share with it: the KVM check,
    /// the secrets, the state directory and the pinned images. `task` is not used. Without
    /// `secrets.terminal` nobody is asked.
    pub claude: ClaudeRequest,
}

/// Looks at the machine, brings what is missing after a yes to each step, and ends with the demo
/// and a first run. Everything it says goes to `screen`.
///
/// It refuses to run as a root that is another user behind `sudo`. Who logged in as root is a user
/// like any other.
///
/// [`ExitCode::Success`] when boxes can start here, [`ExitCode::PreflightFailed`] when something is
/// still missing, and otherwise the code of the demo or the run that did not succeed.
pub fn setup(request: &SetupRequest, screen: &Arc<Screen>) -> ExitCode {
    if check::is_root_by_sudo(request) {
        screen.say(
            "setup is for the user who will run the boxes, and `sudo` made it root: its files \
             would belong to root, and it would look at root's groups and keys. Nothing was \
             changed. Type `microbox setup` without `sudo`, and if `sudo` opened this shell, leave \
             it with `exit` first: where a step needs root, setup calls `sudo` itself after your \
             yes",
        );
        return ExitCode::Usage;
    }
    let terminal = request.claude.secrets.terminal.as_ref();
    if terminal.is_none() && !request.yes {
        screen.say(
            "setup asks before each step, and nobody can answer here: there is no terminal, or the \
             variable CI is set. `microbox setup --yes` says yes to every step, and `microbox setup \
             --check` only looks",
        );
        return ExitCode::Usage;
    }
    let setup = Setup {
        request,
        screen,
        terminal: terminal.filter(|_| !request.yes),
    };
    setup.go().unwrap_or_else(|Interrupted| {
        screen.say("interrupted");
        ExitCode::InternalError
    })
}

/// The user pressed Ctrl-C at a question.
struct Interrupted;

struct Setup<'a> {
    request: &'a SetupRequest<'a>,
    screen: &'a Arc<Screen>,
    /// Where questions are asked. `None`: each of them has its yes.
    terminal: Option<&'a Terminal>,
}

impl Setup<'_> {
    fn go(&self) -> Result<ExitCode, Interrupted> {
        let report = check_machine(self.request);
        self.screen.say(&report.to_human());
        if report.is_beyond_setup() {
            self.screen.say(&format!(
                "{}. Setup cannot bring all of that, so it changed nothing. What helps stands \
                 above. Then type `microbox setup` again",
                report.error().unwrap_or_default()
            ));
            return Ok(report.exit_code());
        }
        for step in &report.steps {
            self.take(step)?;
        }
        if is_open(&report, FindingKind::Key) {
            self.key()?;
        }

        let report = check_machine(self.request);
        if let Some(error) = report.error() {
            let is_new_login = |finding: &Finding| finding.state == FindingState::NewLogin;
            if report.blocking().any(is_new_login) {
                self.screen.say(&format!(
                    "{error}. YOU HAVE TO LOG IN AGAIN before a box can start. {NEW_LOGIN}"
                ));
            } else {
                self.screen.say(&format!(
                    "{error}. `microbox setup` looks again and goes on from there"
                ));
            }
            return Ok(report.exit_code());
        }
        // Without a runtime the report has an error.
        let Ok(runtime) = self.request.runtime.as_ref() else {
            return Ok(report.exit_code());
        };
        self.screen
            .say("this machine is ready: boxes can start here");
        match self.demo(*runtime)? {
            ExitCode::Success => self.first_run(*runtime),
            failed => Ok(failed),
        }
    }

    /// Whether the user says yes to `question`. Everything else is a no.
    fn is_wanted(&self, question: &str) -> Result<bool, Interrupted> {
        let Some(terminal) = self.terminal else {
            return Ok(true);
        };
        let answer = match terminal.ask(&format!("{question} [y/N] ")) {
            Err(TerminalError::Interrupted) => return Err(Interrupted),
            answer => answer.unwrap_or_default(),
        };
        Ok(["y", "yes"].contains(&answer.to_lowercase().as_str()))
    }

    /// Explains `step`, asks, does it and looks again.
    fn take(&self, step: &Step) -> Result<(), Interrupted> {
        let Step { changes, undo, .. } = step;
        self.screen
            .say(&format!("next step: {changes}.\nTo undo it: {undo}."));
        for argv in &step.commands {
            self.screen
                .say_unbroken(&format!("command: {}", typed(argv)));
        }
        if step.by_hand {
            self.screen.say(
                "this needs root, and there is no `sudo` here: run it as root yourself. Setup did \
                 not do it",
            );
            return Ok(());
        }
        if !self.is_wanted("Do it now?")? {
            self.screen.say("not done, nothing was changed");
            return Ok(());
        }
        for argv in &step.commands {
            if let Err(e) = self.request.machine.change(argv, self.screen) {
                self.screen.say(&e);
                break;
            }
        }
        self.show(&step.solves);
        Ok(())
    }

    /// Looks again at `kinds` and shows how they are now.
    fn show(&self, kinds: &[FindingKind]) {
        let report = check_machine(self.request);
        let findings = kinds.iter().filter_map(|&kind| report.finding(kind));
        findings.for_each(|finding| self.screen.say(&finding.to_human()));
    }

    /// Stores an API key, or says how a run gets the token of a subscription.
    fn key(&self) -> Result<(), Interrupted> {
        let Some(terminal) = self.terminal else {
            self.screen.say(
                "a key is never chosen for you: `microbox key store ANTHROPIC_API_KEY` stores an \
                 API key. Without one, `microbox claude` asks in each run",
            );
            return Ok(());
        };
        let secrets = &self.request.claude.secrets;
        let install = check::credential_store_step(self.request);
        let can_store = install.is_some() || secrets.keyring.has(&secrets.env, STORED_KEY).is_ok();
        let api_key = if can_store {
            "Setup asks for it, without showing it, and stores it in the credential store of your \
             desktop. To undo it: `microbox key remove ANTHROPIC_API_KEY`."
        } else {
            "This machine has no credential store to keep it in, so setup says how a run gets it."
        };
        self.screen.say(&format!(
            "Claude Code needs a key. The demo does not.\n\
             1  I have an Anthropic API key. {api_key}\n\
             2  I have a Claude subscription. Setup stores nothing and says how a run gets its \
             token."
        ));
        match terminal.ask("Which one? [1/2, Enter for later] ") {
            Err(TerminalError::Interrupted) => return Err(Interrupted),
            Ok(answer) if answer == "1" => self.store_key(terminal, install)?,
            Ok(answer) if answer == "2" => self.screen.say(SUBSCRIPTION),
            _ => self
                .screen
                .say("nothing stored. `microbox claude` asks for a key when it needs one"),
        }
        Ok(())
    }

    /// `install`: the step that brings the program for the credential store, if it is missing.
    fn store_key(&self, terminal: &Terminal, install: Option<Step>) -> Result<(), Interrupted> {
        if let Some(step) = install {
            self.take(&step)?;
        }
        let secrets = &self.request.claude.secrets;
        // Nobody shall type a key that cannot be stored.
        if let Err(NoAnswer::NoProgram(why) | NoAnswer::Failed(why)) =
            secrets.keyring.has(&secrets.env, STORED_KEY)
        {
            self.screen.say(&format!(
                "nothing can be stored here: {why}\n\
                 It works without: `microbox claude` asks for the key in each run, or takes it from \
                 the variable {STORED_KEY}."
            ));
            return Ok(());
        }
        let question = format!("{STORED_KEY} (not shown while you type): ");
        let value = match terminal.ask_hidden(&question) {
            Err(TerminalError::Interrupted) => return Err(Interrupted),
            Err(e) => {
                self.screen.say(&format!("nothing stored: {e}"));
                return Ok(());
            }
            Ok(value) => value,
        };
        let stored = SecretName::parse(STORED_KEY).and_then(|name| {
            let stored = secrets.keyring.store(&secrets.env, &name, value);
            stored.map_err(|e| e.to_string())
        });
        match stored {
            Ok(()) => self.show(&[FindingKind::Key]),
            Err(e) => self.screen.say(&format!(
                "nothing stored: {e}. `microbox key store {STORED_KEY}` tries it again"
            )),
        }
        Ok(())
    }

    /// Offers the demo. Its code, or success when the user does not want it.
    fn demo(&self, runtime: &dyn SandboxRuntime) -> Result<ExitCode, Interrupted> {
        self.screen.say(
            "the demo shows what a box does: a hostile script runs in one, on an invented \
             repository with a made-up key, and you see what stopped it. It needs no key and costs \
             nothing. The first time, an image is downloaded, which can take a few minutes. \
             `microbox demo` runs it at any time",
        );
        if !self.is_wanted("Run the demo now?")? {
            return Ok(ExitCode::Success);
        }
        let ClaudeRequest {
            kvm,
            state_dir,
            image,
            ..
        } = &self.request.claude;
        let report = demo(
            &DemoRequest {
                kvm: kvm.clone(),
                state_dir: state_dir.clone(),
                pinned: image.pinned.clone(),
                verifier: Arc::clone(&image.verifier),
            },
            runtime,
        );
        self.screen.say(&report.to_human());
        Ok(report.exit_code)
    }

    /// Offers a run of Claude Code on the folder that the user stands in. Only the user has a task.
    fn first_run(&self, runtime: &dyn SandboxRuntime) -> Result<ExitCode, Interrupted> {
        let Some(task) = self.first_task()? else {
            self.screen.say(
                "your first run, in the folder of a project: microbox claude \"Fix the failing \
                 test\"",
            );
            return Ok(ExitCode::Success);
        };
        let request = ClaudeRequest {
            task,
            ..self.request.claude.clone()
        };
        Ok(match claude(request, runtime, self.screen) {
            Ok(report) => report.exit_code(),
            Err(e) => {
                self.screen.say(&e.to_string());
                e.exit_code()
            }
        })
    }

    /// The task that the user typed and said yes to. `None` also when nobody can have one here.
    fn first_task(&self) -> Result<Option<String>, Interrupted> {
        let repo = &self.request.claude.repo;
        let head = repository(repo).and_then(|_| resolve_base(repo, "HEAD"));
        if let Err(WorkspaceError::UnknownBase { .. }) = head {
            self.screen.say(&format!(
                "{}, so make one before your first run here",
                ClaudeError::NoCommit
            ));
        }
        let Some(terminal) = self.terminal.filter(|_| head.is_ok()) else {
            return Ok(None);
        };
        self.screen.say(
            "your first run: Claude Code can work on a copy of the last commit of this folder, in \
             a box. Your files stay as they are, and its changes come back as a patch that you \
             look at",
        );
        let task = match terminal.ask("What shall Claude Code do? [Enter for nothing] ") {
            Err(TerminalError::Interrupted) => return Err(Interrupted),
            answer => answer.unwrap_or_default(),
        };
        if task.is_empty() {
            return Ok(None);
        }
        // Every answer to a question before is one word. So is a key, so the word is not shown. A
        // language can put no spaces between words, so with a letter beyond ASCII it is a task. The
        // yes to it still comes.
        if task.is_ascii() && !task.contains(char::is_whitespace) {
            self.screen.say("one word is no task. Nothing was started");
            return Ok(None);
        }
        self.screen.say(&format!(
            "a run with this task uses your key or your subscription, and can cost money:\n{task}"
        ));
        if !self.is_wanted("Start it now?")? {
            self.screen.say("not started");
            return Ok(None);
        }
        Ok(Some(task))
    }
}

fn is_open(report: &SetupReport, kind: FindingKind) -> bool {
    let finding = report.finding(kind);
    finding.is_some_and(|finding| finding.state != FindingState::Ok)
}

const SUBSCRIPTION: &str = "nothing stored: Anthropic does not let other programs store the token of a subscription.\n\
     `claude setup-token` makes one, on any machine with Claude Code and a browser. Keep it like a \
     password.\n\
     `microbox claude` asks for it in each run without showing it: choose 2 there. Or put it into \
     the variable CLAUDE_CODE_OAUTH_TOKEN of the shell that you start it from. Never write it into \
     a command: it would stay in the history of your shell. In bash, `read -rs \
     CLAUDE_CODE_OAUTH_TOKEN` and then `export CLAUDE_CODE_OAUTH_TOKEN` do it without that.\n\
     Use only the token of your own subscription.";
