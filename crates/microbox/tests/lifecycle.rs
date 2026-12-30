//! L1: lifecycle (INV-41, INV-42, INV-23). Every running box is tracked on the host, can be
//! stopped with `stop_all`, is cleaned up on every exit path, and leftovers of earlier runs are
//! removed when the next run starts. Parallel boxes per host are bounded.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use microbox::{
    BoxId, ExitCode, LimitKind, RunStatus, cleanup_leftovers, run, running_boxes, stop_all,
};
use support::{Call, ExecMode, FakeRuntime, Script, TempDir, kvm_present, request, worktree_count};

const WAIT: Duration = Duration::from_secs(10);

fn hanging(box_id: &str) -> Arc<FakeRuntime> {
    Arc::new(FakeRuntime::new(Script {
        exec_mode: ExecMode::HangUntilDestroyed,
        box_id: box_id.to_owned(),
        ..Script::default()
    }))
}

#[test]
fn a_running_box_is_tracked_and_forgotten_after_the_run() {
    let dir = TempDir::new("lc-track");
    let runtime = hanging("box-a");
    let req = request(&dir, kvm_present(&dir));
    let state = req.state_dir.clone();

    let handle = {
        let runtime = Arc::clone(&runtime);
        std::thread::spawn(move || run(req, &*runtime))
    };
    runtime.wait_until_exec(WAIT);
    assert_eq!(running_boxes(&state).unwrap(), [BoxId::new("box-a")]);

    stop_all(&state, &*runtime);
    handle.join().unwrap();
    assert!(running_boxes(&state).unwrap().is_empty());
}

#[test]
fn stop_all_destroys_every_running_box_and_their_runs_end() {
    let dir = TempDir::new("lc-stop");
    // One runtime hands out `box` and `box-2`, as the host runtime would.
    let runtime = hanging("box");
    let mut req = request(&dir, kvm_present(&dir));
    req.limits.parallel_boxes = 2;
    let state = req.state_dir.clone();

    let runs: Vec<_> = (0..2)
        .map(|_| {
            let rt = Arc::clone(&runtime);
            let req = req.clone();
            std::thread::spawn(move || run(req, &*rt))
        })
        .collect();
    if let Err(e) = runtime.try_wait_until_execs(2, WAIT) {
        // A run that ended before its agent started says why.
        let ended: Vec<String> = runs
            .into_iter()
            .filter(|h| h.is_finished())
            .map(|h| format!("{:?}", h.join().map(|o| o.status)))
            .collect();
        panic!("{e}; runs that ended: {ended:?}");
    }

    let report = stop_all(&state, &*runtime);

    let mut stopped = report.stopped.clone();
    stopped.sort_by(|x, y| x.as_str().cmp(y.as_str()));
    assert_eq!(stopped, [BoxId::new("box"), BoxId::new("box-2")]);
    assert!(report.failed.is_empty());
    for handle in runs {
        let outcome = handle.join().unwrap();
        assert_eq!(outcome.exit_code(), ExitCode::InternalError);
        assert!(
            outcome.status.error().unwrap().contains("stopped"),
            "{:?}",
            outcome.status
        );
    }
    assert!(running_boxes(&state).unwrap().is_empty());
}

#[test]
fn stop_all_on_a_host_without_boxes_stops_nothing() {
    let dir = TempDir::new("lc-stop-empty");
    let runtime = FakeRuntime::new(Script::default());

    let report = stop_all(&dir.path().join("state"), &runtime);

    assert!(report.stopped.is_empty());
    assert!(report.failed.is_empty());
    assert!(runtime.calls().is_empty());
}

