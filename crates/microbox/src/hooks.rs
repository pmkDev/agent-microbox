//! Hooks: external host commands run on lifecycle events (INV-13).
//!
//! Hooks come only from profiles and the base-commit project policy, never from a working tree.
//! A hook is an argv list, spawned directly (never through a shell), with the triggering event
//! as one line of JSON on stdin. Exit 0 continues, exit 2 blocks with the reason from stderr.
//! Any other exit, a spawn failure or a timeout counts as a failure, which blocks a `pre-start`
//! (fail closed). An `on-violation` hook is notified only and never changes the run.

use std::time::Duration;

use serde::Serialize;

mod invoke;

pub(crate) use invoke::{HookResult, Verdict, invoke};

/// How long a hook may run before it is killed and counts as failed (fail closed).
pub const DEFAULT_HOOK_TIMEOUT: Duration = Duration::from_secs(10);

/// The lifecycle events a hook can be attached to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookKind {
    /// Before the box starts. Receives the `run_started` event and may block the start.
    PreStart,
    /// After a `denial` or `secret_violation` event. Notified only; cannot block or fail the run.
    OnViolation,
}

impl HookKind {
    /// Stable name, as used in `hook_result` events.
    pub fn as_str(self) -> &'static str {
        match self {
            HookKind::PreStart => "pre-start",
            HookKind::OnViolation => "on-violation",
        }
    }
}

/// One configured hook: the argv list to spawn and where it was configured.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HookCommand {
    command: Vec<String>,
    origin: String,
}

impl HookCommand {
    /// Validates an argv list: non-empty, and the program is an absolute path or a bare name
    /// looked up in `PATH`. A relative path would run whatever the current directory holds.
    pub(crate) fn new(command: Vec<String>, origin: &str) -> Result<Self, String> {
        let Some(program) = command.first() else {
            return Err("hook `command` must not be empty".to_owned());
        };
        if program.is_empty() || (program.contains('/') && !program.starts_with('/')) {
            return Err(format!(
                "hook program `{program}` must be an absolute path or a bare command name"
            ));
        }
        Ok(Self {
            command,
            origin: origin.to_owned(),
        })
    }

    /// The argv list: program first, then its arguments.
    pub fn command(&self) -> &[String] {
        &self.command
    }

    /// Where the hook is configured: `profile:<name>` or `project`.
    pub fn origin(&self) -> &str {
        &self.origin
    }

    /// The hook with every known secret value removed from its argv list (INV-22).
    pub(crate) fn redacted(&self, redactor: &crate::secrets::Redactor) -> Self {
        Self {
            command: self.command.iter().map(|c| redactor.redact(c)).collect(),
            origin: self.origin.clone(),
        }
    }
}

/// The hooks of a profile, a project policy or the effective policy, per event.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub(crate) struct Hooks {
    pre_start: Vec<HookCommand>,
    on_violation: Vec<HookCommand>,
}

impl Hooks {
    pub(crate) fn new(pre_start: Vec<HookCommand>, on_violation: Vec<HookCommand>) -> Self {
        Self {
            pre_start,
            on_violation,
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.pre_start.is_empty() && self.on_violation.is_empty()
    }

    pub(crate) fn get(&self, kind: HookKind) -> &[HookCommand] {
        match kind {
            HookKind::PreStart => &self.pre_start,
            HookKind::OnViolation => &self.on_violation,
        }
    }

    /// Appends `other`'s hooks; a command already present (same argv) is kept only once.
    pub(crate) fn merge(&mut self, other: &Hooks) {
        fn add(into: &mut Vec<HookCommand>, from: &[HookCommand]) {
            for hook in from {
                if !into.iter().any(|h| h.command == hook.command) {
                    into.push(hook.clone());
                }
            }
        }
        add(&mut self.pre_start, &other.pre_start);
        add(&mut self.on_violation, &other.on_violation);
    }
}
