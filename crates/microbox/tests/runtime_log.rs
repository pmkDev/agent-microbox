//! L1: the runtime-log parser against real microsandbox 0.8.4 and 0.8.7 lines (ADR-0003, INV-50).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use microbox::{Denial, DenialKind, EgressAllowed, EgressEvent, RuntimeLogParser};

/// Lines of microsandbox 0.8.4; [`fixture_of`] reads those of the pinned runtime.
fn fixture(name: &str) -> String {
    fixture_of("0.8.4", name)
}

fn fixture_of(version: &str, name: &str) -> String {
    let path = format!(
        "{}/../../tests/fixtures/runtime-log/microsandbox-{version}/{name}",
        env!("CARGO_MANIFEST_DIR")
    );
    std::fs::read_to_string(&path).unwrap()
}

fn parse(text: &str) -> Vec<EgressEvent> {
    RuntimeLogParser::new().parse_lines(text.lines())
}

fn dns(destination: &str, observed_at: &str) -> EgressEvent {
    EgressEvent::Denial(Denial {
        kind: DenialKind::Dns,
        destination: destination.to_owned(),
        ip: None,
        port: None,
        observed_at: observed_at.to_owned(),
    })
}

#[test]
fn each_denied_dns_query_becomes_one_denial_although_the_runtime_logs_it_twice() {
    let events = parse(&fixture("dns-denied.log"));

    assert_eq!(
        events,
        [
            dns("blocked.example.net", "2026-12-01T21:55:44.317628Z"),
            dns("blocked.example.net", "2026-12-01T21:56:34.105621Z"),
            dns("example.com", "2026-12-01T22:06:12.993331Z"),
            dns(
                "secretdata-4f2a.exfil.example.net",
                "2026-12-01T22:06:13.037122Z"
            ),
            dns("example.com", "2026-12-01T22:06:13.309610Z"),
            dns("example.com", "2026-12-01T22:06:13.353063Z"),
        ]
    );
}

fn tcp(destination: &str, ip: &str, port: u16, observed_at: &str) -> EgressEvent {
    EgressEvent::Denial(Denial {
        kind: DenialKind::Tcp,
        destination: destination.to_owned(),
        ip: Some(ip.parse().unwrap()),
        port: Some(port),
        observed_at: observed_at.to_owned(),
    })
}

#[test]
fn tcp_and_tls_denials_carry_the_ip_and_port_and_the_sni_where_the_runtime_logs_it() {
    let events = parse(&fixture("tcp-denied.log"));

    assert_eq!(
        events,
        [
            tcp(
                "172.66.147.243",
                "172.66.147.243",
                443,
                "2026-12-01T21:56:34.173133Z"
            ),
            tcp(
                "172.66.147.243",
                "172.66.147.243",
                80,
                "2026-12-01T21:56:34.206671Z"
            ),
            tcp(
                "example.org",
                "104.20.26.136",
                443,
                "2026-12-01T21:56:34.248592Z"
            ),
            tcp("1.1.1.1", "1.1.1.1", 22, "2026-12-01T21:56:41.555609Z"),
            tcp(
                "169.254.169.254",
                "169.254.169.254",
                80,
                "2026-12-01T21:56:41.590679Z"
            ),
        ]
    );
}

#[test]
fn the_pinned_runtimes_lines_of_a_whole_box_yield_its_denials_and_allowed_connections() {
    let allowed = |destination: &str, ip: &str, port, observed_at: &str| {
        EgressEvent::Allowed(EgressAllowed {
            destination: destination.to_owned(),
            ip: ip.parse().unwrap(),
            port,
            observed_at: observed_at.to_owned(),
        })
    };
    let host = "host.microsandbox.internal";

    let events = parse(&fixture_of("0.8.7", "contract.log"));

    assert_eq!(
        events,
        [
            tcp("1.1.1.1", "1.1.1.1", 443, "2026-12-28T22:32:05.409690Z"),
            // Both lines of a query carry the same timestamp in 0.8.7.
            dns("not-allowed.example.com", "2026-12-28T22:32:59.486674Z"),
            dns(
                "secretdata-4f2a.exfil.example.net",
                "2026-12-28T22:32:59.494526Z"
            ),
            dns("via-resolver.example.com", "2026-12-28T22:32:59.501343Z"),
            allowed(
                "example.org",
                "172.66.157.237",
                443,
                "2026-12-28T22:32:59.552104Z"
            ),
            dns("example.com", "2026-12-28T22:32:59.690512Z"),
            tcp("1.1.1.1", "1.1.1.1", 80, "2026-12-28T22:32:59.697837Z"),
            tcp(
                "denied-sni.example.com",
                "172.66.157.237",
                443,
                "2026-12-28T22:32:59.724488Z"
            ),
            allowed(
                "example.net",
                "172.66.175.59",
                443,
                "2026-12-28T22:33:06.797663Z"
            ),
            allowed(host, "127.0.0.1", 35827, "2026-12-28T22:33:06.849509Z"),
            allowed(host, "127.0.0.1", 35827, "2026-12-28T22:33:06.929685Z"),
            allowed(
                "example.net",
                "172.66.175.59",
                443,
                "2026-12-28T22:33:07.006642Z"
            ),
        ]
    );
}

