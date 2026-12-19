//! L1: how the adapter translates a `BoxSpec` into what it asks microsandbox for. No KVM needed.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;

use std::path::Path;

use microbox::{
    BootImage, BoxSpec, EffectivePolicy, HOST_SERVICE_NAME, Hostname, ImageRef, Limits, Profile,
    ProjectPolicy, SecretBinding, SecretValue,
};
use microbox_microsandbox::{BoxPlan, ENTRYPOINT, HOST_ALIAS, HostServicePlan, RUNTIME_LOG_LEVEL};

const DIGEST: &str = "sha256:1111111111111111111111111111111111111111111111111111111111111111";

fn spec(policy: EffectivePolicy, secrets: Vec<SecretBinding>) -> BoxSpec {
    BoxSpec {
        image: BootImage::Verified(
            ImageRef::parse(&format!("ghcr.io/pmkdev/microbox-claude@{DIGEST}")).unwrap(),
        ),
        policy,
        secrets,
        limits: Limits::default(),
    }
}

fn offline() -> EffectivePolicy {
    EffectivePolicy::build(&[], None).unwrap()
}

fn allowing(hosts: &[&str]) -> EffectivePolicy {
    let entries: Vec<String> = hosts
        .iter()
        .map(|h| format!("{{ host = \"{h}\", reason = \"test\" }}"))
        .collect();
    let project =
        ProjectPolicy::from_toml(&format!("[egress]\nallow = [ {} ]\n", entries.join(", ")))
            .unwrap();
    EffectivePolicy::build(&[], Some(&project)).unwrap()
}

/// A policy whose only profile opens a host service on `port`.
fn with_host_service(port: u16, project: Option<&ProjectPolicy>) -> EffectivePolicy {
    let profile = Profile::from_toml(
        "forwarder",
        &format!(
            "[host_service]\nport = {port}\nupstream_ca = \"file:/etc/microbox/hs/ca.pem\"\n\
             reason = \"model forwarder\"\n"
        ),
    )
    .unwrap();
    EffectivePolicy::from_profiles(vec![profile], project).unwrap()
}

fn binding(name: &str, host: &str) -> SecretBinding {
    SecretBinding {
        name: name.to_owned(),
        placeholder: format!("microbox-placeholder-{name}-0000000000000000"),
        value: SecretValue::new("dummy-secret-0000"),
        hosts: vec![Hostname::parse(host).unwrap()],
        headers: vec!["Authorization".to_owned()],
    }
}

#[test]
fn an_offline_box_allows_no_hostname_and_intercepts_no_tls() {
    let plan = BoxPlan::new(&spec(offline(), vec![]), "microbox-test").unwrap();
    assert!(plan.allowed_hosts.is_empty());
    assert!(!plan.tls_intercept);
}

#[test]
fn allowed_hostnames_become_domain_rules_in_policy_order_with_tls_interception() {
    let plan = BoxPlan::new(
        &spec(allowing(&["example.org", "api.example.net"]), vec![]),
        "microbox-test",
    )
    .unwrap();
    assert_eq!(plan.allowed_hosts, ["example.org", "api.example.net"]);
    // INV-15: an allowed hostname always comes with TLS interception.
    assert!(plan.tls_intercept);
}

#[test]
fn a_verified_image_is_booted_by_its_digest_and_a_dev_image_as_given() {
    let plan = BoxPlan::new(&spec(offline(), vec![]), "microbox-test").unwrap();
    assert_eq!(
        plan.image,
        format!("ghcr.io/pmkdev/microbox-claude@{DIGEST}")
    );

    let mut dev = spec(offline(), vec![]);
    dev.image = BootImage::Dev("microbox-claude:dev".to_owned());
    let plan = BoxPlan::new(&dev, "microbox-test").unwrap();
    assert_eq!(plan.image, "microbox-claude:dev");
}

#[test]
fn limits_map_to_box_resources_and_a_runtime_side_lifetime_backstop() {
    let mut spec = spec(offline(), vec![]);
    spec.limits = Limits {
        vcpus: 3,
        memory_mib: 2048,
        disk_mib: 8192,
        wall_clock: Duration::from_millis(90_500),
        ..Limits::default()
    };
    let plan = BoxPlan::new(&spec, "microbox-test").unwrap();
    assert_eq!(plan.cpus, 3);
    assert_eq!(plan.memory_mib, 2048);
    assert_eq!(plan.disk_mib, 8192);
    assert_eq!(plan.egress_bytes_per_sec, 10 * 1024 * 1024);
    // The host enforces setup and wall clock itself; the runtime stops the box one minute after
    // both at the latest, in case the host is gone. Whole seconds, rounded up.
    assert_eq!(plan.max_duration, Duration::from_secs(10 * 60 + 91 + 60));
}

#[test]
fn the_runtime_lifetime_covers_setup_and_wall_clock_so_the_host_always_ends_the_run_first() {
    // The runtime's timer starts when the VM boots; the host's setup limit covers boot, image
    // scan and copy-in, the wall clock starts with the agent (#24).
    let mut spec = spec(offline(), vec![]);
    spec.limits.setup = Duration::from_millis(1_500);
    spec.limits.wall_clock = Duration::from_secs(30);
    let plan = BoxPlan::new(&spec, "microbox-test").unwrap();
    assert_eq!(plan.max_duration, Duration::from_secs(2 + 30 + 60));

    spec.limits.setup = Duration::MAX;
    assert!(BoxPlan::new(&spec, "microbox-test").is_err());
}