#[test]
fn a_box_stop_all_cannot_destroy_stays_tracked_and_is_reported() {
    let dir = TempDir::new("lc-stop-fail");
    // Run 1 leaves its box behind: the runtime cannot destroy it.
    let broken = FakeRuntime::new(Script {
        destroy: Err("vm still running".to_owned()),
        box_id: "box-left".to_owned(),
        ..Script::default()
    });
    let req = request(&dir, kvm_present(&dir));
    let state = req.state_dir.clone();
    run(req, &broken);

    let report = stop_all(&state, &broken);

    assert!(report.stopped.is_empty());
    assert_eq!(report.failed.len(), 1);
    assert_eq!(report.failed[0].0, BoxId::new("box-left"));
    assert!(report.failed[0].1.contains("vm still running"));
    assert_eq!(running_boxes(&state).unwrap(), [BoxId::new("box-left")]);
}

/// A runtime that keeps its boxes in `home`.
fn runtime_at(home: PathBuf) -> FakeRuntime {
    FakeRuntime::new(Script {
        home,
        box_id: "box-new".to_owned(),
        ..Script::default()
    })
}

#[test]
fn a_running_box_of_another_runtime_is_neither_stopped_nor_called_stopped() {
    // Two microbox with one state directory, but each with a home of its own for its boxes
    // (INV-41, ADR-0018).
    let dir = TempDir::new("lc-stop-other");
    let theirs = Arc::new(FakeRuntime::new(Script {
        exec_mode: ExecMode::HangUntilDestroyed,
        box_id: "box-theirs".to_owned(),
        home: dir.path().join("their home"),
        ..Script::default()
    }));
    let req = request(&dir, kvm_present(&dir));
    let state = req.state_dir.clone();
    let handle = {
        let rt = Arc::clone(&theirs);
        std::thread::spawn(move || run(req, &*rt))
    };
    theirs.wait_until_exec(WAIT);
    let ours = runtime_at(dir.path().join("our home"));

    let report = stop_all(&state, &ours);

    assert!(report.stopped.is_empty(), "{report:?}");
    assert_eq!(report.failed.len(), 1);
    assert_eq!(report.failed[0].0, BoxId::new("box-theirs"));
    let home = dir.path().join("their home").join("box-theirs");
    let reason = &report.failed[0].1;
    assert!(reason.contains(home.to_str().unwrap()), "{reason}");
    assert!(!ours.destroyed());
    // Its run does not take it for a stop, and the right one still finds the box.
    std::thread::sleep(Duration::from_millis(200));
    assert!(!theirs.destroyed());
    let report = stop_all(&state, &*theirs);
    assert_eq!(report.stopped, [BoxId::new("box-theirs")]);
    assert!(report.is_complete());
    handle.join().unwrap();
}

#[test]
fn a_leftover_of_another_runtime_is_left_to_it() {
    let dir = TempDir::new("lc-leftover-other");
    let crashed = FakeRuntime::new(Script {
        destroy: Err("runtime gone".to_owned()),
        box_id: "box-theirs".to_owned(),
        home: dir.path().join("their home"),
        ..Script::default()
    });
    run(request(&dir, kvm_present(&dir)), &crashed);
    let state = dir.path().join("state");

    let ours = runtime_at(dir.path().join("our home"));
    let outcome = run(request(&dir, kvm_present(&dir)), &ours);

    assert_eq!(outcome.status, RunStatus::Succeeded);
    assert_eq!(ours.destroyed_ids(), [BoxId::new("box-new")]);
    assert_eq!(running_boxes(&state).unwrap(), [BoxId::new("box-theirs")]);
    // Its own runtime does clean it up.
    let theirs = runtime_at(dir.path().join("their home"));
    let cleaned = cleanup_leftovers(&state, &theirs).unwrap();
    assert_eq!(cleaned, [BoxId::new("box-theirs")]);
}

