//! Agent login state: files that hold an interactive login or a long-lived credential of an
//! agent or a tool it drives (INV-24). None may enter a box, neither with the image nor with the
//! workspace copy. The same rules are checked at image build time by
//! `images/check-no-login-state.sh`; the L1 test `login_state` keeps both in step.

use std::io;
use std::path::Path;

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
}

impl LoginStateLocation {
    pub fn as_str(self) -> &'static str {
        match self {
            LoginStateLocation::Image => "image",
            LoginStateLocation::Workspace => "workspace",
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
    let Some((parent, _)) = path.rsplit_once('/') else {
        return false;
    };
    LOGIN_STATE_DIRS.iter().any(|d| {
        let mut head = parent;
        // The file may sit anywhere below the directory.
        loop {
            if head == *d || head.ends_with(&format!("/{d}")) {
                return true;
            }
            match head.rsplit_once('/') {
                Some((up, _)) => head = up,
                None => return false,
            }
        }
    })
}

/// Whether a regular file at `path` with `content` is an account config with login state.
pub fn is_account_config(path: &str, content: &[u8]) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    ACCOUNT_CONFIGS.iter().any(|(config, markers)| {
        *config == name
            && markers
                .iter()
                .any(|m| content.windows(m.len()).any(|w| w == m.as_bytes()))
    })
}

/// Login state in the directory tree `root`, as sorted relative paths. Links are reported by
/// their name and never followed; a `.git` entry at the top is skipped (it is not copied in).
pub(crate) fn scan_dir(root: &Path) -> io::Result<Vec<String>> {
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
            } else if is_login_state_path(&rel_path)
                || (file_type.is_file()
                    && ACCOUNT_CONFIGS.iter().any(|(c, _)| rel_path.ends_with(c))
                    && is_account_config(&rel_path, &std::fs::read(entry.path())?))
            {
                found.push(rel_path);
            }
        }
    }
    found.sort();
    Ok(found)
}