#[test]
fn ip_only_denials_get_the_name_from_preceding_dns_answers() {
    // microsandbox 0.8.7 does not log DNS answers; the caller feeds the answers it knows.
    let mut parser = RuntimeLogParser::new();
    parser.learn_name("172.66.147.243".parse().unwrap(), "blocked.example.net");

    let events = parser.parse_lines(fixture("tcp-denied.log").lines());

    assert_eq!(
        events[..2],
        [
            tcp(
                "blocked.example.net",
                "172.66.147.243",
                443,
                "2026-12-01T21:56:34.173133Z"
            ),
            tcp(
                "blocked.example.net",
                "172.66.147.243",
                80,
                "2026-12-01T21:56:34.206671Z"
            ),
        ]
    );
    // An IP without a known name keeps the IP as destination.
    assert_eq!(
        events[3],
        tcp("1.1.1.1", "1.1.1.1", 22, "2026-12-01T21:56:41.555609Z")
    );
}

#[test]
fn a_name_learned_later_does_not_rename_earlier_denials() {
    let mut parser = RuntimeLogParser::new();
    let text = fixture("tcp-denied.log");
    let mut lines = text.lines();
    let first = parser.parse_line(lines.next().unwrap());
    parser.learn_name("172.66.147.243".parse().unwrap(), "blocked.example.net");
    let second = parser.parse_line(lines.next().unwrap());

    assert_eq!(
        first,
        Some(tcp(
            "172.66.147.243",
            "172.66.147.243",
            443,
            "2026-12-01T21:56:34.173133Z"
        ))
    );
    assert_eq!(
        second,
        Some(tcp(
            "blocked.example.net",
            "172.66.147.243",
            80,
            "2026-12-01T21:56:34.206671Z"
        ))
    );
}

#[test]
fn a_name_from_an_sni_never_names_another_connection() {
    // The SNI is chosen by the guest; only DNS answers may name an IP.
    let text = "\
2026-12-01T21:56:34.248592Z DEBUG microsandbox_network::engine::tcp::proxy: TCP egress denied by strict hostname policy sni=\"innocent.example.org\" dst=104.20.26.136:443
2026-12-01T21:56:35.000000Z DEBUG microsandbox_network::engine::tcp::proxy: TCP egress denied by domain policy dst=104.20.26.136:22 source=\"cache\"";

    let events = parse(text);

    assert_eq!(
        events[1],
        tcp(
            "104.20.26.136",
            "104.20.26.136",
            22,
            "2026-12-01T21:56:35.000000Z"
        )
    );
}

#[test]
fn an_intercepted_tls_connection_becomes_an_egress_allowed_event() {
    let events = parse(&fixture("tls-intercept-allowed.log"));

    assert_eq!(
        events,
        [EgressEvent::Allowed(EgressAllowed {
            destination: "example.org".to_owned(),
            ip: "104.20.26.136".parse().unwrap(),
            port: 443,
            observed_at: "2026-12-01T22:06:13.121607Z".to_owned(),
        })]
    );
}

#[test]
fn lines_the_parser_does_not_recognise_produce_no_event() {
    assert_eq!(parse(&fixture("icmp-relay-disabled.log")), []);
    assert_eq!(parse(&fixture("README.md")), []);
}

