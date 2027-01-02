//! A clean checkout to apply a validated patch in, for a repository that nobody vouches for
//! (INV-33).
//!
//! Git starts programs that a repository's config names: hooks, filters, merge drivers, signing
//! programs, transports for missing objects. The list grows with git's versions, so this module
//! does not try to switch each of them off. It gives git another git directory, made for this one
//! use, whose config this program wrote. Of the user's repository only two things are linked into
//! it: the objects and the references. Its config, hooks, attributes, index and files are never
//! read here, and neither is the user's own or the system's git config. One setting is taken over,
//! as a value that this program checked: for whom new objects and references are readable and
//! writable ([`shared_repository`]).
//!
//! The checkout is an index without files. So no file is converted by a filter, no name in the
//! patch reaches the file system, and nothing has to be deleted that a patch named.

use std::io;
use std::os::unix::fs::{DirBuilderExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use crate::events::RunId;
use crate::owner_lock::OwnerLock;
use crate::patch::{ValidatedPatch, parse_mode};
use crate::workspace::{
    CommitId, WorkspaceError, check, git, git_command, io_err, output_with_stdin, repository,
    worktree_lock,
};

/// Who made a commit, as git knows the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Identity {
    pub(crate) name: Vec<u8>,
    pub(crate) email: Vec<u8>,
}

/// The git directory, removed on drop. What a killed process leaves is removed by the next run,
/// like a worktree: it lies in the same directory, under a run id of its own with a lock file.
pub(crate) struct CleanCheckout {
    path: PathBuf,
    base: CommitId,
    lock: Option<OwnerLock>,
}

impl CleanCheckout {
    /// Prepares a git directory below `worktrees_dir` for the repository of the checkout `repo`
    /// and `base`, one of its commits. `None` when the repository does not have that commit.
    pub(crate) fn create(
        repo: &Path,
        base: &CommitId,
        worktrees_dir: &Path,
    ) -> Result<Option<Self>, WorkspaceError> {
        let common_dir = repository(repo)?;
        let refs = RefFormat::of(repo)?;
        let shared = shared_repository(repo)?;
        std::fs::create_dir_all(worktrees_dir).map_err(io_err("create the worktrees directory"))?;
        let id = RunId::generate();
        let lock = OwnerLock::create(&worktree_lock(worktrees_dir, id.as_str()))
            .map_err(io_err("lock the clean checkout"))?;
        // Everything from here on is undone by the drop.
        let checkout = Self {
            path: worktrees_dir.join(id.as_str()),
            base: base.clone(),
            lock: Some(lock),
        };
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&checkout.path)
            .map_err(io_err("create the clean checkout"))?;
        checkout.init(refs)?;
        if let Some(shared) = shared {
            // After `init`, which would open this directory to the others too.
            checkout
                .git(&["config", "core.sharedRepository", &shared])
                .and_then(|out| check(out, "config"))?;
        }
        checkout
            .link(&common_dir, refs)
            .map_err(io_err("link the repository's objects and references"))?;
        let commit = format!("{}^{{commit}}", base.as_str());
        if !checkout.git(&["cat-file", "-e", &commit])?.status.success() {
            return Ok(None);
        }
        checkout
            .git(&["read-tree", base.as_str()])
            .and_then(|out| check(out, "read-tree"))?;
        Ok(Some(checkout))
    }

    fn init(&self, refs: RefFormat) -> Result<(), WorkspaceError> {
        // The branch only fills `HEAD`, which nothing here uses.
        let mut args = vec!["--bare"];
        args.extend(refs.init_option());
        init_own(&self.path, &self.base, &args)
    }

    /// Replaces the empty objects and references with links to the repository's.
    fn link(&self, common_dir: &Path, refs: RefFormat) -> io::Result<()> {
        for name in std::iter::once("objects").chain(refs.names().iter().copied()) {
            link_into(&self.path, common_dir, name)?;
        }
        Ok(())
    }

    /// Whether the repository has the reference `name`, given in full.
    pub(crate) fn has_ref(&self, name: &str) -> Result<bool, WorkspaceError> {
        let out = self.git(&["show-ref", "--verify", "--quiet", name])?;
        Ok(out.status.success())
    }

    /// Applies `patch` to the base commit. The inner error is git's reason why it does not apply.
    pub(crate) fn apply(
        &self,
        patch: &ValidatedPatch,
    ) -> Result<Result<(), String>, WorkspaceError> {
        let mut apply = self.command();
        apply.args(["apply", "--cached", "--whitespace=nowarn", "-"]);
        match check(output_with_stdin(apply, patch.as_bytes())?, "apply") {
            Err(WorkspaceError::Git { message, .. }) => Ok(Err(message)),
            other => other.map(Ok),
        }
    }

    /// Path and new mode of every file that what was applied adds to the base commit or changes in
    /// it. A renamed file counts as added. Deleted files are left out.
    pub(crate) fn changed_modes(&self) -> Result<Vec<(Vec<u8>, u32)>, WorkspaceError> {
        let out = self.git(&[
            "diff-index",
            "--cached",
            "--raw",
            "-z",
            "--no-renames",
            // A `.gitmodules` can ask git to leave a submodule out. Without files git does not
            // read it today; this does not depend on that.
            "--ignore-submodules=none",
            "--diff-filter=d",
            self.base.as_str(),
        ])?;
        let changed = parse_raw_diff(&out.stdout);
        check(out, "diff-index")?;
        changed.ok_or(WorkspaceError::Git {
            action: "diff-index",
            message: "unknown output".to_owned(),
        })
    }

    /// Commits what was applied, on top of the base commit, by `author`, unsigned. No reference
    /// leads to the commit yet.
    pub(crate) fn commit(
        &self,
        author: &Identity,
        message: &str,
    ) -> Result<CommitId, WorkspaceError> {
        let tree = object_id(self.git(&["write-tree"])?, "write-tree")?;
        let (name, email) = (os(&author.name), os(&author.email));
        let mut commit = self.command();
        commit
            .args(["commit-tree", tree.as_str(), "-p", self.base.as_str()])
            .env("GIT_AUTHOR_NAME", name)
            .env("GIT_AUTHOR_EMAIL", email)
            .env("GIT_COMMITTER_NAME", name)
            .env("GIT_COMMITTER_EMAIL", email);
        object_id(
            output_with_stdin(commit, message.as_bytes())?,
            "commit-tree",
        )
    }

    /// Creates the reference `name` for `commit`. Fails if it exists: git compares and writes in
    /// one step, under the same lock as every other git in the repository.
    pub(crate) fn create_ref(&self, name: &str, commit: &CommitId) -> Result<(), WorkspaceError> {
        let missing = "0".repeat(commit.as_str().len());
        self.git(&["update-ref", "--no-deref", name, commit.as_str(), &missing])
            .and_then(|out| check(out, "update-ref"))
    }

    /// Git in this directory, which is named, so that git looks for no other, and with no config
    /// but the one written here.
    fn command(&self) -> Command {
        let mut cmd = git_command(&self.path);
        without_config(&mut cmd);
        // The validator knows `.git` as Linux and Windows read it, git also as macOS does.
        cmd.args(["-c", "core.protectHFS=true", "-c", "core.protectNTFS=true"])
            .arg("--git-dir=.");
        cmd
    }

    fn git(&self, args: &[&str]) -> Result<Output, WorkspaceError> {
        self.command()
            .args(args)
            .stdin(Stdio::null())
            .output()
            .map_err(io_err("run git"))
    }
}

