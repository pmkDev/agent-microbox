//! L1: the sending side of the protocol against the stand-in receiver, over real TLS.

#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "support/receiver.rs"]
mod receiver;

use std::path::PathBuf;
use std::time::Duration;

use microbox_recorder::{Endpoint, HostService, Record, Recording};
use receiver::{KEY, Receiver};

fn temp_dir(label: &str) -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("microbox-recorder-{label}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn endpoint(receiver: &Receiver) -> Endpoint {
    Endpoint {
        address: format!("127.0.0.1:{}", receiver.port),
        ca: receiver.ca.clone(),
        patience: Duration::from_secs(2),
    }
}

/// `n` records of a recording.
fn records(n: u64) -> Vec<Record> {
    let mut recording = Recording::new(1000);
    (0..n).map(|i| recording.lost(i, 1)).collect()
}

fn seqs(receiver: &Receiver) -> Vec<u64> {
    receiver
        .records()
        .iter()
        .map(|r| r["seq"].as_u64().unwrap())
        .collect()
}

#[test]
fn it_registers_once_and_sends_records_with_the_key_it_got() {
    let receiver = Receiver::start(&temp_dir("send"));
    let mut service = HostService::register(&endpoint(&receiver)).unwrap();
    let records = records(3);
    service.send(&records[..2]).unwrap();
    service.send(&records[2..]).unwrap();
    assert_eq!(seqs(&receiver), [1, 2, 3]);
    receiver.with(|s| {
        assert_eq!(s.registrations, [serde_json::json!({"protocol": 1})]);
        assert!(s.refused.is_empty());
    });
}

#[test]
fn a_second_registration_is_an_error() {
    let receiver = Receiver::start(&temp_dir("twice"));
    HostService::register(&endpoint(&receiver)).unwrap();
    let error = HostService::register(&endpoint(&receiver)).unwrap_err();
    assert!(error.to_string().contains("409"), "{error}");
}

#[test]
fn an_unreachable_or_untrusted_service_or_a_bad_key_is_no_registration() {
    let receiver = Receiver::start(&temp_dir("refused"));
    let other = Receiver::start(&temp_dir("other"));
    let good = endpoint(&receiver);
    let unreachable = Endpoint {
        address: "127.0.0.1:1".to_owned(),
        ..good.clone()
    };
    assert!(HostService::register(&unreachable).is_err());
    let untrusted = Endpoint {
        ca: other.ca.clone(),
        ..good.clone()
    };
    assert!(HostService::register(&untrusted).is_err());
    receiver.with(|s| assert!(s.registrations.is_empty()));
    // A key that would write a header of its own.
    receiver.with(|s| s.key = Some("dummy-secret-0000\r\nX-Other: 1".to_owned()));
    let error = HostService::register(&good).unwrap_err();
    assert!(!error.to_string().contains("dummy-secret"), "{error}");
}

#[test]
fn a_batch_whose_answer_got_lost_is_sent_again() {
    let receiver = Receiver::start(&temp_dir("retry"));
    let mut service = HostService::register(&endpoint(&receiver)).unwrap();
    receiver.with(|s| s.drop_answers = 1);
    service.send(&records(2)).unwrap();
    assert_eq!(seqs(&receiver), [1, 2]);
}

#[test]
fn a_request_never_exceeds_what_the_protocol_promises() {
    // The worst case: command lines full of characters JSON writes in six.
    let receiver = Receiver::start(&temp_dir("large"));
    let mut service = HostService::register(&endpoint(&receiver)).unwrap();
    let mut recording = Recording::new(1000);
    recording.begin(2);
    let argument = "01".repeat(100 * 1024);
    let mut batch = Vec::new();
    for serial in 1..=30 {
        for (kind, text) in [
            (
                1300,
                "arch=c000003e syscall=59 ppid=1 pid=2 uid=0 exe=\"/bin/a\"".to_owned(),
            ),
            (1309, format!("argc=1 a0={argument}")),
            (1320, String::new()),
        ] {
            let text = format!("audit(1.0:{serial}): {text}");
            batch.extend(recording.feed(kind, text.as_bytes()));
        }
    }
    assert_eq!(batch.len(), 30);
    service.send(&batch).unwrap();
    assert_eq!(seqs(&receiver), (1..=30).collect::<Vec<_>>());
    let largest = receiver.with(|s| s.largest);
    assert!(largest <= 16 * 1024 * 1024, "{largest}");
    assert!(
        largest > 1024 * 1024,
        "{largest}: nothing was sent together"
    );
}

#[test]
fn records_that_cannot_be_delivered_are_an_error() {
    let receiver = Receiver::start(&temp_dir("undelivered"));
    let mut service = HostService::register(&endpoint(&receiver)).unwrap();
    receiver.with(|s| s.always = Some(401));
    let refused = service.send(&records(1)).unwrap_err();
    assert!(refused.to_string().contains("401"), "{refused}");
    // A server error may pass: it is retried until the patience runs out.
    receiver.with(|s| s.always = Some(503));
    let failed = service.send(&records(1)).unwrap_err();
    assert!(failed.to_string().contains("503"), "{failed}");
    assert!(!format!("{service:?} {refused:?} {failed:?}").contains(KEY));
}
