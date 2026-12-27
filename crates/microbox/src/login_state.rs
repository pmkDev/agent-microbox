//! Agent login state: files that hold an interactive login or a long-lived credential of an
//! agent or a tool it drives (INV-24). None may enter a box: not with the image, not with the
//! workspace copy and not with the prepared packages. The same rules are checked at image build
//! time by `images/check-no-login-state.sh`; the L1 test `login_state` keeps both in step.

use std::io;
use std::path::{Path, PathBuf};

/// Files that are login state wherever they are: path suffixes, matched on whole path
/// components.
pub const LOGIN_STATE_FILES: &[&str] = &[
    ".claude/.credentials.json",
    ".codex/auth.json",
    ".config/gh/hosts.yml",
    ".git-credentials",
    ".netrc",
    ".docker/config.json",
    ".config/gcloud/credentials.db",
    ".config/gcloud/application_default_credentials.json",
    ".aws/credentials",
];

/// Directories whose every file is login state.
pub const LOGIN_STATE_DIRS: &[&str] = &[".anthropic", ".config/anthropic"];

/// Config files that are login state only when they carry account or token entries: file name
/// and the fixed strings that give it away.
pub const ACCOUNT_CONFIGS: &[(&str, &[&str])] = &[
    (
        ".claude.json",
        &[
            "\"oauthAccount\"",
            "\"primaryApiKey\"",
            "\"apiKey\"",
            "\"customApiKeyResponses\"",
        ],
    ),
    (".npmrc", &["_authToken", "_auth", "_password"]),
];

/// Where login state was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoginStateLocation {
    /// In the image, found by the runtime inside the box before the agent ran.
    Image,
    /// In the workspace copy, found on the host before any box started.
    Workspace,
    /// In the folder of prepared packages, found on the host while it was copied, before any box
    /// started.
    Packages,
}

impl LoginStateLocation {
    pub fn as_str(self) -> &'static str {
        match self {
            LoginStateLocation::Image => "image",
            LoginStateLocation::Workspace => "workspace",
            LoginStateLocation::Packages => "packages",
        }
    }
}

/// At most this many paths are reported; more are summarised by the count.
pub(crate) const MAX_REPORTED: usize = 20;

/// Whether the relative or absolute `path` (`/`-separated) names a login state file by its
/// location alone (any file type, links included).
pub fn is_login_state_path(path: &str) -> bool {
    let path = path.trim_start_matches('/');
    let ends_with_components = |suffix: &str| {
        path == suffix
            || path
                .strip_suffix(suffix)
                .is_some_and(|head| head.ends_with('/'))
    };
    if LOGIN_STATE_FILES.iter().any(|f| ends_with_components(f)) {
        return true;
    }
    Path::new(path)
        .parent()
        .is_some_and(|parent| login_state_dir(parent).is_some())
}

/// The entry of [`LOGIN_STATE_DIRS`] that the directory `path` is or lies below, if any.
pub(crate) fn login_state_dir(path: &Path) -> Option<&'static str> {
    LOGIN_STATE_DIRS
        .iter()
        .copied()
        .find(|dir| path.ancestors().any(|above| above.ends_with(dir)))
}

/// The entries that make a file at `path` login state; none unless it is an account config.
fn account_markers(path: &str) -> &'static [&'static str] {
    let name = path.rsplit('/').next().unwrap_or(path);
    ACCOUNT_CONFIGS
        .iter()
        .find(|(config, _)| *config == name)
        .map_or(&[], |(_, markers)| markers)
}

fn holds_any(markers: &[&str], content: &[u8]) -> bool {
    markers
        .iter()
        .any(|m| content.windows(m.len()).any(|w| w == m.as_bytes()))
}

/// The scan of one file. It is fed the content piece by piece, so that whoever copies the file
/// scans the very bytes that are copied.
pub(crate) struct FileScan {
    found: bool,
    /// What the content is searched for; empty when it makes no difference.
    markers: &'static [&'static str],
    /// The end of what was fed so far: a marker may lie across two pieces.
    tail: Vec<u8>,
}

impl FileScan {
    /// The file at `rel` below each of the directories `roots`; one where it is login state is
    /// enough. The rules look at the whole path: in `~/.aws`, `credentials` is login state. So a
    /// root is where the directory really is, not a link to it.
    pub(crate) fn new(roots: &[PathBuf], rel: &str) -> Self {
        let found = roots
            .iter()
            .any(|root| is_login_state_path(&format!("{}/{rel}", root.to_string_lossy())));
        Self {
            found,
            markers: if found { &[] } else { account_markers(rel) },
            tail: Vec::new(),
        }
    }

    /// Takes the next piece of the content.
    pub(crate) fn feed(&mut self, piece: &[u8]) {
        let Some(longest) = self.markers.iter().map(|m| m.len()).max() else {
            return;
        };
        self.tail.extend_from_slice(piece);
        self.found |= holds_any(self.markers, &self.tail);
        let keep = longest.saturating_sub(1);
        self.tail.drain(..self.tail.len().saturating_sub(keep));
    }

    /// Whether the file is login state, by its path and what was fed.
    pub(crate) fn found(&self) -> bool {
        self.found
    }
}

/// Login state in the directory tree `root`, a checkout of the repository whose files belong to
/// `repo_roots`, as sorted relative paths. Links are reported by their name and never followed; a
/// `.git` entry at the top is skipped (it is not copied in).
pub(crate) fn scan_checkout(root: &Path, repo_roots: &[PathBuf]) -> io::Result<Vec<String>> {
    let mut found = Vec::new();
    let mut stack = vec![(root.to_path_buf(), String::new())];
    while let Some((dir, rel)) = stack.pop() {
        for entry in std::fs::read_dir(&dir)? {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if rel.is_empty() && name == ".git" {
                continue;
            }
            let rel_path = if rel.is_empty() {
                name.into_owned()
            } else {
                format!("{rel}/{name}")
            };
            let file_type = entry.file_type()?;
            if file_type.is_dir() {
                stack.push((entry.path(), rel_path));
                continue;
            }
            let mut scan = FileScan::new(repo_roots, &rel_path);
            if file_type.is_file() && !scan.markers.is_empty() {
                scan.feed(&std::fs::read(entry.path())?);
            }
            if scan.found() {
                found.push(rel_path);
            }
        }
    }
    found.sort();
    Ok(found)
}