impl Drop for CleanCheckout {
    fn drop(&mut self) {
        // Removes the links, not what they lead to.
        let _ = std::fs::remove_dir_all(&self.path);
        if let Some(lock) = self.lock.take() {
            let _ = lock.release();
        }
    }
}

/// Keeps every git config and attributes file of the user and the system away from `git`, a
/// command from [`git_command`] for a git directory made here.
pub(crate) fn without_config(git: &mut Command) {
    git.env_remove("HOME")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_ATTR_NOSYSTEM", "1")
        // Replacement references could swap the base commit for another one.
        .env("GIT_NO_REPLACE_OBJECTS", "1");
}

/// `git init` in `dir` for objects of the format of `base`, with `options`. Without a template,
/// which could bring hooks and a config.
pub(crate) fn init_own(
    dir: &Path,
    base: &CommitId,
    options: &[&str],
) -> Result<(), WorkspaceError> {
    let objects = match base.as_str().len() {
        64 => "--object-format=sha256",
        _ => "--object-format=sha1",
    };
    let mut init = git_command(dir);
    without_config(&mut init);
    init.args([
        "init",
        "--quiet",
        "--template=",
        objects,
        "--initial-branch=none",
    ])
    .args(options)
    .arg(".")
    .stdin(Stdio::null());
    check(init.output().map_err(io_err("run git"))?, "init")
}

/// Replaces `<git_dir>/<name>` with a link to `<common_dir>/<name>`.
pub(crate) fn link_into(git_dir: &Path, common_dir: &Path, name: &str) -> io::Result<()> {
    let own = git_dir.join(name);
    match std::fs::remove_dir_all(&own) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => symlink(common_dir.join(name), &own),
    }
}

