//! The `keyring` provider: the desktop's credential store (Secret Service) through `secret-tool`.
//!
//! Each secret is one item with the attributes `service=microbox` and `name=<NAME>`. The value goes
//! to `secret-tool store` on stdin and comes back from `secret-tool lookup` on stdout, never as an
//! argument. When the store is locked, the desktop asks the user to unlock it; how long microbox
//! waits for that is limited.

use std::io::{ErrorKind, Read, Write};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use super::{HostEnv, Redactor, SecretError, SecretValue, check_value, without_line_break};
use crate::policy::SecretName;

/// Holds the token of a Claude subscription. microbox stores none: Anthropic does not allow
/// that to other programs (<https://code.claude.com/docs/en/legal-and-compliance>).
const SUBSCRIPTION_TOKEN: &str = "CLAUDE_CODE_OAUTH_TOKEN";
/// How everything begins that Anthropic hands out. Claude Code itself (2.1.358) knows the token of
/// `claude setup-token` by `oat` after it; other logins of an account have other words there.
const ANTHROPIC_START: &str = "sk-ant-";
/// What follows in the keys of the API, the only ones that microbox stores.
const API_KEYS: [&str; 2] = ["api", "admin"];
/// Enough for a user to answer the desktop's question for the password of the store.
const TIMEOUT: Duration = Duration::from_secs(120);
/// Enough for an answer that needs nobody.
const QUICK: Duration = Duration::from_secs(10);
/// How much of each output of `secret-tool` is read.
const MAX_OUTPUT: u64 = 64 * 1024;
/// How much of its stderr goes into an error message.
const REASON_CHARS: usize = 600;
/// What `secret-tool` needs besides the variables every child gets, to find the session bus.
const BUS_VARIABLES: [&str; 2] = ["DBUS_SESSION_BUS_ADDRESS", "XDG_RUNTIME_DIR"];

const NEEDS: &str = "microbox needs a running, unlocked credential store (Secret Service, such as \
                     GNOME Keyring). WSL2, a login over SSH and a server usually have none";

/// Why the credential store gives no answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum NoAnswer {
    /// `secret-tool` is not installed. What it says holds the reason.
    NoProgram(String),
    /// The store is not there, or something else went wrong.
    Failed(String),
}

impl NoAnswer {
    /// As the error of an action on the value `name`.
    fn about(self, name: &str) -> SecretError {
        match self {
            Self::NoProgram(why) | Self::Failed(why) => problem(name, &why),
        }
    }
}

/// The credential store of the user's desktop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Keyring {
    program: PathBuf,
    timeout: Duration,
}

/// Whether `value` holds a credential of Anthropic that is no API key.
fn belongs_to_a_login(value: &str) -> bool {
    value
        .split(ANTHROPIC_START)
        .skip(1)
        .any(|rest| !API_KEYS.iter().any(|kind| rest.starts_with(kind)))
}

impl Default for Keyring {
    fn default() -> Self {
        Self::new()
    }
}

impl Keyring {
    /// `secret-tool` from `PATH`.
    pub fn new() -> Self {
        Self::with_program("secret-tool")
    }

