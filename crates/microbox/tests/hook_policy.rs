//! L1: hooks are configured only in profiles or the project policy (INV-13), as argv lists that
//! are validated at load time. Observed through the policy interface.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use microbox::{EffectivePolicy, HookKind, PolicyError, Profile, ProjectPolicy};

fn commands(policy: &EffectivePolicy, kind: HookKind) -> Vec<Vec<String>> {
    policy
        .hooks(kind)
        .iter()
        .map(|h| h.command().to_vec())
        .collect()
}

#[test]
fn a_project_policy_configures_pre_start_and_on_violation_hooks_as_argv_lists() {
    let project = ProjectPolicy::from_toml(
        r#"
[hooks]
pre_start = [ { command = ["/usr/local/bin/check-run", "--strict"] } ]
on_violation = [ { command = ["notify-denial"] } ]
"#,
    )
    .unwrap();

    let policy = EffectivePolicy::build(&[], Some(&project)).unwrap();

    assert_eq!(
        commands(&policy, HookKind::PreStart),
        [["/usr/local/bin/check-run", "--strict"]]
    );
    assert_eq!(
        commands(&policy, HookKind::OnViolation),
        [["notify-denial"]]
    );
    assert_eq!(policy.hooks(HookKind::PreStart)[0].origin(), "project");
}

#[test]
fn without_hook_configuration_no_hook_runs() {
    let policy = EffectivePolicy::build(&[], None).unwrap();

    assert!(policy.hooks(HookKind::PreStart).is_empty());
    assert!(policy.hooks(HookKind::OnViolation).is_empty());
}

#[test]
fn a_profile_can_configure_hooks() {
    let profile = Profile::from_toml(
        "team-checks",
        r#"
[hooks]
pre_start = [ { command = ["/opt/checks/pre-start"] } ]
"#,
    )
    .unwrap();

    let hooks = profile.hooks(HookKind::PreStart);
    assert_eq!(hooks.len(), 1);
    assert_eq!(hooks[0].command(), ["/opt/checks/pre-start"]);
    assert_eq!(hooks[0].origin(), "profile:team-checks");
}

#[test]
fn the_hooks_are_part_of_the_recorded_effective_policy() {
    let project = ProjectPolicy::from_toml(
        r#"
[hooks]
pre_start = [ { command = ["/usr/local/bin/check-run"] } ]
"#,
    )
    .unwrap();
    let policy = EffectivePolicy::build(&[], Some(&project)).unwrap();

    let json = serde_json::to_value(&policy).unwrap();

    assert_eq!(
        json["hooks"],
        serde_json::json!({
            "pre_start": [ { "command": ["/usr/local/bin/check-run"], "origin": "project" } ],
            "on_violation": [],
        })
    );
}

fn rejected(text: &str) -> String {
    match ProjectPolicy::from_toml(text) {
        Err(e @ PolicyError::Invalid { .. }) => e.to_string(),
        other => panic!("expected a rejection, got {other:?}"),
    }
}

#[test]
fn a_hook_with_an_empty_command_is_rejected() {
    let message = rejected("[hooks]\npre_start = [ { command = [] } ]\n");
    assert!(message.contains("empty"), "{message}");
}

#[test]
fn a_hook_whose_program_is_a_relative_path_is_rejected() {
    // A relative path would run whatever file the current directory holds, which is not what the
    // reviewed policy names (INV-13).
    for program in ["./check.sh", "scripts/check.sh", ""] {
        let message = rejected(&format!(
            "[hooks]\npre_start = [ {{ command = [\"{program}\"] }} ]\n"
        ));
        assert!(message.contains("absolute path"), "{program}: {message}");
    }
}

#[test]
fn a_hook_given_as_a_shell_string_is_rejected() {
    let message = rejected("[hooks]\npre_start = [ { command = \"check-run --strict\" } ]\n");
    assert!(message.contains("command"), "{message}");
}

#[test]
fn unknown_hook_events_and_keys_are_rejected() {
    rejected("[hooks]\npost_exit = [ { command = [\"/bin/true\"] } ]\n");
    rejected("[hooks]\npre_start = [ { command = [\"/bin/true\"], shell = true } ]\n");
}