/// Up to 0.4.0 a record was only the box's id.
#[test]
fn a_record_of_an_older_microbox_counts_only_where_its_box_is() {
    let dir = TempDir::new("lc-older-record");
    let state = dir.path().join("state");
    let record = state.join("boxes/20261201T000000Z-00000000000000aa.box");
    std::fs::create_dir_all(record.parent().unwrap()).unwrap();
    std::fs::write(&record, "box-older").unwrap();
    let with_it = dir.path().join("with it");
    std::fs::create_dir_all(with_it.join("box-older")).unwrap();

    let elsewhere = runtime_at(dir.path().join("elsewhere"));
    assert!(cleanup_leftovers(&state, &elsewhere).unwrap().is_empty());
    let report = stop_all(&state, &elsewhere);
    assert!(report.stopped.is_empty(), "{report:?}");
    let reason = &report.failed[0].1;
    assert!(reason.contains(record.to_str().unwrap()), "{reason}");
    assert!(record.exists() && !elsewhere.destroyed());

    let report = stop_all(&state, &runtime_at(with_it));
    assert_eq!(report.stopped, [BoxId::new("box-older")]);
    assert!(report.is_complete() && !record.exists());
}

#[test]
fn further_runs_wait_while_the_host_is_at_its_parallel_box_limit() {
    let dir = TempDir::new("lc-parallel");
    let first = hanging("box-first");
    let second = Arc::new(FakeRuntime::new(Script {
        box_id: "box-second".to_owned(),
        ..Script::default()
    }));
    let mut req = request(&dir, kvm_present(&dir));
    req.limits.parallel_boxes = 1;
    req.limits.wall_clock = Duration::from_millis(300);

    let h1 = {
        let (rt, req) = (Arc::clone(&first), req.clone());
        std::thread::spawn(move || run(req, &*rt))
    };
    first.wait_until_exec(WAIT);
    let h2 = {
        let (rt, req) = (Arc::clone(&second), req.clone());
        std::thread::spawn(move || run(req, &*rt))
    };

    let o1 = h1.join().unwrap();
    let o2 = h2.join().unwrap();
    assert_eq!(o1.status, RunStatus::LimitReached(LimitKind::WallClock));
    assert_eq!(o2.status, RunStatus::Succeeded);
    let first_gone = first.time_of(|c| matches!(c, Call::Destroy(_))).unwrap();
    let second_started = second.time_of(|c| matches!(c, Call::Start(_))).unwrap();
    assert!(
        second_started >= first_gone,
        "second box started while the first was still running"
    );
}

#[test]
fn a_panicking_runtime_still_destroys_the_box_and_untracks_it() {
    let dir = TempDir::new("lc-panic");
    let runtime = FakeRuntime::new(Script {
        exec_mode: ExecMode::Panic,
        ..Script::default()
    });
    let req = request(&dir, kvm_present(&dir));
    let state = req.state_dir.clone();

    let outcome = run(req, &runtime);

    assert_eq!(outcome.exit_code(), ExitCode::InternalError);
    assert!(outcome.status.error().unwrap().contains("panic"));
    assert!(runtime.destroyed());
    assert!(running_boxes(&state).unwrap().is_empty());
}

#[test]
fn every_exit_path_after_start_destroys_the_box_untracks_it_and_removes_the_workspace() {
    let cases = [
        ("ok", Ok(0), ExecMode::Return),
        ("agentfail", Ok(3), ExecMode::Return),
        ("crash", Err("vm crashed".to_owned()), ExecMode::Return),
        ("limit", Ok(0), ExecMode::HangUntilDestroyed),
        ("panic", Ok(0), ExecMode::Panic),
    ];
    for (label, exec_exit_code, exec_mode) in cases {
        let dir = TempDir::new(&format!("lc-path-{label}"));
        let runtime = FakeRuntime::new(Script {
            exec_exit_code,
            exec_mode,
            ..Script::default()
        });
        let mut req = request(&dir, kvm_present(&dir));
        req.limits.wall_clock = Duration::from_millis(50);
        let state = req.state_dir.clone();
        let repo = req.workspace.base.repo.clone();
        let worktrees = req.workspace.worktrees_dir.clone();

        let outcome = run(req, &runtime);

        assert_eq!(runtime.destroyed_ids().len(), 1, "{label}");
        assert!(running_boxes(&state).unwrap().is_empty(), "{label}");
        assert_eq!(
            worktree_count(&repo),
            1,
            "{label}: worktree still registered"
        );
        assert!(
            !worktrees.join(outcome.run_id.as_str()).exists(),
            "{label}: worktree directory left behind"
        );
    }
}