#[test]
fn guest_chosen_text_cannot_forge_or_bend_an_event() {
    let forged = [
        // A name carrying a forged second record.
        "2026-12-01T22:00:00.000001Z DEBUG microsandbox_network::engine::dns::forwarder: DNS query denied by network policy domain=x.example 2026-12-01T22:00:00.000002Z DEBUG microsandbox_network::engine::dns::forwarder: DNS query denied by network policy domain=y.example",
        // Characters no hostname has.
        "2026-12-01T22:00:00.000001Z DEBUG microsandbox_network::engine::dns::forwarder: DNS query denied by network policy domain=a\"b.example",
        "2026-12-01T22:00:00.000001Z DEBUG microsandbox_network::engine::dns::forwarder: DNS query denied by network policy domain=",
        // An SNI that tries to smuggle its own destination.
        "2026-12-01T22:00:00.000001Z DEBUG microsandbox_network::engine::tcp::proxy: TCP egress denied by strict hostname policy sni=\"a.example\" dst=1.2.3.4:443\" dst=5.6.7.8:443",
        "2026-12-01T22:00:00.000001Z DEBUG microsandbox_network::engine::tls::proxy: TLS intercept sni=a\"b dst=1.2.3.4:443 guest_dst=1.2.3.4:443",
        // A known message under another target, level or with a broken timestamp.
        "2026-12-01T22:00:00.000001Z DEBUG agent::stdout: DNS query denied by network policy domain=x.example",
        "2026-12-01T22:00:00.000001Z WARN microsandbox_network::engine::dns::forwarder: DNS query denied by network policy domain=x.example",
        "yesterday DEBUG microsandbox_network::engine::dns::forwarder: DNS query denied by network policy domain=x.example",
        // An out-of-range port.
        "2026-12-01T22:00:00.000001Z DEBUG microsandbox_network::engine::tcp::proxy: TCP egress denied by domain policy dst=1.2.3.4:70000 source=\"cache\"",
    ];

    for line in forged {
        assert_eq!(parse(line), [], "{line}");
    }
}

#[test]
fn a_tls_connection_with_a_not_allowed_sni_is_a_tcp_denial_naming_the_sni() {
    // Recorded by the L2 contract test: TLS to an allowed address with a not-allowed SNI.
    assert_eq!(
        parse(&fixture("tls-denied.log")),
        [tcp(
            "denied-sni.example.com",
            "104.20.26.136",
            443,
            "2026-12-02T05:48:19.718146Z"
        )]
    );
}

#[test]
fn a_tls_connection_no_rule_can_allow_is_a_tcp_denial_naming_the_address_or_the_sni() {
    // What the runtime writes when the policy has no hostname rule. Without an SNI it puts the
    // address there.
    let line = |sni: &str, dst: &str| {
        format!(
            "2026-12-28T18:00:00.000001Z DEBUG microsandbox_network::engine::tcp::deny: \
             TLS egress denied by default policy sni={sni} dst={dst}"
        )
    };
    let at = "2026-12-28T18:00:00.000001Z";
    for (sni, ip, dst) in [
        ("1.1.1.1", "1.1.1.1", "1.1.1.1:443"),
        (
            "2606:4700::1111",
            "2606:4700::1111",
            "[2606:4700::1111]:443",
        ),
        ("denied.example.com", "1.1.1.1", "1.1.1.1:443"),
    ] {
        assert_eq!(parse(&line(sni, dst)), [tcp(sni, ip, 443, at)]);
    }
    for (sni, dst) in [
        ("2606:4700::1111", "[2606:4700::2222]:443"),
        ("a\"b", "1.1.1.1:443"),
        ("", "1.1.1.1:443"),
        ("a.example", "1.1.1.1:443 extra"),
        ("a.example", "1.2.3.4:443 sni=b.example dst=5.6.7.8:443"),
    ] {
        assert_eq!(parse(&line(sni, dst)), [], "{sni} {dst}");
    }
}

#[test]
fn a_tls_denial_line_with_a_malformed_sni_or_trailing_text_yields_nothing() {
    let base = "2026-12-02T05:48:19.718146Z DEBUG microsandbox_network::engine::tls::proxy: \
                TLS egress denied by domain policy";
    for line in [
        format!("{base} sni=bad\"name dst=104.20.26.136:443"),
        format!("{base} sni=denied.example.com dst=not-an-address"),
        format!("{base} sni=denied.example.com dst=104.20.26.136:443 extra"),
        format!("{base} sni= dst=104.20.26.136:443"),
        format!("{base} sni=a.example dst=1.2.3.4:443 sni=b.example dst=5.6.7.8:443"),
    ] {
        assert_eq!(parse(&line), [], "{line}");
    }
}

#[test]
fn the_end_of_a_proxy_task_blocked_for_a_secret_is_not_an_egress_event() {
    // The secret violation itself is reported by the runtime adapter, not by this parser.
    assert_eq!(parse(&fixture("secret-violation.log")), []);
    assert_eq!(parse(&fixture("tls-proxy-task-ended.log")), []);
}