#[test]
fn limits_the_runtime_cannot_express_are_refused_instead_of_truncated() {
    let mut too_many_cpus = spec(offline(), vec![]);
    too_many_cpus.limits.vcpus = 256;
    let err = BoxPlan::new(&too_many_cpus, "microbox-test").unwrap_err();
    assert!(err.to_string().contains("vcpus"), "{err}");

    let mut no_cpu = spec(offline(), vec![]);
    no_cpu.limits.vcpus = 0;
    assert!(BoxPlan::new(&no_cpu, "microbox-test").is_err());

    let mut huge_memory = spec(offline(), vec![]);
    huge_memory.limits.memory_mib = u64::from(u32::MAX) + 1;
    let err = BoxPlan::new(&huge_memory, "microbox-test").unwrap_err();
    assert!(err.to_string().contains("memory"), "{err}");
}

#[test]
fn secrets_keep_their_placeholder_hosts_and_headers() {
    let plan = BoxPlan::new(
        &spec(
            allowing(&["api.example.net"]),
            vec![binding("API_TOKEN", "api.example.net")],
        ),
        "microbox-test",
    )
    .unwrap();
    assert_eq!(plan.secrets.len(), 1);
    let secret = &plan.secrets[0];
    assert_eq!(secret.name, "API_TOKEN");
    assert_eq!(
        secret.placeholder,
        "microbox-placeholder-API_TOKEN-0000000000000000"
    );
    assert_eq!(secret.hosts, ["api.example.net"]);
    assert_eq!(secret.headers, ["Authorization"]);
    assert_eq!(secret.value.expose(), "dummy-secret-0000");
    // The guest gets the placeholder, never the value (INV-20).
    assert_eq!(
        plan.guest_env,
        [(
            "API_TOKEN".to_owned(),
            "microbox-placeholder-API_TOKEN-0000000000000000".to_owned()
        )]
    );
    assert!(!format!("{plan:?}").contains("dummy-secret-0000"));
}

#[test]
fn a_secret_forces_tls_interception_even_without_an_allowed_hostname() {
    let plan = BoxPlan::new(
        &spec(offline(), vec![binding("API_TOKEN", "api.example.net")]),
        "microbox-test",
    )
    .unwrap();
    assert!(plan.tls_intercept);
}

#[test]
fn the_runtime_logs_at_debug_level_so_that_denials_reach_the_runtime_log() {
    // ADR-0003: denials appear only as debug lines.
    assert_eq!(RUNTIME_LOG_LEVEL, "debug");
    assert_eq!(ENTRYPOINT, "/usr/local/bin/microbox-entrypoint");
}

#[test]
fn a_box_without_a_host_service_reaches_nothing_on_the_host() {
    let plan = BoxPlan::new(&spec(allowing(&["example.org"]), vec![]), "microbox-test").unwrap();
    assert_eq!(plan.host_service, None);
}

#[test]
fn a_host_service_becomes_one_host_port_with_its_scoped_upstream_ca() {
    let plan = BoxPlan::new(
        &spec(with_host_service(8443, None), vec![]),
        "microbox-test",
    )
    .unwrap();
    let service = plan.host_service.as_ref().expect("the host service");
    assert_eq!(service.port, 8443);
    assert_eq!(service.ca_cert, Path::new("/etc/microbox/hs/ca.pem"));
    // It is not a hostname rule: no domain rule names the host alias.
    assert!(plan.allowed_hosts.is_empty());
    // The runtime terminates TLS on the port to verify the upstream (INV-15).
    assert!(plan.tls_intercept);
}

#[test]
fn a_host_service_keeps_the_allowed_hostnames_as_they_are() {
    let project = ProjectPolicy::from_toml(
        "[egress]\nallow = [ { host = \"example.org\", reason = \"test\" } ]\n",
    )
    .unwrap();
    let plan = BoxPlan::new(
        &spec(with_host_service(9000, Some(&project)), vec![]),
        "microbox-test",
    )
    .unwrap();
    assert_eq!(plan.allowed_hosts, ["example.org"]);
    assert_eq!(plan.host_service.as_ref().unwrap().port, 9000);
}

#[test]
fn the_adapter_reaches_the_host_service_by_the_policy_name_of_it() {
    assert_eq!(HOST_ALIAS, HOST_SERVICE_NAME);
}

#[test]
fn the_host_service_ca_must_be_a_pem_certificate_without_a_private_key() {
    let dir = std::env::temp_dir().join(format!("microbox-plan-ca-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let check = |name: &str, content: Option<&str>| {
        let path = dir.join(name);
        if let Some(content) = content {
            std::fs::write(&path, content).unwrap();
        }
        HostServicePlan {
            port: 8443,
            ca_cert: path,
        }
        .check_ca_file()
        .map_err(|e| e.to_string())
    };
    let cert = "-----BEGIN CERTIFICATE-----\ndummy\n-----END CERTIFICATE-----\n";
    check("ca.pem", Some(cert)).unwrap();

    let missing = check("missing.pem", None).unwrap_err();
    assert!(missing.contains("cannot open"), "{missing}");
    let empty = check("empty.pem", Some("")).unwrap_err();
    assert!(empty.contains("no PEM certificate"), "{empty}");
    let with_key = format!("{cert}-----BEGIN PRIVATE KEY-----\ndummy\n-----END PRIVATE KEY-----\n");
    let key = check("key.pem", Some(&with_key)).unwrap_err();
    assert!(key.contains("private key"), "{key}");
    assert!(!key.contains("dummy"), "the error quotes the file: {key}");
    let _ = std::fs::remove_dir_all(&dir);
}
