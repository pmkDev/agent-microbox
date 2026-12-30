//! The end of the short form: what came out of the run, the diff if the user wants to see it, and
//! the offer of a branch.

use std::path::Path;
use std::time::Duration;

use super::ClaudeRequest;
use super::progress::minutes;
use crate::branch::{BranchError, BranchRequest, RunBranch, create_branch, read_file};
use crate::events::EventsReport;
use crate::outcome::{RunOutcome, RunStatus};
use crate::patch::{UntrustedPatch, ValidatedPatch, validate_patch};
use crate::screen::{Screen, message, visible};
use crate::secrets::Terminal;

/// Where a run writes its events and its patch, below the directory it is started in, unless the
/// user names another.
pub const DEFAULT_EVENTS_DIR: &str = ".microbox-runs";

/// How many refused destinations the summary names.
const NAMED: usize = 5;

/// Shows what came out of the run. Returns what became of the branch, if the user wanted one.
pub(super) fn review(
    request: &ClaudeRequest,
    outcome: &RunOutcome,
    patch_limit: u64,
    elapsed: Duration,
    screen: &Screen,
) -> Option<Result<RunBranch, BranchError>> {
    let run_id = &outcome.run_id;
    match outcome.status.error() {
        None => screen.say(&format!("run {run_id} succeeded in {}", minutes(elapsed))),
        Some(error) => screen.say(&format!(
            "run {run_id} {}: {error}",
            outcome.exit_code().name().replace('_', " ")
        )),
    }
    if let Some(hint) = hint(&outcome.status) {
        screen.say(hint);
    }
    if let Some(file) = &outcome.events_file {
        if let Some(refused) = refused(file) {
            screen.say(&refused);
        }
        screen.say_unbroken(&format!("events in {}", file.display()));
    }
    let Some(file) = &outcome.patch_file else {
        if outcome.status.error().is_none() {
            screen.say("Claude Code changed no file");
        }
        return None;
    };
    let branch_command = branch_command(request, outcome);
    let patch = match read_patch(file, patch_limit) {
        Ok(patch) => patch,
        Err(e) => {
            screen.say(&format!("cannot read {}: {e}", file.display()));
            return None;
        }
    };
    screen.say(&format!("{} file(s) changed:", patch.files().len()));
    for path in patch.files() {
        screen.say(&format!("  {}", visible(path)));
    }
    screen.say_unbroken(&format!("patch in {}", file.display()));

    let wants_branch = request
        .secrets
        .terminal
        .as_ref()
        .is_some_and(|terminal| wants_branch(terminal, &patch));
    if !wants_branch {
        screen.say_unbroken(&format!(
            "to put the changes on a new branch: {branch_command}"
        ));
        return None;
    }
    let made = create_branch(&BranchRequest {
        repo: request.repo.clone(),
        run_id: run_id.clone(),
        events_dir: request.events_dir.clone(),
        worktrees_dir: request.worktrees_dir.clone(),
    });
    match &made {
        Ok(branch) => branch.to_human().lines().for_each(|line| screen.say(line)),
        Err(e) => {
            screen.say(&e.to_string());
            screen.say_unbroken(&format!("to try again: {branch_command}"));
        }
    }
    Some(made)
}

/// What the error of a run does not say by itself.
fn hint(status: &RunStatus) -> Option<&'static str> {
    match status {
        // Claude Code's own words stay in the box.
        RunStatus::AgentFailed { .. } => Some(
            "if this happened within seconds, look at the key: a wrong or expired one, or an \
             account without credit, ends Claude Code like this",
        ),
        RunStatus::PolicyRejected(_)
        | RunStatus::PreflightFailed(_)
        | RunStatus::HookBlocked { .. }
        | RunStatus::ImageRejected(_)
        | RunStatus::ToolchainRejected(_)
        | RunStatus::PackagesRejected(_)
        | RunStatus::AgentBundleRejected(_)
        | RunStatus::LoginStateFound { .. } => Some("Claude Code did not start"),
        RunStatus::Succeeded
        | RunStatus::LimitReached(_)
        | RunStatus::PatchRejected(_)
        | RunStatus::InternalError(_) => None,
    }
}

/// Asks what to do with the changes, and shows them as often as the user wants. A terminal that is
/// gone wants nothing.
fn wants_branch(terminal: &Terminal, patch: &ValidatedPatch) -> bool {
    loop {
        let answer = terminal.ask(
            "\nPut the changes on a new branch? Your own branch and files stay as they are.\n\
             [y]es, [d]iff to look at them first, [N]o: ",
        );
        match answer.unwrap_or_default().to_lowercase().as_str() {
            "y" | "yes" => return true,
            "d" | "diff" => {
                if terminal
                    .show(&shown_diff(patch, terminal.columns()))
                    .is_err()
                {
                    return false;
                }
            }
            _ => return false,
        }
    }
}

/// The whole diff, for a terminal of `columns` columns. The box wrote it. The validator took it for
/// a diff, so every line of it starts as one of a diff does.
fn shown_diff(patch: &ValidatedPatch, columns: usize) -> String {
    let text = String::from_utf8_lossy(patch.as_bytes());
    let lines = text.split_terminator('\n');
    let shown = lines.map(|line| message("", line, Some(columns)));
    std::iter::once("\n".to_owned()).chain(shown).collect()
}

/// The patch the run wrote. The run validated it; its directory can come with the repository, so
/// what is read there now is validated again.
fn read_patch(file: &Path, limit: u64) -> Result<ValidatedPatch, String> {
    let bytes = read_file(file, limit)
        .map_err(|e| e.to_string())?
        .ok_or("the file is gone")?;
    validate_patch(UntrustedPatch::new(bytes), limit).map_err(|e| e.to_string())
}

/// What the host refused in the run, from its event file; `None` if nothing was.
fn refused(events_file: &Path) -> Option<String> {
    let text = read_file(events_file, u64::MAX).ok()??;
    let report = EventsReport::from_jsonl(std::str::from_utf8(&text).ok()?, &[]).ok()?;
    let secrets = report.events.iter();
    let secrets = secrets.filter(|e| e["type"] == "secret_violation").count();
    let hosts = &report.denials_by_destination;
    let requests: u64 = hosts.iter().map(|group| group.count).sum();
    let mut parts = Vec::new();
    if requests > 0 {
        let named: Vec<String> = hosts
            .iter()
            .take(NAMED)
            .map(|group| visible(&group.destination))
            .collect();
        let more = match hosts.len().saturating_sub(NAMED) {
            0 => String::new(),
            n => format!(" and {n} more"),
        };
        parts.push(format!(
            "{requests} request(s) refused, to {}{more}",
            named.join(", ")
        ));
    }
    if secrets > 0 {
        parts.push(format!(
            "{secrets} attempt(s) to send the stand-in of a secret to the wrong place refused"
        ));
    }
    (!parts.is_empty()).then(|| parts.join("; "))
}

/// The command that makes the branch later, ready to paste.
fn branch_command(request: &ClaudeRequest, outcome: &RunOutcome) -> String {
    let mut command = format!("microbox branch {}", outcome.run_id);
    if request.events_dir != Path::new(DEFAULT_EVENTS_DIR) {
        let dir = request.events_dir.to_string_lossy().replace('\'', r"'\''");
        command.push_str(&format!(" --events-dir '{dir}'"));
    }
    command
}
