//! The `git` that makes the repositories of the tests, for every crate.

use std::process::Command;

/// `git` that starts no maintenance of its own. After a commit, a merge or a fetch git can leave
/// `git maintenance run --auto` running, which changes files below `.git` while the test goes on.
pub fn quiet_git() -> Command {
    let mut git = Command::new("git");
    git.args(["-c", "maintenance.auto=false"]);
    git
}