    /// A specific `secret-tool` executable.
    pub fn with_program(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            timeout: TIMEOUT,
        }
    }

    /// Replaces the time limit of one call (default 120 s).
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Whether a value may be stored under `name`: not the token of a Claude subscription. For a
    /// caller that wants to know before it asks the user for the value.
    pub fn check_name(name: &SecretName) -> Result<(), SecretError> {
        if takes(name.as_str()) {
            return Ok(());
        }
        Err(SecretError::SubscriptionToken {
            name: name.to_string(),
        })
    }

    /// Stores `value` under `name`, in place of an earlier one. A line break at its end is
    /// dropped; a value no run could use is refused, and so is the token of a Claude
    /// subscription, by its name and by its look.
    pub fn store(
        &self,
        env: &HostEnv,
        name: &SecretName,
        value: SecretValue,
    ) -> Result<(), SecretError> {
        Self::check_name(name)?;
        // Anywhere in it: a token pasted with a space or a `Bearer` in front is one too.
        if belongs_to_a_login(value.expose()) {
            return Err(SecretError::SubscriptionToken {
                name: name.to_string(),
            });
        }
        let value = without_line_break(value);
        check_value(name.as_str(), &value)?;
        let label = format!("--label=microbox: {name}");
        let (success, output) = self
            .call(
                env,
                &["store", &label],
                name.as_str(),
                Some(value.clone()),
                self.timeout,
            )
            .map_err(|e| e.about(name.as_str()))?;
        if success {
            return Ok(());
        }
        let redactor = Redactor::from_values([(name.as_str(), &value)]);
        Err(failed(name.as_str(), &output, &redactor))
    }

    /// Removes the value under `name`. An error when nothing was removed.
    pub fn remove(&self, env: &HostEnv, name: &SecretName) -> Result<(), SecretError> {
        let (success, output) = self
            .call(env, &["clear"], name.as_str(), None, self.timeout)
            .map_err(|e| e.about(name.as_str()))?;
        if success {
            return Ok(());
        }
        if output.stderr.is_empty() {
            return Err(problem(
                name.as_str(),
                "nothing was removed: the credential store has no value under this name, or it is \
                 locked",
            ));
        }
        Err(failed(name.as_str(), &output, &Redactor::default()))
    }

    /// The value under `name`, without a line break at its end.
    pub(crate) fn read(&self, env: &HostEnv, name: &str) -> Result<SecretValue, SecretError> {
        let (success, output) = self
            .call(env, &["lookup"], name, None, self.timeout)
            .map_err(|e| e.about(name))?;
        // It is a value only if it is text; no error may say more about it.
        let value = String::from_utf8(output.stdout.clone())
            .map(SecretValue::new)
            .map_err(|_| problem(name, "the stored value is not text"))?;
        if success {
            return Ok(without_line_break(value));
        }
        // The same silence for no value and for a store that cannot ask for its password.
        if output.stderr.is_empty() {
            let way_out = if takes(name) {
                format!("`microbox key store {name}` stores one")
            } else {
                format!("Let the run ask for it: `--secret-source {name}=prompt`")
            };
            return Err(problem(
                name,
                &format!(
                    "the credential store has no value under this name, or it is locked and \
                     nobody could be asked to unlock it. {way_out}"
                ),
            ));
        }
        let redactor = Redactor::from_values([(name, &value)]);
        Err(failed(name, &output, &redactor))
    }

    /// Whether the store has a value under `name`. It is not unlocked for that, so nobody is asked
    /// for its password, and a value in a locked one counts too.
    pub(crate) fn has(&self, env: &HostEnv, name: &str) -> Result<bool, NoAnswer> {
        let timeout = self.timeout.min(QUICK);
        let (success, output) = self.call(env, &["search"], name, None, timeout)?;
        // The number of the item comes first. The value is among what follows, if the store is
        // unlocked, and is dropped here.
        if output.stdout.starts_with(b"[") {
            return Ok(true);
        }
        if success {
            return Ok(false);
        }
        Err(NoAnswer::Failed(why(&output, &Redactor::default())))
    }

    /// Runs `secret-tool <args> service microbox name <name>` with `input` on its stdin. Returns
    /// whether it succeeded, and its output.
    fn call(
        &self,
        env: &HostEnv,
        args: &[&str],
        name: &str,
        input: Option<SecretValue>,
        timeout: Duration,
    ) -> Result<(bool, Output), NoAnswer> {
        let mut command = env.command(&self.program);
        for variable in BUS_VARIABLES {
            // Absent when a secret was read from it: the `env` provider takes that away first.
            if let Some(value) = env.get(variable) {
                command.env(variable, value);
            }
        }
        let mut child = command
            .args(args)
            .args(["service", "microbox", "name", name])
            .stdin(input.as_ref().map_or_else(Stdio::null, |_| Stdio::piped()))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| {
                let why = format!(
                    "cannot start `{}` ({e}). Install it (package `libsecret-tools` in Debian and \
                     Ubuntu, `libsecret` elsewhere). {NEEDS}",
                    self.program.display()
                );
                match e.kind() {
                    ErrorKind::NotFound => NoAnswer::NoProgram(why),
                    _ => NoAnswer::Failed(why),
                }
            })?;
        if let Some((mut stdin, input)) = child.stdin.take().zip(input) {
            // On a thread, so that a program that reads nothing still runs into the limit. One
            // that ended without reading it says why itself.
            thread::spawn(move || {
                let _ = stdin.write_all(input.expose().as_bytes());
            });
        }
        let stdout = read_in_background(child.stdout.take());
        let stderr = read_in_background(child.stderr.take());
        let deadline = Instant::now() + timeout;
        let success = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status.success(),
                Ok(None) if Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(10));
                }
                ended => {
                    let _ = child.kill();
                    let _ = child.wait();
                    let why = match ended {
                        Err(e) => format!("cannot wait for `secret-tool`: {e}"),
                        Ok(_) => format!(
                            "no answer within {} s. Is the credential store waiting to be \
                             unlocked? {NEEDS}",
                            timeout.as_secs_f32()
                        ),
                    };
                    return Err(NoAnswer::Failed(why));
                }
            }
        };
        // Its pipes close with it, unless it left a process behind that holds them.
        let collect = |output: Receiver<Vec<u8>>| {
            output
                .recv_timeout(Duration::from_secs(1))
                .unwrap_or_default()
        };
        let output = Output {
            stdout: collect(stdout),
            stderr: String::from_utf8_lossy(&collect(stderr)).trim().to_owned(),
        };
        Ok((success, output))
    }
}

/// Whether microbox stores a value under `name`.
pub(super) fn takes(name: &str) -> bool {
    name != SUBSCRIPTION_TOKEN
}

/// What `secret-tool` wrote. No `Debug`: the stdout of a lookup is the value.
struct Output {
    stdout: Vec<u8>,
    stderr: String,
}

fn problem(name: &str, problem: &str) -> SecretError {
    SecretError::Keyring {
        name: name.to_owned(),
        problem: problem.to_owned(),
    }
}

/// `secret-tool` failed on the value `name` and said why.
fn failed(name: &str, output: &Output, redactor: &Redactor) -> SecretError {
    problem(name, &why(output, redactor))
}

fn why(output: &Output, redactor: &Redactor) -> String {
    let reason: String = redactor
        .redact(&output.stderr)
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(REASON_CHARS)
        .collect();
    let reason = if reason.is_empty() {
        "secret-tool failed without a reason"
    } else {
        &reason
    };
    format!("{reason}. {NEEDS}")
}

fn read_in_background(pipe: Option<impl Read + Send + 'static>) -> Receiver<Vec<u8>> {
    let (sender, receiver) = mpsc::channel();
    if let Some(pipe) = pipe {
        thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = pipe.take(MAX_OUTPUT).read_to_end(&mut bytes);
            let _ = sender.send(bytes);
        });
    }
    receiver
}
