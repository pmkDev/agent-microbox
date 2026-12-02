//! The `keepassxc` provider: reads entry passwords with `keepassxc-cli`, one unlock per run.
//!
//! One interactive session (`keepassxc-cli open -q <db>`) is started; it receives the database
//! password once, then one `show -s -a Password "<entry>"` command per entry, then `quit`. The
//! values come back on stdout in command order. Prompts (`<db name>> `) and echoed commands are
//! skipped; any other mismatch fails the load.

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;

use super::{HostEnv, Redactor, SecretError, SecretValue};

/// How the database is unlocked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeepassxcUnlock {
    /// Ask on the terminal (input hidden with `stty -echo`). The CLI uses this.
    Prompt,
    /// A password the caller already has.
    Password(SecretValue),
}

/// A KeePassXC database and the `keepassxc-cli` to read it with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Keepassxc {
    /// `keepassxc-cli`, looked up on `PATH` unless a path is given.
    pub program: PathBuf,
    pub database: PathBuf,
    pub unlock: KeepassxcUnlock,
}

impl Keepassxc {
    /// `keepassxc-cli` from `PATH`, password asked on the terminal.
    pub fn new(database: impl Into<PathBuf>) -> Self {
        Self {
            program: PathBuf::from("keepassxc-cli"),
            database: database.into(),
            unlock: KeepassxcUnlock::Prompt,
        }
    }

    /// Reads the password of every entry in `entries`, in order, in one unlock.
    pub(super) fn read(
        &self,
        env: &HostEnv,
        entries: &[String],
    ) -> Result<Vec<SecretValue>, SecretError> {
        let password = match &self.unlock {
            KeepassxcUnlock::Password(password) => password.clone(),
            KeepassxcUnlock::Prompt => prompt_password(&self.database)?,
        };
        let commands: Vec<String> = entries
            .iter()
            .map(|entry| format!("show -s -a Password \"{entry}\""))
            .collect();

        let mut child = env
            .command(&self.program)
            .arg("open")
            .arg("-q")
            .arg(&self.database)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| {
                SecretError::Keepassxc(format!(
                    "cannot start keepassxc-cli ({}): {e}",
                    self.program.display()
                ))
            })?;
        if let Some(mut stdin) = child.stdin.take() {
            let mut input = format!("{}\n", password.expose());
            for command in &commands {
                input.push_str(command);
                input.push('\n');
            }
            input.push_str("quit\n");
            // A child that exits early (wrong password) closes its stdin; its exit status and
            // stderr explain why, so a failed write is not an error of its own.
            let _ = stdin.write_all(input.as_bytes());
        }
        let output = child
            .wait_with_output()
            .map_err(|e| SecretError::Keepassxc(format!("keepassxc-cli did not finish: {e}")))?;

        let prompt = format!(
            "{}> ",
            self.database
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default()
        );
        let values: Vec<SecretValue> = String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(|line| strip_prompts(line, &prompt))
            .filter(|line| !line.is_empty() && !commands.iter().any(|c| c == line))
            .map(SecretValue::new)
            .collect();

        // Nothing read from the database may appear in an error message.
        let mut known = values.clone();
        known.push(password);
        let redactor = Redactor::from_values(known.iter().map(|v| ("keepassxc", v)));
        let stderr = redactor.redact(String::from_utf8_lossy(&output.stderr).trim());
        if !output.status.success() {
            return Err(SecretError::Keepassxc(format!(
                "keepassxc-cli failed ({}): {stderr}",
                output.status
            )));
        }
        if values.len() != entries.len() {
            return Err(SecretError::Keepassxc(format!(
                "expected {} value(s) from keepassxc-cli, got {}: {stderr}",
                entries.len(),
                values.len()
            )));
        }
        Ok(values)
    }
}

fn strip_prompts<'a>(mut line: &'a str, prompt: &str) -> &'a str {
    while let Some(rest) = line.strip_prefix(prompt) {
        line = rest;
    }
    line.trim_end_matches('\r')
}

/// Asks for the database password on the terminal with echo turned off.
fn prompt_password(database: &Path) -> Result<SecretValue, SecretError> {
    let stty = |arg: &str| {
        crate::child_env::command("stty")
            .arg(arg)
            .stdin(Stdio::inherit())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    };
    eprint!("Password for KeePassXC database {}: ", database.display());
    let hidden = stty("-echo");
    let mut line = String::new();
    let read = std::io::stdin().lock().read_line(&mut line);
    if hidden {
        stty("echo");
        eprintln!();
    }
    read.map_err(|e| SecretError::Keepassxc(format!("cannot read the database password: {e}")))?;
    Ok(SecretValue::new(line.trim_end_matches(['\n', '\r'])))
}