/// The repository's `core.sharedRepository`, in a form that git writes itself. `None` if it is not
/// shared. Without it, the other users of a shared repository could neither write below the new
/// directories nor read what has a stricter mode.
fn shared_repository(repo: &Path) -> Result<Option<String>, WorkspaceError> {
    // `--get` prints a key without a value like one with an empty value; for git they differ.
    let out = git(
        repo,
        &["config", "-z", "--get-regexp", r"^core\.sharedrepository$"],
    )?;
    if out.status.code() == Some(1) {
        return Ok(None);
    }
    let printed = String::from_utf8_lossy(&out.stdout).into_owned();
    check(out, "config --get-regexp")?;
    // `<key>\n<value>\0` for each file that sets it. The last one counts.
    let last = printed.trim_end_matches('\0').rsplit('\0').next();
    match last.and_then(|setting| setting.split_once('\n')) {
        None => Ok(Some("group".to_owned())),
        Some((_, value)) => {
            known_sharing(value).ok_or_else(|| WorkspaceError::UnknownSharing(value.to_owned()))
        }
    }
}

/// `value` as git reads it (gitconfig(5), `core.sharedRepository`): the outer `None` for a value
/// that git refuses or that only an accident of its parser accepts, the inner one for "not shared".
fn known_sharing(value: &str) -> Option<Option<String>> {
    let named = |name: &str| Some(Some(name.to_owned()));
    match value {
        "" | "umask" => return Some(None),
        "group" => return named("group"),
        "all" | "world" | "everybody" => return named("all"),
        _ => {}
    }
    match value.to_ascii_lowercase().as_str() {
        "false" | "no" | "off" => return Some(None),
        "true" | "yes" | "on" => return named("group"),
        _ => {}
    }
    if !value.bytes().all(|b| (b'0'..=b'7').contains(&b)) {
        return None;
    }
    match u32::from_str_radix(value, 8).ok()? {
        0 => Some(None),
        1 => named("group"),
        2 => named("all"),
        // The owner always reads and writes.
        mode @ 0o600..=0o777 => Some(Some(format!("0{mode:o}"))),
        _ => None,
    }
}

/// How a repository stores its references.
#[derive(Clone, Copy)]
enum RefFormat {
    Files,
    /// `Files`, in a git before 2.44, which has no other format and no option that names one.
    OnlyFiles,
    Reftable,
}

impl RefFormat {
    fn of(repo: &Path) -> Result<Self, WorkspaceError> {
        let out = git(repo, &["rev-parse", "--show-ref-format"])?;
        let format = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        check(out, "rev-parse --show-ref-format")?;
        // Since git 2.54 this setting can also name another place (`files://<path>`), and git still
        // prints only the format. Git reads it from the repository's own config alone.
        let place = git(
            repo,
            &["config", "--local", "--get", "extensions.refStorage"],
        )?;
        let place = String::from_utf8_lossy(&place.stdout).trim().to_owned();
        if place.contains(':') {
            return Err(WorkspaceError::UnknownRefFormat(place));
        }
        match format.as_str() {
            "files" => Ok(Self::Files),
            "reftable" => Ok(Self::Reftable),
            // An old git prints an option it does not know.
            "--show-ref-format" => Ok(Self::OnlyFiles),
            _ => Err(WorkspaceError::UnknownRefFormat(format)),
        }
    }

    fn init_option(self) -> Option<&'static str> {
        match self {
            Self::Files => Some("--ref-format=files"),
            Self::OnlyFiles => None,
            Self::Reftable => Some("--ref-format=reftable"),
        }
    }

    /// What holds the references in a git directory.
    fn names(self) -> &'static [&'static str] {
        match self {
            Self::Files | Self::OnlyFiles => &["refs", "packed-refs"],
            Self::Reftable => &["reftable"],
        }
    }
}

/// `:<old mode> <new mode> <old id> <new id> <status>`, NUL, `<path>`, NUL, and so on.
fn parse_raw_diff(raw: &[u8]) -> Option<Vec<(Vec<u8>, u32)>> {
    if raw.is_empty() {
        return Some(Vec::new());
    }
    let fields: Vec<&[u8]> = raw.strip_suffix(b"\0")?.split(|&b| b == 0).collect();
    fields
        .chunks(2)
        .map(|change| {
            let [meta, path] = change else { return None };
            let new_mode = meta.strip_prefix(b":")?.split(|&b| b == b' ').nth(1)?;
            Some((path.to_vec(), parse_mode(new_mode)?))
        })
        .collect()
}

fn object_id(out: Output, action: &'static str) -> Result<CommitId, WorkspaceError> {
    let id = CommitId::parse(String::from_utf8_lossy(&out.stdout).trim());
    check(out, action)?;
    id.ok_or(WorkspaceError::Git {
        action,
        message: "no object id in its output".to_owned(),
    })
}

fn os(bytes: &[u8]) -> &std::ffi::OsStr {
    std::os::unix::ffi::OsStrExt::from_bytes(bytes)
}
