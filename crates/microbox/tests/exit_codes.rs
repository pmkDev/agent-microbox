//! L1: exit codes are public interface. Their numbers are fixed and match docs/configuration.md.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use microbox::ExitCode;

#[test]
fn exit_codes_have_stable_numbers_and_names() {
    let table: Vec<(u8, &str)> = ExitCode::ALL.iter().map(|c| (c.code(), c.name())).collect();
    assert_eq!(
        table,
        [
            (0, "success"),
            (1, "internal_error"),
            (2, "usage"),
            (3, "preflight_failed"),
            (4, "policy_rejected"),
            (5, "limit_reached"),
            (6, "patch_rejected"),
            (7, "agent_failed"),
            (8, "hook_blocked"),
            (9, "image_rejected"),
            (10, "login_state_found"),
            (11, "toolchain_rejected"),
            (12, "packages_rejected"),
            (13, "agent_bundle_rejected"),
            (14, "branch_refused"),
            (15, "demo_failed"),
        ]
    );
}

#[test]
fn every_exit_code_is_documented_in_the_configuration_reference() {
    let doc = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../docs/configuration.md"
    ))
    .unwrap();
    for code in ExitCode::ALL {
        let row = format!("| {} | `{}` |", code.code(), code.name());
        assert!(
            doc.contains(&row),
            "docs/configuration.md lacks the row `{row}`"
        );
    }
}