#[test]
fn leftovers_of_a_crashed_run_are_destroyed_when_the_next_run_starts() {
    let dir = TempDir::new("lc-leftover");
    // Run 1 crashes and cannot destroy its box: it stays behind on the host.
    let crashed = FakeRuntime::new(Script {
        exec_exit_code: Err("vm crashed".to_owned()),
        destroy: Err("runtime gone".to_owned()),
        box_id: "box-left".to_owned(),
        ..Script::default()
    });
    run(request(&dir, kvm_present(&dir)), &crashed);
    let state = dir.path().join("state");
    assert_eq!(running_boxes(&state).unwrap(), [BoxId::new("box-left")]);

    // Run 2 cleans it up before it starts its own box.
    let healthy = FakeRuntime::new(Script {
        box_id: "box-new".to_owned(),
        ..Script::default()
    });
    let outcome = run(request(&dir, kvm_present(&dir)), &healthy);

    assert_eq!(outcome.status, RunStatus::Succeeded);
    assert_eq!(
        healthy.destroyed_ids(),
        [BoxId::new("box-left"), BoxId::new("box-new")]
    );
    let left_gone =
        healthy.time_of(|c| matches!(c, Call::Destroy(id) if id.as_str() == "box-left"));
    let new_started = healthy.time_of(|c| matches!(c, Call::Start(_)));
    assert!(left_gone < new_started);
    assert!(running_boxes(&state).unwrap().is_empty());
}

#[test]
fn cleanup_leaves_boxes_of_runs_that_are_still_running_alone() {
    let dir = TempDir::new("lc-cleanup-live");
    let live = hanging("box-live");
    let req = request(&dir, kvm_present(&dir));
    let state = req.state_dir.clone();
    let handle = {
        let rt = Arc::clone(&live);
        std::thread::spawn(move || run(req, &*rt))
    };
    live.wait_until_exec(WAIT);

    let other = FakeRuntime::new(Script::default());
    let cleaned = cleanup_leftovers(&state, &other).unwrap();

    assert!(cleaned.is_empty());
    assert!(other.calls().is_empty());
    assert_eq!(running_boxes(&state).unwrap(), [BoxId::new("box-live")]);
    stop_all(&state, &*live);
    handle.join().unwrap();
}

#[test]
fn a_leftover_that_cannot_be_destroyed_stops_the_next_run_before_it_starts_a_box() {
    let dir = TempDir::new("lc-leftover-stuck");
    let broken = FakeRuntime::new(Script {
        destroy: Err("runtime gone".to_owned()),
        box_id: "box-left".to_owned(),
        ..Script::default()
    });
    run(request(&dir, kvm_present(&dir)), &broken);

    let next = FakeRuntime::new(Script {
        destroy: Err("runtime still gone".to_owned()),
        ..Script::default()
    });
    let outcome = run(request(&dir, kvm_present(&dir)), &next);

    assert_eq!(outcome.exit_code(), ExitCode::InternalError);
    assert!(outcome.status.error().unwrap().contains("box-left"));
    assert!(!next.started());
}

#[test]
fn boxes_the_runtime_holds_without_a_live_owner_are_destroyed_before_the_next_run_starts() {
    // A CLI killed between starting its box and recording it leaves runtime state (with the
    // secret value) but no record behind; only the runtime itself knows it (INV-23, INV-42).
    let dir = TempDir::new("lc-orphan");
    let runtime = FakeRuntime::new(Script {
        leftovers: Ok(vec!["box-orphan".to_owned()]),
        box_id: "box-new".to_owned(),
        ..Script::default()
    });

    let outcome = run(request(&dir, kvm_present(&dir)), &runtime);

    assert_eq!(outcome.status, RunStatus::Succeeded);
    assert_eq!(
        runtime.destroyed_ids(),
        [BoxId::new("box-orphan"), BoxId::new("box-new")]
    );
    let orphan_gone =
        runtime.time_of(|c| matches!(c, Call::Destroy(id) if id.as_str() == "box-orphan"));
    let new_started = runtime.time_of(|c| matches!(c, Call::Start(_)));
    assert!(orphan_gone < new_started);
}

