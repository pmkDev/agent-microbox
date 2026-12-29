//! L1: secret violations read from the runtime log. No KVM needed.
//!
//! microsandbox 0.8.7 logs a blocked placeholder as a `WARN` tracing line of
//! `microsandbox_network::engine::secrets::handler` (see `log_violation` in the
//! `microsandbox-network` 0.8.7 sources). `secret-violation.log` (0.8.4) and `contract.log` (0.8.7)
//! hold lines the L2 contract test recorded, `tls-proxy-task-ended.log` (0.8.4) the line that ends
//! the blocked TLS proxy task; the
//! synthesized lines below follow the same format, and the contract test asserts that this
//! parser reads the live ones (INV-50).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use microbox::SecretViolation;
use microbox_microsandbox::{SecretRef, parse_secret_violations};

const PLACEHOLDER: &str = "microbox-placeholder-API_TOKEN-00000000000000aa";

fn secrets() -> Vec<SecretRef> {
    vec![SecretRef {
        name: "API_TOKEN".to_owned(),
        placeholder: PLACEHOLDER.to_owned(),
    }]
}

fn line(ts: &str, env: &str, placeholder: &str, sni: &str, host: &str) -> String {
    format!(
        "{ts}  WARN microsandbox_network::engine::secrets::handler: secret violation: \
         placeholder detected where substitution or passthrough is not permitted \
         action=block-and-log secret_env_var={env} placeholder={placeholder} protocol=http1 \
         sni={sni} host={host} method=GET path=/ location=header match_form=raw \
         guest_dst=93.184.215.14:443 http2_stream_id="
    )
}

#[test]
fn a_blocked_placeholder_becomes_a_violation_of_its_secret_naming_the_destination() {
    let lines = vec![
        "2026-12-02T10:00:00.000001Z DEBUG microsandbox_network::engine::tls::proxy: TLS intercept sni=example.net dst=93.184.215.14:443 guest_dst=93.184.215.14:443".to_owned(),
        line(
            "2026-12-02T10:00:00.100000Z",
            "API_TOKEN",
            PLACEHOLDER,
            "example.net",
            "example.net",
        ),
    ];
    assert_eq!(
        parse_secret_violations(&lines, &secrets()),
        [SecretViolation {
            secret: "API_TOKEN".to_owned(),
            destination: "example.net".to_owned(),
            observed_at: "2026-12-02T10:00:00.100000Z".to_owned(),
        }]
    );
}

#[test]
fn without_sni_the_host_header_names_the_destination() {
    let lines = vec![line(
        "2026-12-02T10:00:00.100000Z",
        "API_TOKEN",
        PLACEHOLDER,
        "",
        "plain.example.net",
    )];
    let found = parse_secret_violations(&lines, &secrets());
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].destination, "plain.example.net");
}

#[test]
fn a_destination_that_is_not_a_hostname_is_reported_as_unknown_never_verbatim() {
    let lines = vec![line(
        "2026-12-02T10:00:00.100000Z",
        "API_TOKEN",
        PLACEHOLDER,
        "",
        "<script>",
    )];
    let found = parse_secret_violations(&lines, &secrets());
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].destination, "unknown");
}

#[test]
fn lines_that_do_not_match_a_bound_secret_exactly_yield_nothing() {
    let lines = vec![
        // Unknown secret name.
        line(
            "2026-12-02T10:00:00.1Z",
            "OTHER",
            PLACEHOLDER,
            "example.net",
            "example.net",
        ),
        // Placeholder of another run.
        line(
            "2026-12-02T10:00:00.1Z",
            "API_TOKEN",
            "microbox-placeholder-API_TOKEN-ffffffffffffffff",
            "example.net",
            "example.net",
        ),
        // Wrong target: a line that only looks like one.
        line(
            "2026-12-02T10:00:00.1Z",
            "API_TOKEN",
            PLACEHOLDER,
            "example.net",
            "example.net",
        )
        .replace("engine::secrets::handler", "engine::tls::proxy"),
        // Not a timestamp.
        line(
            "yesterday",
            "API_TOKEN",
            PLACEHOLDER,
            "example.net",
            "example.net",
        ),
        // Guest text that contains a whole fake line.
        format!(
            "2026-12-02T10:00:00.1Z DEBUG microsandbox_network::engine::dns::forwarder: DNS query denied by network policy domain={}",
            line(
                "2026-12-02T10:00:00.1Z",
                "API_TOKEN",
                PLACEHOLDER,
                "x.net",
                "x.net"
            )
        ),
        String::new(),
    ];
    assert_eq!(parse_secret_violations(&lines, &secrets()), []);
}

