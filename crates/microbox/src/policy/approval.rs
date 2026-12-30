//! The user's yes to the project policy of a repository (ADR-0019).
//!
//! A project policy names programs that run on the user's machine, outside of the box. `microbox
//! claude` applies it without being told to, so the user sees first what it allows. The policy is
//! read once, from the commit object: what is shown, what the yes is tied to and what applies are
//! the same bytes. The yes is kept in the state directory, never in the repository, one file for
//! each repository. It holds the checksum of the policy file, so any change to it asks again.

use std::fs::OpenOptions;
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use super::base_commit;
use super::{
    AllowEntry, BaseCommit, PROJECT_POLICY_FILE, PolicyError, Profile, ProjectPolicy, SecretEntry,
};
use crate::branch::read_file;
use crate::events::RunId;
use crate::hooks::{HookCommand, HookKind};
use crate::image::hex_digest;
use crate::limits::Limits;
use crate::screen::{visible, wrapped};
use crate::toolchain::private_dir;
use crate::workspace::{WorkspaceError, repository};

/// The largest project policy a person is asked about, in bytes. A longer one would push what
/// matters off the screen.
const MAX_SHOWN: usize = 64 * 1024;

/// Why there is no approved project policy. No box was started.
#[derive(Debug, thiserror::Error)]
pub enum ApprovalError {
    #[error(transparent)]
    Policy(#[from] PolicyError),
    #[error(transparent)]
    Repository(#[from] WorkspaceError),
    #[error("cannot keep the approval of the project policy in {}: {source}", .file.display())]
    Store {
        file: PathBuf,
        #[source]
        source: io::Error,
    },
}

/// The project policy of one commit, read once, before it applies.
#[derive(Debug)]
pub struct PolicyReview {
    policy: ProjectPolicy,
    /// The SHA-256 of the file in the commit, as hex.
    fingerprint: String,
    /// Where the yes for this repository is kept.
    record: PathBuf,
}

/// What the user has said to the project policy of a repository so far.
#[derive(Debug)]
pub(crate) enum Approval {
    /// Yes, to exactly this content.
    Given(Box<ApprovedPolicy>),
    /// Yes, to another content.
    ForAnother,
    Never,
}

/// A project policy the user said yes to. Only a [`PolicyReview`] makes one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovedPolicy(ProjectPolicy);

impl ApprovedPolicy {
    pub(super) fn policy(&self) -> &ProjectPolicy {
        &self.0
    }

    /// Leaves out the profiles `names`.
    pub(crate) fn without_profiles(mut self, names: &[&str]) -> Self {
        self.0.profiles.retain(|p| !names.contains(&p.as_str()));
        self
    }
}

impl PolicyReview {
    /// Reads the project policy of `base` from the commit object (INV-11). `None`: the commit has
    /// none, so there is nothing to ask.
    pub fn read(base: &BaseCommit, state_dir: &Path) -> Result<Option<Self>, ApprovalError> {
        let Some((commit, text)) = base_commit::read_file(base, PROJECT_POLICY_FILE)? else {
            return Ok(None);
        };
        if text.len() > MAX_SHOWN {
            let error = PolicyError::Invalid {
                origin: format!("{PROJECT_POLICY_FILE} at {commit}"),
                message: format!(
                    "the file has more than {MAX_SHOWN} bytes, too much to show it before it \
                     applies. `microbox run` applies it without asking"
                ),
            };
            return Err(error.into());
        }
        // All worktrees of a repository share this directory. A clone has one of its own.
        let repository = repository(&base.repo)?;
        let name = sha256(repository.as_os_str().as_bytes());
        Ok(Some(Self {
            policy: ProjectPolicy::parse_committed(&text, commit)?,
            fingerprint: sha256(text.as_bytes()),
            record: state_dir.join("approvals").join(name),
        }))
    }

    pub(crate) fn approval(&self) -> Approval {
        // What cannot be read is no yes.
        match read_file(&self.record, 128) {
            Ok(Some(content)) if content == self.fingerprint.as_bytes() => {
                Approval::Given(Box::new(ApprovedPolicy(self.policy.clone())))
            }
            Ok(Some(_)) => Approval::ForAnother,
            _ => Approval::Never,
        }
    }

    /// Notes the user's yes for this repository, in place of an earlier one, and returns the
    /// policy it is for.
    pub fn approve(self) -> Result<ApprovedPolicy, ApprovalError> {
        self.write_record().map_err(|source| ApprovalError::Store {
            file: self.record.clone(),
            source,
        })?;
        Ok(ApprovedPolicy(self.policy))
    }

    /// Writes beside the record and moves the file there: whoever reads it finds the earlier yes
    /// or this one.
    fn write_record(&self) -> io::Result<()> {
        let dir = self.record.parent().unwrap_or(Path::new("."));
        private_dir(dir)?;
        let partial = dir.join(format!("new-{}", RunId::generate()));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&partial)?;
        let written = file
            .write_all(self.fingerprint.as_bytes())
            .and_then(|()| file.sync_all())
            .and_then(|()| std::fs::rename(&partial, &self.record));
        if written.is_err() {
            let _ = std::fs::remove_file(&partial);
        }
        written
    }

    pub(crate) fn policy(&self) -> &ProjectPolicy {
        &self.policy
    }

    /// What the policy allows, for a terminal of `columns` columns. `without` are the limits of a
    /// run without the file. Whatever the file says stands
    /// behind a gutter, escaped and in full, so none of it looks like a word of `microbox`.
    pub(crate) fn describe(&self, columns: usize, without: &Limits) -> String {
        let mut page = Page {
            columns,
            lines: Vec::new(),
        };
        let policy = &self.policy;
        page.section(
            "PROGRAMS ON THIS MACHINE, outside of the box, with your rights:",
            HOOKS.iter().flat_map(|&(kind, when)| {
                let hooks = policy.hooks.get(kind).iter();
                hooks.map(move |hook| (format!("{when}: {}", command_line(hook)), None))
            }),
        );
        if !page.lines.is_empty() {
            // Two lines, so that no terminal of 80 columns breaks them.
            page.lines.extend([
                "  If they read or start other files, such as a script in this folder, a change to"
                    .to_owned(),
                "  those does not bring this question back.".to_owned(),
            ]);
        }
        page.section(
            "Hosts the box may reach:",
            policy.egress_allow.iter().map(host),
        );
        page.section(
            "Secrets of yours that requests of the box may carry:",
            policy.secrets.iter().map(secret),
        );
        page.section(
            "Limits:",
            policy
                .limits
                .iter()
                .map(|limit| (limit.describe(without), limit.reason())),
        );
        page.section(
            "Profiles of microbox:",
            policy.profiles.iter().map(|name| (profile(name), None)),
        );
        page.section(
            "Toolchains, signed by the makers of microbox:",
            policy
                .toolchains
                .iter()
                .map(|entry| (entry.toolchain.to_string(), entry.reason.as_deref())),
        );
        page.section(
            "Hosts it takes away from the profiles:",
            policy
                .egress_exclude
                .iter()
                .map(|host| (host.to_string(), None)),
        );
        if page.lines.is_empty() {
            page.lines.push("It allows nothing more.".to_owned());
        }
        page.lines.push(String::new());
        page.lines.join("\n")
    }

    /// The same in one line, to stand next to the question: a long list can have left the screen.
    pub(crate) fn summary(&self, without: &Limits) -> String {
        let policy = &self.policy;
        let programs: usize = HOOKS.iter().map(|(k, _)| policy.hooks.get(*k).len()).sum();
        let raised = policy.limits.iter().filter(|l| l.raises(without)).count();
        let lowered = policy.limits.iter().filter(|l| l.lowers(without)).count();
        let counts = [
            (programs, "program(s) on this machine"),
            (policy.egress_allow.len(), "host(s)"),
            (policy.secrets.len(), "secret(s)"),
            (raised, "raised limit(s)"),
            (policy.profiles.len(), "profile(s)"),
            (policy.toolchains.len(), "toolchain(s)"),
            (lowered, "lowered limit(s)"),
            (policy.egress_exclude.len(), "host(s) taken away"),
        ];
        let named: Vec<String> = counts
            .iter()
            .filter(|(count, _)| *count > 0)
            .map(|(count, what)| format!("{count} {what}"))
            .collect();
        if named.is_empty() {
            "nothing more than without the file".to_owned()
        } else {
            named.join(", ")
        }
    }
}

fn sha256(bytes: &[u8]) -> String {
    hex_digest(Sha256::new().chain_update(bytes))
}

const HOOKS: [(HookKind, &str); 2] = [
    (HookKind::PreStart, "before each box"),
    (HookKind::OnViolation, "after something was refused"),
];

/// Everything of the page that comes from the policy file goes through [`Page::section`].
struct Page {
    columns: usize,
    lines: Vec<String>,
}

impl Page {
    /// `title`, then each entry with the reason the file gives. Nothing without an entry.
    fn section<'a>(
        &mut self,
        title: &str,
        entries: impl Iterator<Item = (String, Option<&'a str>)>,
    ) {
        for (number, (entry, reason)) in entries.enumerate() {
            if number == 0 {
                self.lines.push(title.to_owned());
            }
            self.lines.extend(wrapped("  | ", &entry, self.columns));
            if let Some(reason) = reason {
                let reason = format!("its reason: {reason}");
                self.lines
                    .extend(wrapped("  |     ", &reason, self.columns));
            }
        }
    }
}

/// The program and its arguments. An argument that is more than one plain word is in quotes, so
/// that one argument does not look like two.
fn command_line(hook: &HookCommand) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "-_./:=@%+,".contains(c);
    let words: Vec<String> = hook
        .command()
        .iter()
        .map(|word| match word {
            word if !word.is_empty() && word.chars().all(plain) => word.clone(),
            word => format!("'{}'", word.replace('\'', r"'\''")),
        })
        .collect();
    words.join(" ")
}

fn host(entry: &AllowEntry) -> (String, Option<&str>) {
    (entry.host.to_string(), Some(&entry.reason))
}

fn secret(entry: &SecretEntry) -> (String, Option<&str>) {
    let hosts: Vec<&str> = entry.hosts.iter().map(|host| host.as_str()).collect();
    let text = format!(
        "{} (from {}), only to {}, only in the header {}",
        entry.name,
        entry.source,
        hosts.join(", "),
        entry.headers.join(", ")
    );
    (text, Some(&entry.reason))
}

/// What a profile that ships with microbox opens.
fn profile(name: &str) -> String {
    let Ok(profile) = Profile::builtin(name) else {
        return visible(name);
    };
    let mut opens: Vec<String> = profile
        .egress_allow
        .iter()
        .map(|entry| entry.host.to_string())
        .collect();
    if let Some(service) = &profile.host_service {
        opens.push(format!("port {} of this machine", service.port));
    }
    if opens.is_empty() {
        opens.push("nothing".to_owned());
    }
    let of_two = if crate::claude::KEY_PROFILES.contains(&name) {
        " (Claude's own profile. Your kind of key decides which one applies, not this file)"
    } else {
        ""
    };
    format!("{name}: opens {}{of_two}", opens.join(", "))
}