#[test]
fn a_runtime_that_cannot_tell_its_leftovers_stops_the_run_before_it_starts_a_box() {
    let dir = TempDir::new("lc-orphan-unknown");
    let runtime = FakeRuntime::new(Script {
        leftovers: Err("cannot read the runtime home".to_owned()),
        ..Script::default()
    });

    let outcome = run(request(&dir, kvm_present(&dir)), &runtime);

    assert_eq!(outcome.exit_code(), ExitCode::InternalError);
    assert!(
        outcome
            .status
            .error()
            .unwrap()
            .contains("cannot read the runtime home")
    );
    assert!(!runtime.started());
}

#[test]
fn an_abandoned_box_the_runtime_cannot_destroy_stops_the_run_before_it_starts_a_box() {
    let dir = TempDir::new("lc-orphan-stuck");
    let runtime = FakeRuntime::new(Script {
        leftovers: Ok(vec!["box-orphan".to_owned()]),
        destroy: Err("runtime gone".to_owned()),
        ..Script::default()
    });

    let outcome = run(request(&dir, kvm_present(&dir)), &runtime);

    assert_eq!(outcome.exit_code(), ExitCode::InternalError);
    assert!(outcome.status.error().unwrap().contains("box-orphan"));
    assert!(!runtime.started());
}

#[test]
fn a_worktree_left_by_a_crashed_run_is_removed_when_the_next_run_starts() {
    let dir = TempDir::new("lc-worktree-left");
    let req = request(&dir, kvm_present(&dir));
    let repo = req.workspace.base.repo.clone();
    let worktrees = req.workspace.worktrees_dir.clone();
    // What a killed CLI leaves: a registered worktree under a run id, nobody holding it.
    let left = worktrees.join("20261201T000000Z-00000000000000aa");
    support::git(
        &repo,
        &[
            "worktree",
            "add",
            "--detach",
            "-q",
            left.to_str().unwrap(),
            "HEAD",
        ],
    );
    // Not a run's worktree: never touched.
    let foreign = worktrees.join("not-a-run");
    std::fs::create_dir_all(&foreign).unwrap();
    assert_eq!(worktree_count(&repo), 2);

    let runtime = FakeRuntime::new(Script::default());
    let outcome = run(req, &runtime);

    assert_eq!(outcome.status, RunStatus::Succeeded);
    assert!(!left.exists(), "the leftover worktree survived");
    assert_eq!(worktree_count(&repo), 1, "the leftover is still registered");
    assert!(foreign.exists());
}

#[test]
fn the_worktree_of_a_run_that_is_still_running_is_left_alone() {
    let dir = TempDir::new("lc-worktree-live");
    let live = hanging("box-live");
    let req = request(&dir, kvm_present(&dir));
    let worktrees = req.workspace.worktrees_dir.clone();
    let handle = {
        let rt = Arc::clone(&live);
        std::thread::spawn(move || run(req, &*rt))
    };
    live.wait_until_exec(WAIT);
    let live_worktrees: Vec<_> = std::fs::read_dir(&worktrees)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.is_dir())
        .collect();
    assert_eq!(live_worktrees.len(), 1);

    let next = FakeRuntime::new(Script {
        box_id: "box-next".to_owned(),
        ..Script::default()
    });
    let outcome = run(request(&dir, kvm_present(&dir)), &next);

    assert_eq!(outcome.status, RunStatus::Succeeded);
    assert!(
        live_worktrees[0].exists(),
        "the live run's worktree was removed"
    );
    stop_all(&dir.path().join("state"), &*live);
    handle.join().unwrap();
}