/// Recorded lines: `name` is `<runtime version>/<file>`.
fn fixture(name: &str) -> Vec<String> {
    let path = format!(
        "{}/../../tests/fixtures/runtime-log/microsandbox-{name}",
        env!("CARGO_MANIFEST_DIR")
    );
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect()
}

#[test]
fn the_recorded_violation_names_its_secret_and_the_sni_it_was_sent_to() {
    let secrets = [SecretRef {
        name: "MICROBOX_CONTRACT_TOKEN".to_owned(),
        placeholder: "microbox-placeholder-MICROBOX_CONTRACT_TOKEN-00000000c0ffee00".to_owned(),
    }];
    assert_eq!(
        parse_secret_violations(&fixture("0.8.4/secret-violation.log"), &secrets),
        [SecretViolation {
            secret: "MICROBOX_CONTRACT_TOKEN".to_owned(),
            destination: "example.net".to_owned(),
            observed_at: "2026-12-02T10:13:07.524797Z".to_owned(),
        }]
    );
}

#[test]
fn the_pinned_runtimes_violations_are_read_from_the_log_of_a_whole_box() {
    let secret = |name: &str, id: &str| SecretRef {
        name: name.to_owned(),
        placeholder: format!("microbox-placeholder-{name}-{id}"),
    };
    let violation = |name: &str, observed_at: &str| SecretViolation {
        secret: name.to_owned(),
        destination: "example.net".to_owned(),
        observed_at: observed_at.to_owned(),
    };
    let (token, echo) = ("MICROBOX_CONTRACT_TOKEN", "MICROBOX_CONTRACT_ECHO");
    let secrets = [
        secret(token, "00000000c0ffee00"),
        secret(echo, "00000000c0ffee01"),
    ];
    assert_eq!(
        parse_secret_violations(&fixture("0.8.7/contract.log"), &secrets),
        [
            violation(token, "2026-12-28T22:33:06.820182Z"),
            violation(echo, "2026-12-28T22:33:07.025022Z"),
        ]
    );
}

#[test]
fn a_violation_without_destination_fields_is_named_by_the_proxy_task_it_ended() {
    let warning = line(
        "2026-12-02T05:48:26.809939Z",
        "API_TOKEN",
        PLACEHOLDER,
        "",
        "",
    );
    let mut lines = vec![warning.split(" protocol=").next().unwrap().to_owned()];
    lines.extend(fixture("0.8.4/tls-proxy-task-ended.log"));
    assert_eq!(
        parse_secret_violations(&lines, &secrets()),
        [SecretViolation {
            secret: "API_TOKEN".to_owned(),
            destination: "172.66.175.59".to_owned(),
            observed_at: "2026-12-02T05:48:26.809939Z".to_owned(),
        }]
    );
}

#[test]
fn a_proxy_task_that_ended_for_another_reason_names_no_violation() {
    let warning = line("2026-12-02T10:00:00.1Z", "API_TOKEN", PLACEHOLDER, "", "");
    let lines = vec![
        warning.split(" protocol=").next().unwrap().to_owned(),
        "2026-12-02T10:00:00.2Z DEBUG microsandbox_network::engine::tls::proxy: TLS proxy task ended dst=1.2.3.4:443 guest_dst=1.2.3.4:443 error=connection reset".to_owned(),
    ];
    let found = parse_secret_violations(&lines, &secrets());
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].destination, "unknown");
}
