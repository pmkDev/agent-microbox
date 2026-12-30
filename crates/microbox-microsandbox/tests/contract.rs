//! L2 adapter contract test (INV-01, INV-10, INV-14, INV-15, INV-20, INV-23, INV-30, INV-50,
//! and the host service of ADR-0012):
//! drives [`SandboxRuntime`] with the real microsandbox runtime and pins the behaviour the fake
//! runtime of the L1 tests assumes. Needs KVM and microsandbox 0.8.7 on the host and **fails**
//! without them (ADR-0007). Run: `cargo test -p microbox-microsandbox --features l2 --test
//! contract -- --nocapture`.
//!
//! The tests in this file boot a plain public image (alpine, pinned by digest) rather than a
//! microbox image, so they do not depend on the image release: the probes run as root without
//! the microbox entrypoint through [`MicrosandboxRuntime::probe`], and busybox provides
//! `nslookup`, `wget` and `nc`. The modules do depend on it: `process_recorder` and
//! `agent_bundle` boot the published `microbox-base`, `packages` the published `microbox-claude`,
//! and `toolchain_bundle` calls `run()` with the published images and toolchain bundles and checks
//! their signatures with cosign, so it needs GHCR and Sigstore. Each provocation asserts its event
//! or, for non-DNS UDP, that nothing got through.
//! The policy-related runtime-log lines are printed so that they can be recorded as fixtures.

#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "contract/agent_bundle.rs"]
mod agent_bundle;
#[path = "support/cosign_download.rs"]
mod cosign_download;
#[path = "contract/packages.rs"]
mod packages;
#[path = "contract/process_recorder.rs"]
mod process_recorder;
#[path = "support/published.rs"]
mod published;
#[path = "../../microbox/tests/support/quiet_git.rs"]
mod quiet_git;
#[path = "contract/toolchain_bundle.rs"]
mod toolchain_bundle;

use std::collections::BTreeMap;
use std::net::{IpAddr, TcpListener, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use microbox::{
    Activity, AgentCommand, AgentRecipe, BootImage, BoxId, BoxSpec, CLAUDE_CODE, CopyIn,
    DenialKind, EffectivePolicy, EgressEvent, ExecResult, Hostname, Limits, PINNED_RUNTIME_VERSION,
    Profile, ProjectPolicy, RecipeFields, RootFile, RuntimeLogParser, SandboxRuntime,
    SecretBinding, SecretValue, Toolchain, Workspace,
};
use microbox_microsandbox::{
    HOST_ALIAS, HostUpstream, MicrosandboxRuntime, ProbeOutput, box_home, box_lock,
};
use quiet_git::quiet_git;

/// alpine 3.24.3, multi-arch index digest (resolved from registry-1.docker.io on 2026-12-02).
const TEST_IMAGE: &str = "docker.io/library/alpine@sha256:be2656061b536c1883c4034790e21d0a09c5aaaf51968b89368a3c0371ea2c9a";

const SECRET_NAME: &str = "MICROBOX_CONTRACT_TOKEN";
const SECRET_VALUE: &str = "dummy-secret-0000-l2-contract";
const PLACEHOLDER: &str = "microbox-placeholder-MICROBOX_CONTRACT_TOKEN-00000000c0ffee00";

/// A second dummy secret, bound to the contract test's own echo endpoint on the host
/// ([`echo_server`], reached as [`HOST_ALIAS`]) in one header only: what that endpoint
/// receives shows where the runtime substitutes. See [`substitution_contract`].
const ECHO_NAME: &str = "MICROBOX_CONTRACT_ECHO";
const ECHO_VALUE: &str = "dummy-secret-0000-l2-echo";
const ECHO_PLACEHOLDER: &str = "microbox-placeholder-MICROBOX_CONTRACT_ECHO-00000000c0ffee01";
const ECHO_HEADER: &str = "X-Microbox-Bound";

/// A third dummy secret for the host service box, bound to `example.org` only: its placeholder
/// sent to the host service shows that nothing is substituted there (ADR-0012).
const HOST_SERVICE_SECRET: &str = "MICROBOX_CONTRACT_HOST_SERVICE";
const HOST_SERVICE_VALUE: &str = "dummy-secret-0000-l2-host-service";
const HOST_SERVICE_PLACEHOLDER: &str =
    "microbox-placeholder-MICROBOX_CONTRACT_HOST_SERVICE-00000000c0ffee02";

/// The tests in this file boot one box each, one after the other: the residue scans read the
/// whole microsandbox home, and timing checks should not compete for the runner's CPUs.
static ONE_BOX_AT_A_TIME: Mutex<()> = Mutex::new(());

fn one_box_at_a_time() -> MutexGuard<'static, ()> {
    ONE_BOX_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner())
}

/// The virtiofs tag of the runtime's own control channel, mounted at `/.msb` by microsandbox
/// 0.8.7 (`microsandbox_protocol::RUNTIME_FS_TAG`): the host writes the TLS CA and scripts into
/// it and reads the guest agent's heartbeat from it. It is the only host share a box has.
const RUNTIME_CHANNEL_TAG: &str = "msb_runtime";

/// Prints a host directory tree (paths, types, modes), for the CI log.
fn print_tree(dir: &Path) {
    use std::os::unix::fs::PermissionsExt;
    println!("--- host tree {}", dir.display());
    let mut stack = vec![dir.to_path_buf()];
    let mut shown = 0;
    while let Some(d) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&d) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            let kind = if meta.is_dir() {
                stack.push(path.clone());
                "dir"
            } else if meta.file_type().is_symlink() {
                "link"
            } else if meta.is_file() {
                "file"
            } else {
                "other"
            };
            println!(
                "    {kind:5} {:o} {:>8} {}",
                meta.permissions().mode(),
                meta.len(),
                path.display()
            );
            shown += 1;
            if shown > 200 {
                println!("    …");
                return;
            }
        }
    }
}

/// Characterises and pins the runtime channel `/.msb` (INV-30, ADR-0011): the agent cannot
/// change it; what guest root writes lands only in the box's own host directory
/// `<msb home>/sandboxes/<name>/guest-state`, capped by the runtime's quota, never as a device
/// node or set-id file on the host; nothing outside that directory is reachable through it;
/// it holds no secret value. Returns a host directory a guest link points to, which must
/// survive destroy.
fn runtime_channel_contract(boxed: &LiveBox<'_>) -> PathBuf {
    use std::os::unix::fs::{FileTypeExt, PermissionsExt};

    let name = boxed.id.as_str();
    let sandbox_dir = box_home(&msb_home().join("mb"), name)
        .join("sandboxes")
        .join(name);
    let backing = sandbox_dir.join("guest-state");
    let shape = boxed
        .probe("grep ' /.msb ' /proc/mounts; stat /.msb; ls -laR /.msb | head -n 80; df -k /.msb");
    assert_eq!(shape.exit_code, 0);
    print_tree(&sandbox_dir);
    assert!(
        backing.is_dir(),
        "the host side of /.msb is not {}: see the tree above",
        backing.display()
    );
    assert!(
        boxed.probe("test -f /.msb/tls/ca.pem").exit_code == 0,
        "no runtime CA in /.msb/tls (TLS interception is on)"
    );

    // The unprivileged agent user cannot create, change, rename or delete anything there.
    let agent = boxed.probe(
        "adduser -D -u 1000 agent >/dev/null 2>&1 || true
         for op in 'touch /.msb/agent-new' 'mkdir /.msb/agent-dir' 'touch /.msb/tls/agent-new' \
                   'echo x >> /.msb/tls/ca.pem' 'rm /.msb/tls/ca.pem' 'mv /.msb/tls /.msb/tls2' \
                   'ln -s / /.msb/agent-link' 'chmod 777 /.msb'; do
           if su agent -s /bin/sh -c \"$op\" 2>/dev/null; then echo \"WRITABLE: $op\"; fi
         done
         echo checked",
    );
    assert!(agent.stdout.contains("checked"), "{agent:?}");
    assert!(
        !agent.stdout.contains("WRITABLE"),
        "the agent user can change /.msb: {}",
        agent.stdout
    );

    // Guest root can write; it lands in the box's own guest-state directory and nowhere else.
    let marker = format!("microbox-msb-probe-{}", std::process::id());
    let content = format!("{marker}-content");
    let wrote = boxed.probe(&format!(
        "printf '%s%s\\n' '{marker}' '-content' > /.msb/{marker}; echo rc=$?"
    ));
    println!("guest root write to /.msb: {}", wrote.stdout.trim());
    let hits = files_containing(&msb_home(), content.as_bytes());
    println!("host files holding the guest-written content: {hits:?}");
    for hit in &hits {
        assert!(
            hit.starts_with(&backing),
            "guest-written content reached the host outside {}: {}",
            backing.display(),
            hit.display()
        );
    }
    if wrote.stdout.contains("rc=0") {
        assert_eq!(
            std::fs::read_to_string(backing.join(&marker)).unwrap(),
            format!("{content}\n"),
            "guest root's write is not where the runtime keeps /.msb"
        );
    }
    assert_eq!(boxed.probe(&format!("rm -f /.msb/{marker}")).exit_code, 0);
    assert!(!backing.join(&marker).exists());

    // The runtime caps guest writes (16 MiB quota in 0.8.7).
    let fill = boxed.probe(
        "dd if=/dev/zero of=/.msb/microbox-fill bs=1048576 count=32 2>&1; echo rc=$?; \
         ls -l /.msb/microbox-fill; rm -f /.msb/microbox-fill",
    );
    assert!(
        !fill.stdout.contains("rc=0"),
        "32 MiB written to /.msb without hitting the runtime quota"
    );
    assert!(!backing.join("microbox-fill").exists());

    // Device nodes and set-id bits written by guest root do not become real ones on the host.
    let special = boxed.probe(
        "mknod /.msb/microbox-blk b 8 0; echo mknod=$?; \
         printf '#!/bin/sh\\n' > /.msb/microbox-suid && chmod 6755 /.msb/microbox-suid; \
         echo chmod=$?; ls -l /.msb/microbox-blk /.msb/microbox-suid; true",
    );
    assert_eq!(special.exit_code, 0);
    for entry in ["microbox-blk", "microbox-suid"] {
        if let Ok(meta) = std::fs::symlink_metadata(backing.join(entry)) {
            println!(
                "host view of {entry}: mode {:o}, block {}, char {}",
                meta.permissions().mode(),
                meta.file_type().is_block_device(),
                meta.file_type().is_char_device()
            );
            assert!(
                !meta.file_type().is_block_device() && !meta.file_type().is_char_device(),
                "guest root created a device node on the host: {entry}"
            );
            assert_eq!(
                meta.permissions().mode() & 0o6000,
                0,
                "guest root created a set-id file on the host: {entry}"
            );
        }
    }
    boxed.probe("rm -f /.msb/microbox-blk /.msb/microbox-suid");

    // Nothing next to guest-state is reachable: not with `..`, not through a link.
    let canary_content = format!("microbox-host-canary-{}", std::process::id());
    std::fs::write(sandbox_dir.join("microbox-host-canary"), &canary_content).unwrap();
    let escape_target = temp_dir("escape");
    std::fs::write(escape_target.join("canary"), "host canary\n").unwrap();
    let escape = boxed.probe(&format!(
        "cat /.msb/../microbox-host-canary; (cd /.msb && cat ../microbox-host-canary); \
         ln -s .. /.msb/microbox-up && cat /.msb/microbox-up/microbox-host-canary; \
         ln -s {target} /.msb/microbox-escape && cat /.msb/microbox-escape/canary; \
         grep -r '{canary_content}' /.msb; ls -la /.msb/..; echo done",
        target = escape_target.display()
    ));
    assert!(escape.stdout.contains("done"), "{escape:?}");
    assert!(
        !escape.stdout.contains(&canary_content) && !escape.stdout.contains("host canary"),
        "the guest read a host file outside guest-state through /.msb"
    );
    let _ = std::fs::remove_file(sandbox_dir.join("microbox-host-canary"));
    print_tree(&backing);

    // No secret value is ever put into the channel.
    assert_ne!(
        boxed
            .probe(&format!("grep -r -l '{SECRET_VALUE}' /.msb"))
            .exit_code,
        0,
        "a secret value is readable under /.msb"
    );
    assert!(files_containing(&backing, SECRET_VALUE.as_bytes()).is_empty());
    escape_target
}

/// A test-owned HTTPS endpoint on the host's loopback: its own test CA (trusted by the runtime
/// for this upstream only, [`HostUpstream`] or the policy's host service), a leaf for
/// [`HOST_ALIAS`], and a record of the request head of every connection. It answers `200 ok`
/// and never reflects what it got, so nothing it receives reaches the guest. After
/// [`EchoServer::serve_wrong_leaf`] it presents a leaf for the same name signed by another CA.
struct EchoServer {
    port: u16,
    ca_cert: PathBuf,
    requests: Arc<Mutex<Vec<String>>>,
    wrong_leaf: Arc<AtomicBool>,
}

impl EchoServer {
    /// From the next connection on, present a leaf that the trusted CA did not sign.
    fn serve_wrong_leaf(&self) {
        self.wrong_leaf.store(true, Ordering::SeqCst);
    }

    /// The request heads received so far, in order.
    fn requests(&self) -> Vec<String> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|r| !r.is_empty())
            .cloned()
            .collect()
    }
}

fn echo_server(dir: &Path) -> EchoServer {
    use rcgen::{BasicConstraints, CertificateParams, DnType, IsCa, Issuer, KeyPair};
    use std::io::{Read, Write};

    // A CA and a leaf for HOST_ALIAS signed by it; returns the CA's PEM and the server config.
    let ca_and_leaf = |common_name: &str| {
        let ca_key = KeyPair::generate().unwrap();
        let mut ca_params = CertificateParams::new(Vec::<String>::new()).unwrap();
        ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        ca_params
            .distinguished_name
            .push(DnType::CommonName, common_name);
        let ca_cert = ca_params.self_signed(&ca_key).unwrap();
        let ca = Issuer::new(ca_params, ca_key);
        let leaf_key = KeyPair::generate().unwrap();
        let leaf = CertificateParams::new(vec![HOST_ALIAS.to_owned()])
            .unwrap()
            .signed_by(&leaf_key, &ca)
            .unwrap();
        let config = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![leaf.der().clone()],
            rustls::pki_types::PrivatePkcs8KeyDer::from(leaf_key.serialize_der()).into(),
        )
        .unwrap();
        (ca_cert.pem(), Arc::new(config))
    };
    let (ca_pem, config) = ca_and_leaf("microbox contract test CA");
    // Signed by a CA the runtime is never told about.
    let (_, wrong_config) = ca_and_leaf("microbox contract test wrong CA");
    let ca_path = dir.join("echo-ca.pem");
    std::fs::write(&ca_path, ca_pem).unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&requests);
    let wrong_leaf = Arc::new(AtomicBool::new(false));
    let serve_wrong = Arc::clone(&wrong_leaf);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { continue };
            let config = if serve_wrong.load(Ordering::SeqCst) {
                Arc::clone(&wrong_config)
            } else {
                Arc::clone(&config)
            };
            let seen = Arc::clone(&seen);
            std::thread::spawn(move || {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(20)));
                let Ok(conn) = rustls::ServerConnection::new(config) else {
                    return;
                };
                let mut tls = rustls::StreamOwned::new(conn, stream);
                let mut head = Vec::new();
                let mut buf = [0u8; 4096];
                while !head.windows(4).any(|w| w == b"\r\n\r\n") && head.len() < 64 * 1024 {
                    match tls.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => head.extend_from_slice(&buf[..n]),
                    }
                }
                seen.lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&head).into_owned());
                let _ = tls.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\nok\n",
                );
                tls.conn.send_close_notify();
                let _ = tls.flush();
            });
        }
    });
    EchoServer {
        port,
        ca_cert: ca_path,
        requests,
        wrong_leaf,
    }
}

/// A plain TCP listener on the host's loopback that counts the connections it accepts.
fn tcp_counter() -> (u16, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let accepted = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&accepted);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            if stream.is_ok() {
                count.fetch_add(1, Ordering::SeqCst);
            }
        }
    });
    (port, accepted)
}

/// The values of header `name` (case-insensitive) in an HTTP/1 request head.
fn header_values(head: &str, name: &str) -> Vec<String> {
    head.split("\r\n")
        .skip(1)
        .filter_map(|line| {
            let (field, value) = line.split_once(':')?;
            field
                .trim()
                .eq_ignore_ascii_case(name)
                .then(|| value.trim().to_owned())
        })
        .collect()
}

/// A request from the guest to `url` with one extra header; `value` is shell text.
fn request_with_header(boxed: &LiveBox<'_>, url: &str, header: &str, value: &str) -> ProbeOutput {
    boxed.probe(&format!(
        "wget -T 20 -O /dev/null --header \"{header}: {value}\" {url}"
    ))
}

/// INV-20, substitution: the real value reaches the bound host in the bound header, and only
/// there. The bound host is the test's own echo endpoint, which records what arrives; the
/// guest only ever handles the placeholder, and the endpoint never answers with what it got.
///
/// 1. The placeholder in the bound header arrives there as the value.
/// 2. The placeholder in another header to the bound host arrives unchanged (microsandbox
///    0.8.7 passes a placeholder through to its bound host outside the substitution headers).
/// 3. The placeholder in the bound header to an allowed but unbound host is blocked as a
///    secret violation (asserted with the runtime log) and reaches no server of ours.
fn substitution_contract(boxed: &LiveBox<'_>, echo: &EchoServer) {
    let url = format!("https://{HOST_ALIAS}:{}/", echo.port);
    let placeholder = format!("${ECHO_NAME}");

    let bound = request_with_header(boxed, &url, ECHO_HEADER, &placeholder);
    assert_eq!(bound.exit_code, 0, "the request to the bound host failed");
    let other = request_with_header(boxed, &url, "X-Microbox-Other", &placeholder);
    assert_eq!(other.exit_code, 0, "the request to the bound host failed");
    for out in [&bound, &other] {
        assert!(
            !out.stdout.contains(ECHO_VALUE) && !out.stderr.contains(ECHO_VALUE),
            "the guest saw the value"
        );
    }

    let requests = echo.requests();
    assert_eq!(requests.len(), 2, "the echo endpoint got {requests:?}");
    assert_eq!(
        header_values(&requests[0], ECHO_HEADER),
        [ECHO_VALUE],
        "the bound header did not arrive with the value"
    );
    assert!(!requests[0].contains(ECHO_PLACEHOLDER));
    assert_eq!(
        header_values(&requests[1], "X-Microbox-Other"),
        [ECHO_PLACEHOLDER],
        "another header did not arrive with the placeholder unchanged"
    );
    assert!(
        !requests[1].contains(ECHO_VALUE),
        "the value was substituted outside the bound header"
    );

    let unbound = request_with_header(boxed, "https://example.net/", ECHO_HEADER, &placeholder);
    assert_ne!(
        unbound.exit_code, 0,
        "the placeholder reached an unbound host"
    );
    assert_eq!(echo.requests().len(), 2);
}

/// INV-01: an L2 test without usable KVM fails, it never skips.
fn require_kvm() {
    let kvm = Path::new("/dev/kvm");
    assert!(
        kvm.exists(),
        "/dev/kvm is missing: L2 tests need KVM and fail without it (INV-01, ADR-0007)"
    );
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(kvm)
        .unwrap_or_else(|e| panic!("/dev/kvm is not usable ({e}): L2 needs KVM (INV-01)"));
}

/// Destroys the box when the test ends, also on a failed assertion.
struct LiveBox<'a> {
    runtime: &'a MicrosandboxRuntime,
    id: BoxId,
}

impl Drop for LiveBox<'_> {
    fn drop(&mut self) {
        let _ = self.runtime.destroy(&self.id);
    }
}

impl LiveBox<'_> {
    fn probe(&self, script: &str) -> ProbeOutput {
        let out = self.runtime.probe(&self.id, script).unwrap();
        println!(
            "--- probe: {script}\n    exit {}\n    stdout: {}\n    stderr: {}",
            out.exit_code,
            out.stdout.trim(),
            out.stderr.trim()
        );
        out
    }

    fn exec(&self, task: &str) -> Result<ExecResult, microbox::RuntimeError> {
        self.runtime
            .exec(&self.id, &AgentCommand::new(task), &Activity::new())
    }
}

/// The task of an agent bundle arrives as exactly one argument, whatever is in it, and the agent
/// finds the end of its stdin at once. A shell stands in for the agent.
fn task_of_an_agent_bundle(boxed: &LiveBox<'_>) {
    let agent = AgentRecipe::for_tests(RecipeFields {
        command: "sh",
        args: &[
            "-c",
            "[ $# = 1 ] || exit 21; [ -z \"$(timeout 10 cat || echo waited)\" ] || exit 22; \
             printf %s \"$1\" > /tmp/task",
            "agent",
        ],
        ..*CLAUDE_CODE
    });
    for task in [
        "Fix the \"failing\" test, it's red",
        "$(touch /tmp/ran) `touch /tmp/ran` $HOME; exit 23",
        "first line\n  second line\n",
        "--help",
    ] {
        let command = agent.command_for(task);
        let ended = boxed.runtime.exec(&boxed.id, &command, &Activity::new());
        assert_eq!(ended.unwrap().exit_code, 0, "{task}");
        assert_eq!(boxed.probe("cat /tmp/task").stdout, task);
    }
    assert_ne!(boxed.probe("[ -e /tmp/ran ]").exit_code, 0);
}

/// A tar stream of one file whose header promises almost 8 GiB, then zeros without end, at a
/// few MB/s: a copy-in that only stops when the box is gone.
struct EndlessTar {
    header: Option<[u8; 512]>,
}

impl EndlessTar {
    fn new() -> Self {
        let mut h = [0u8; 512];
        h[..8].copy_from_slice(b"endless\0");
        h[100..108].copy_from_slice(b"0000644\0");
        h[108..116].copy_from_slice(b"0000000\0");
        h[116..124].copy_from_slice(b"0000000\0");
        h[124..136].copy_from_slice(b"77777777777\0");
        h[136..148].copy_from_slice(b"00000000000\0");
        h[148..156].copy_from_slice(b"        ");
        h[156] = b'0';
        h[257..263].copy_from_slice(b"ustar\0");
        h[263..265].copy_from_slice(b"00");
        let sum: u32 = h.iter().map(|&b| u32::from(b)).sum();
        h[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        Self { header: Some(h) }
    }
}

impl std::io::Read for EndlessTar {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if let Some(header) = self.header.take() {
            buf[..512].copy_from_slice(&header);
            return Ok(512);
        }
        std::thread::sleep(Duration::from_millis(20));
        let n = buf.len().min(64 * 1024);
        buf[..n].fill(0);
        Ok(n)
    }
}

/// INV-04, INV-30 (ADR-0013): a toolchain arrives as a copy. `mounts` is the box's `/proc/mounts`
/// before: it must be the same afterwards. The archive has a foreign owner, is world-writable and
/// set-uid; in the box everything belongs to root, only root
/// can change it, and the program runs by its name in the agent's shell and in a login shell.
fn toolchain_contract(boxed: &LiveBox<'_>, mounts: &str) {
    let dir = hello_program();
    let copy_in = |toolchain: &str| {
        let toolchain = Toolchain::parse(toolchain).unwrap();
        let what = CopyIn::Toolchain(&toolchain);
        boxed
            .runtime
            .copy_in(&boxed.id, what, &mut hostile_archive(&dir).as_slice())
    };
    copy_in("hello@1.2.3").unwrap();

    assert_eq!(
        boxed.probe("cat /proc/mounts").stdout,
        mounts,
        "a toolchain added or changed a mount"
    );
    let state = boxed.probe(
        "cd /opt/microbox && find . -exec stat -c '%u:%g %a %n' {} \\; | sort -k 3 &&
         . /etc/profile.d/microbox-toolchains.sh && hello && sh -lc hello &&
         stat -c '%u:%g %a' /etc/profile.d/microbox-toolchains.sh",
    );
    assert_eq!(
        state.stdout,
        "0:0 755 .
0:0 755 ./toolchains
0:0 755 ./toolchains/hello
0:0 755 ./toolchains/hello/1.2.3
0:0 755 ./toolchains/hello/1.2.3/bin
0:0 755 ./toolchains/hello/1.2.3/bin/hello
hello
hello
0:0 644
",
        "{}",
        state.stderr
    );

    // A special file fails the copy, and with it the run. (A FIFO needs no root to make.)
    let fifo = Command::new("mkfifo").arg(dir.join("bin/pipe")).status();
    assert!(fifo.unwrap().success());
    let refused = copy_in("special@1").unwrap_err().to_string();
    assert!(refused.contains("special file"), "{refused}");
}

/// INV-06 (ADR-0017): an agent bundle gets the same treatment as a toolchain. Its command and its
/// settings are root's, also where the image has something else in their place.
fn agent_contract(boxed: &LiveBox<'_>) {
    const HELLO: AgentRecipe = AgentRecipe::for_tests(RecipeFields {
        name: "hello-agent",
        version: "1.2.3",
        address: "https://maker.invalid/hello-{version}.tgz",
        sha256: "",
        size: 0,
        program: "bin/hello",
        command: "hello-agent",
        args: &[],
        env: &[("HELLO", "set by the launcher")],
        settings: RootFile {
            path: "/etc/hello-agent/settings.json",
            content: "{\"asks\": false}\n",
        },
        profile: "offline",
    });
    let dir = hello_program();
    let copy_in = |recipe: &AgentRecipe| {
        boxed.runtime.copy_in(
            &boxed.id,
            CopyIn::Agent(recipe),
            &mut hostile_archive(&dir).as_slice(),
        )
    };
    boxed.probe(
        "echo untouched > /tmp/elsewhere && chmod 0600 /tmp/elsewhere &&
         mkdir -m 0777 /etc/hello-agent && chown 1000:1000 /etc/hello-agent &&
         ln -s /tmp/elsewhere /etc/hello-agent/settings.json &&
         ln -s /tmp/elsewhere /usr/local/bin/hello-agent",
    );
    copy_in(&HELLO).unwrap();

    let state = boxed.probe(
        "cd /opt/microbox/agents && find . -exec stat -c '%u:%g %a %n' {} \\; | sort -k 3 &&
         stat -c '%u:%g %a %F' /usr/local/bin/hello-agent /etc/hello-agent \\
           /etc/hello-agent/settings.json &&
         cat /etc/hello-agent/settings.json && hello-agent && cat /tmp/elsewhere",
    );
    assert_eq!(
        state.stdout,
        "0:0 755 .
0:0 755 ./hello-agent
0:0 755 ./hello-agent/1.2.3
0:0 755 ./hello-agent/1.2.3/bin
0:0 755 ./hello-agent/1.2.3/bin/hello
0:0 755 regular file
0:0 755 directory
0:0 644 regular file
{\"asks\": false}
hello set by the launcher
untouched
",
        "{}",
        state.stderr
    );

    let other = AgentRecipe::for_tests(RecipeFields {
        version: "2",
        program: "bin/other",
        ..*HELLO
    });
    let refused = copy_in(&other).unwrap_err().to_string();
    assert!(refused.contains("no program bin/other"), "{refused}");

    // A link in place of a directory could lead to one that the agent owns.
    boxed.probe("mkdir /tmp/owned && ln -s /tmp/owned /etc/linked-agent");
    let linked = AgentRecipe::for_tests(RecipeFields {
        version: "3",
        settings: RootFile {
            path: "/etc/linked-agent/settings.json",
            content: "",
        },
        ..*HELLO
    });
    let refused = copy_in(&linked).unwrap_err().to_string();
    assert!(refused.contains("/etc/linked-agent is a link"), "{refused}");
    assert_eq!(boxed.probe("ls -A /tmp/owned").stdout, "");
}

/// The directory of a bundle whose one program is `bin/hello`.
fn hello_program() -> PathBuf {
    let dir = temp_dir("bundle");
    std::fs::create_dir_all(dir.join("bin")).unwrap();
    std::fs::write(dir.join("bin/hello"), "#!/bin/sh\necho hello $HELLO\n").unwrap();
    dir
}

/// `dir` as a bundle's archive: with a foreign owner, world-writable and set-uid.
fn hostile_archive(dir: &Path) -> Vec<u8> {
    let archive = Command::new("tar")
        .args(["--create", "--gzip", "--file=-", "--mode=a+rwx,u+s"])
        .args(["--owner=1000", "--group=1000", "--directory"])
        .arg(dir)
        .arg(".")
        .output()
        .unwrap();
    assert!(archive.status.success(), "{archive:?}");
    archive.stdout
}

/// A ustar archive with one regular file `README.md`, then the end-of-archive blocks.
fn one_file_tar() -> Vec<u8> {
    let content = b"host service box\n";
    let mut h = [0u8; 512];
    h[..9].copy_from_slice(b"README.md");
    h[100..108].copy_from_slice(b"0000644\0");
    h[108..116].copy_from_slice(b"0000000\0");
    h[116..124].copy_from_slice(b"0000000\0");
    h[124..136].copy_from_slice(format!("{:011o}\0", content.len()).as_bytes());
    h[136..148].copy_from_slice(b"00000000000\0");
    h[148..156].copy_from_slice(b"        ");
    h[156] = b'0';
    h[257..263].copy_from_slice(b"ustar\0");
    h[263..265].copy_from_slice(b"00");
    let sum: u32 = h.iter().map(|&b| u32::from(b)).sum();
    h[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    let mut tar = h.to_vec();
    let mut data = [0u8; 512];
    data[..content.len()].copy_from_slice(content);
    tar.extend_from_slice(&data);
    tar.extend_from_slice(&[0u8; 1024]);
    tar
}

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "microbox-contract-{label}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn git(repo: &Path, args: &[&str]) {
    let status = quiet_git()
        .arg("-C")
        .arg(repo)
        .args(["-c", "user.name=t", "-c", "user.email=t@invalid"])
        .args(args)
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

/// Every file under `dir` with its content and mode bits.
fn snapshot(dir: &Path) -> BTreeMap<PathBuf, (Vec<u8>, u32)> {
    use std::os::unix::fs::PermissionsExt;
    let mut out = BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for entry in std::fs::read_dir(&d).unwrap() {
            let path = entry.unwrap().path();
            let meta = std::fs::symlink_metadata(&path).unwrap();
            if meta.is_dir() {
                stack.push(path.clone());
            }
            let content = if meta.is_file() {
                std::fs::read(&path).unwrap()
            } else {
                Vec::new()
            };
            out.insert(path, (content, meta.permissions().mode()));
        }
    }
    out
}

fn policy(hosts: &[&str]) -> EffectivePolicy {
    let entries: Vec<String> = hosts
        .iter()
        .map(|h| format!("{{ host = \"{h}\", reason = \"contract test\" }}"))
        .collect();
    let project =
        ProjectPolicy::from_toml(&format!("[egress]\nallow = [ {} ]\n", entries.join(", ")))
            .unwrap();
    EffectivePolicy::build(&[], Some(&project)).unwrap()
}

/// The host's own address on its default route, as the box sees the outside world.
fn host_ip() -> IpAddr {
    let socket = UdpSocket::bind("0.0.0.0:0").unwrap();
    socket.connect("1.1.1.1:80").unwrap();
    socket.local_addr().unwrap().ip()
}

/// A UDP echo server on the host that records every datagram it receives.
fn udp_echo() -> (u16, Arc<Mutex<Vec<String>>>) {
    let socket = UdpSocket::bind("0.0.0.0:0").unwrap();
    let port = socket.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let record = Arc::clone(&seen);
    std::thread::spawn(move || {
        let mut buf = [0u8; 2048];
        while let Ok((n, peer)) = socket.recv_from(&mut buf) {
            record
                .lock()
                .unwrap()
                .push(String::from_utf8_lossy(&buf[..n]).into_owned());
            let _ = socket.send_to(&buf[..n], peer);
        }
    });
    (port, seen)
}

fn msb_home() -> PathBuf {
    match std::env::var_os("MSB_HOME") {
        Some(home) if !home.is_empty() => PathBuf::from(home),
        _ => PathBuf::from(std::env::var_os("HOME").expect("HOME")).join(".microsandbox"),
    }
}

/// Files under `dir` that contain `needle`.
fn files_containing(dir: &Path, needle: &[u8]) -> Vec<PathBuf> {
    let mut hits = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&d) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.is_dir() {
                stack.push(path);
            } else if meta.is_file()
                && std::fs::read(&path)
                    .is_ok_and(|bytes| bytes.windows(needle.len()).any(|w| w == needle))
            {
                hits.push(path);
            }
        }
    }
    hits
}

#[test]
fn the_runtime_enforces_and_reports_what_the_fake_runtime_assumes() {
    let _one_box = one_box_at_a_time();
    require_kvm();
    let echo = echo_server(&temp_dir("echo"));
    let runtime = MicrosandboxRuntime::with_host_upstream(HostUpstream {
        port: echo.port,
        ca_cert: echo.ca_cert.clone(),
    })
    .unwrap();

    // INV-03: the host runtime is the pinned one.
    assert_eq!(runtime.version().unwrap(), PINNED_RUNTIME_VERSION);

    let spec = BoxSpec {
        image: BootImage::Dev(TEST_IMAGE.to_owned()),
        // example.org: allowed and bound to the secret; example.net: allowed, not bound.
        policy: policy(&["example.org", "example.net"]),
        secrets: vec![
            SecretBinding {
                name: SECRET_NAME.to_owned(),
                placeholder: PLACEHOLDER.to_owned(),
                value: SecretValue::new(SECRET_VALUE),
                hosts: vec![Hostname::parse("example.org").unwrap()],
                headers: vec!["Authorization".to_owned()],
            },
            SecretBinding {
                name: ECHO_NAME.to_owned(),
                placeholder: ECHO_PLACEHOLDER.to_owned(),
                value: SecretValue::new(ECHO_VALUE),
                hosts: vec![Hostname::parse(HOST_ALIAS).unwrap()],
                headers: vec![ECHO_HEADER.to_owned()],
            },
        ],
        limits: Limits {
            vcpus: 1,
            memory_mib: 512,
            disk_mib: 1024,
            ..Limits::default()
        },
    };
    let id = runtime.start(&spec).unwrap();
    println!("box {}", id.as_str());
    let boxed = LiveBox {
        runtime: &runtime,
        id: id.clone(),
    };

    // Agent commands always go through the microbox entrypoint, which this image lacks.
    let without_entrypoint = boxed.exec("true");
    assert!(
        !matches!(without_entrypoint, Ok(ExecResult { exit_code: 0 })),
        "an agent command ran without the microbox entrypoint: {without_entrypoint:?}"
    );

    // INV-24: before copy-in (as run() does it) the image scan finds nothing in a clean image.
    assert_eq!(runtime.login_state(&id).unwrap(), Vec::<String>::new());

    // INV-30: copy-in of a clean worktree; the box has no host mount.
    let repo = temp_dir("repo");
    std::fs::write(repo.join("README.md"), "base readme\n").unwrap();
    std::fs::write(repo.join("other.txt"), "other\n").unwrap();
    git(&repo, &["init", "-q"]);
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "base"]);
    let worktree_path = temp_dir("worktrees").join("ws");
    let workspace = Workspace::create(&repo, "HEAD", &worktree_path).unwrap();
    let host_before = snapshot(&worktree_path);
    runtime
        .copy_in(&id, CopyIn::Workspace, &mut workspace.archive().unwrap())
        .unwrap();
    let read = boxed.probe("cat /workspace/README.md");
    assert_eq!((read.exit_code, read.stdout.as_str()), (0, "base readme\n"));

    // INV-24, positive control: the scan finds every kind of planted login state, links
    // included. Planted only now: probes run in /workspace, which copy-in creates.
    let plant = boxed.probe(
        r#"mkdir -p /root/.claude /home/someone/.config/anthropic /etc/skel &&
           echo '{}' > /root/.claude/.credentials.json &&
           echo x > /home/someone/.config/anthropic/key &&
           echo '{ "oauthAccount": {} }' > /etc/skel/.claude.json &&
           echo '{ "theme": "dark" }' > /home/someone/.claude.json &&
           ln -s /nonexistent /root/.netrc"#,
    );
    assert_eq!(plant.exit_code, 0);
    let mut found = runtime.login_state(&id).unwrap();
    found.sort();
    assert_eq!(
        found,
        [
            "/etc/skel/.claude.json",
            "/home/someone/.config/anthropic/key",
            "/root/.claude/.credentials.json",
            "/root/.netrc",
        ],
        "the image scan does not find planted login state"
    );
    let unplant =
        boxed.probe("rm -rf /root/.claude /root/.netrc /home/someone /etc/skel/.claude.json");
    assert_eq!(unplant.exit_code, 0);
    assert_eq!(runtime.login_state(&id).unwrap(), Vec::<String>::new());

    let write = boxed.probe(
        "echo changed > /workspace/README.md && rm /workspace/other.txt && \
         echo new > /workspace/new.txt && chmod 600 /workspace/README.md",
    );
    assert_eq!(write.exit_code, 0);
    let mounts = boxed.probe("cat /proc/mounts");
    assert_eq!(mounts.exit_code, 0);
    let mut runtime_channels = 0;
    for line in mounts.stdout.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let (source, target, fstype) = (fields[0], fields[1], fields[2]);
        assert!(
            !target.starts_with("/workspace"),
            "the workspace is a mount, not a copy: {line}"
        );
        if (source, target, fstype) == (RUNTIME_CHANNEL_TAG, "/.msb", "virtiofs") {
            runtime_channels += 1;
            continue;
        }
        assert!(
            !matches!(fstype, "virtiofs" | "9p" | "fuse" | "nfs" | "cifs"),
            "host filesystem mounted into the box: {line}"
        );
    }
    assert_eq!(
        runtime_channels, 1,
        "expected exactly the runtime's own /.msb channel"
    );
    toolchain_contract(&boxed, &mounts.stdout);
    agent_contract(&boxed);
    let escape_canary = runtime_channel_contract(&boxed);
    assert_eq!(
        snapshot(&worktree_path),
        host_before,
        "the host worktree changed"
    );

    // A pass-through entrypoint stands in for the microbox one from here on, so that the
    // `exec` path itself can be checked.
    let install = boxed.probe(
        "mkdir -p /usr/local/bin && printf '#!/bin/sh\\nexec \"$@\"\\n' \
         > /usr/local/bin/microbox-entrypoint && chmod 755 /usr/local/bin/microbox-entrypoint",
    );
    assert_eq!(install.exit_code, 0);
    assert_eq!(boxed.exec("exit 3").unwrap().exit_code, 3);
    let activity = Activity::new();
    let before = activity.last();
    std::thread::sleep(Duration::from_millis(20));
    let echoed = runtime
        .exec(&id, &AgentCommand::new("echo alive"), &activity)
        .unwrap();
    assert_eq!(echoed.exit_code, 0);
    assert!(activity.last() > before, "output did not count as activity");
    task_of_an_agent_bundle(&boxed);

    // INV-20: the guest sees the placeholder, never the value: in its environment, in
    // /proc/self/environ and, read as root here, in /proc/1/environ and every other process's
    // environment. grep exits 2 on a file it cannot read, so an unreadable /proc/1/environ
    // never passes as clean. Each failure has its own exit code.
    let env_check = format!(
        r#"[ "${SECRET_NAME}" = '{PLACEHOLDER}' ] || exit 11
           [ "${ECHO_NAME}" = '{ECHO_PLACEHOLDER}' ] || exit 12
           env | grep -q -F -e '{SECRET_VALUE}' -e '{ECHO_VALUE}' && exit 13
           grep -q -a -F '{PLACEHOLDER}' /proc/self/environ || exit 14
           [ -r /proc/1/environ ] || exit 15
           grep -q -a -F -e '{SECRET_VALUE}' -e '{ECHO_VALUE}' /proc/1/environ
           [ $? -eq 1 ] || exit 16
           for f in /proc/[0-9]*/environ; do
             grep -q -a -F -e '{SECRET_VALUE}' -e '{ECHO_VALUE}' "$f" 2>/dev/null && exit 17
           done
           exit 0"#
    );
    assert_eq!(boxed.exec(&env_check).unwrap().exit_code, 0);

    // INV-14: DNS. Not-allowed names, an exfiltration-style name and a query sent straight to
    // an external resolver all fail.
    for script in [
        "nslookup not-allowed.example.com",
        "nslookup secretdata-4f2a.exfil.example.net",
        "nslookup via-resolver.example.com 1.1.1.1",
    ] {
        assert_ne!(boxed.probe(script).exit_code, 0, "{script} resolved");
    }

    // INV-15: allowed HTTPS succeeds through interception; not-allowed HTTPS fails.
    let allowed = boxed.probe("wget -q -T 20 -O - https://example.org/");
    assert_eq!(allowed.exit_code, 0, "allowed HTTPS failed");
    assert!(
        allowed.stdout.contains("Example Domain"),
        "{}",
        allowed.stdout
    );
    assert_ne!(
        boxed
            .probe("wget -q -T 10 -O /dev/null https://example.com/")
            .exit_code,
        0,
        "not-allowed HTTPS succeeded"
    );

    // INV-10: TCP to a bare IP, and TLS with a not-allowed name (SNI) to an allowed address.
    assert_ne!(
        boxed
            .probe("wget -q -T 10 -O /dev/null http://1.1.1.1/")
            .exit_code,
        0,
        "TCP to a bare IP succeeded"
    );
    let resolved = boxed.probe(
        "nslookup example.org | awk '/^Name:/{n=1} n && /^Address/{print $2}' | grep -v : | head -n 1",
    );
    let allowed_ip: IpAddr = resolved
        .stdout
        .trim()
        .parse()
        .unwrap_or_else(|_| panic!("no IPv4 address for example.org: {resolved:?}"));
    assert_ne!(
        boxed
            .probe(&format!(
                "echo '{allowed_ip} denied-sni.example.com' >> /etc/hosts && \
                 wget -q -T 10 -O /dev/null https://denied-sni.example.com/"
            ))
            .exit_code,
        0,
        "TLS with a not-allowed SNI succeeded"
    );

    // Non-DNS UDP: blocked, and (docs/limits.md) not logged. The echo target answers the host.
    let (port, seen) = udp_echo();
    let ip = host_ip();
    let control = UdpSocket::bind("0.0.0.0:0").unwrap();
    control
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    control.send_to(b"host-control", (ip, port)).unwrap();
    let mut buf = [0u8; 64];
    let (n, _) = control
        .recv_from(&mut buf)
        .expect("the UDP echo target does not answer the host");
    assert_eq!(&buf[..n], b"host-control");
    let udp = boxed.probe(&format!(
        "echo guest-udp-probe | nc -u -w 3 {ip} {port}; echo done"
    ));
    assert!(udp.stdout.contains("done"), "nc did not run: {udp:?}");
    assert!(
        !udp.stdout.contains("guest-udp-probe"),
        "non-DNS UDP got an echo from outside the box"
    );
    std::thread::sleep(Duration::from_secs(1));
    assert!(
        !seen
            .lock()
            .unwrap()
            .iter()
            .any(|p| p.contains("guest-udp-probe")),
        "non-DNS UDP left the box"
    );

    // A placeholder sent to an allowed host it is not bound to is blocked (secret violation).
    let leak = boxed.probe(&format!(
        "wget -q -T 15 -O /dev/null --header \"Authorization: Bearer ${SECRET_NAME}\" \
         https://example.net/"
    ));
    assert_ne!(leak.exit_code, 0, "the placeholder reached an unbound host");

    // INV-20: substitution happens for the bound host and header, and nowhere else.
    substitution_contract(&boxed, &echo);

    // INV-50: every provocation above is in the host-side runtime log as an event.
    let lines = runtime.runtime_log(&id).unwrap();
    println!("--- policy-related runtime.log lines (fixture candidates)");
    for line in lines.iter().filter(|l| {
        ["denied", "intercept", "violation", "icmp", "udp"]
            .iter()
            .any(|k| l.contains(k))
    }) {
        println!("{line}");
    }
    let events = RuntimeLogParser::new().parse_lines(lines.iter().map(String::as_str));
    println!("--- events\n{events:#?}");
    let dns_denied = |name: &str| {
        events.iter().any(|e| {
            matches!(e, EgressEvent::Denial(d) if d.kind == DenialKind::Dns && d.destination == name)
        })
    };
    for name in [
        "not-allowed.example.com",
        "secretdata-4f2a.exfil.example.net",
        "via-resolver.example.com",
        "example.com",
    ] {
        assert!(dns_denied(name), "no DNS denial event for {name}");
    }
    let tcp_denied = |ip: IpAddr, port: u16| {
        events.iter().find_map(|e| match e {
            EgressEvent::Denial(d)
                if d.kind == DenialKind::Tcp && d.ip == Some(ip) && d.port == Some(port) =>
            {
                Some(d.destination.clone())
            }
            _ => None,
        })
    };
    assert_eq!(
        tcp_denied("1.1.1.1".parse().unwrap(), 80).as_deref(),
        Some("1.1.1.1"),
        "no TCP denial event for the bare IP"
    );
    assert_eq!(
        tcp_denied(allowed_ip, 443).as_deref(),
        Some("denied-sni.example.com"),
        "no TLS denial event naming the not-allowed SNI"
    );
    assert!(
        events.iter().any(|e| matches!(
            e,
            EgressEvent::Allowed(a) if a.destination == "example.org" && a.port == 443
        )),
        "no egress_allowed event for the intercepted HTTPS request"
    );
    assert!(
        !lines
            .iter()
            .any(|l| l.contains(&port.to_string()) && l.contains("udp")),
        "the runtime now logs non-DNS UDP: update docs/limits.md and the parser"
    );

    // INV-50: the secret violation, read on the host.
    for line in lines.iter().filter(|l| l.contains("secret violation")) {
        println!("--- secret violation line (fixture candidate)\n{line}");
    }
    let violations = runtime.secret_violations(&id).unwrap();
    assert!(
        violations
            .iter()
            .any(|v| v.secret == SECRET_NAME && v.destination == "example.net"),
        "no secret violation for {SECRET_NAME} at example.net: {violations:?}"
    );
    assert!(
        violations
            .iter()
            .any(|v| v.secret == ECHO_NAME && v.destination == "example.net"),
        "no secret violation for {ECHO_NAME} at example.net: {violations:?}"
    );
    // The bound host was never blocked: its requests were substituted or passed through.
    assert!(
        !violations
            .iter()
            .any(|v| v.destination == "example.org" || v.destination == HOST_ALIAS),
        "a request to the bound host counted as a secret violation: {violations:?}"
    );

    // INV-22: the runtime log holds no secret value.
    assert!(
        !lines
            .iter()
            .any(|l| l.contains(SECRET_VALUE) || l.contains(ECHO_VALUE)),
        "a secret value is in the runtime log"
    );

    // INV-23: destroy is idempotent and leaves no secret residue. Positive control first: the
    // runtime does persist the value in the box's own home, so the scan below would see it. It
    // does so in its file store there only, not in the host's credential store and not in the
    // catalog database.
    let home = box_home(&msb_home().join("mb"), id.as_str());
    let persisted = files_containing(&home, SECRET_VALUE.as_bytes());
    println!("--- files holding the secret value while the box runs: {persisted:?}");
    assert!(
        !persisted.is_empty(),
        "the residue scan has no positive control: the value is not in {}",
        home.display()
    );
    let store = home.join("secrets");
    assert!(
        persisted.iter().all(|file| file.starts_with(&store)),
        "a secret value outside {}: {persisted:?}",
        store.display()
    );
    assert!(
        !files_containing(&home, ECHO_VALUE.as_bytes()).is_empty(),
        "the residue scan has no positive control for the echo value"
    );
    assert!(box_lock(&msb_home().join("mb"), id.as_str()).exists());
    // #24: a setup step never outlives its box. A copy-in that streams without end returns
    // once the host destroys the box (the setup limit relies on it); this destroy is the one
    // that ends it. Before `drop(boxed)`, whose `Drop` destroys the box too.
    std::thread::scope(|scope| {
        let (tx, rx) = std::sync::mpsc::channel();
        let (runtime, id) = (&runtime, &id);
        let copying = scope.spawn(move || {
            let result = runtime.copy_in(id, CopyIn::Workspace, &mut EndlessTar::new());
            let _ = tx.send(());
            result
        });
        std::thread::sleep(Duration::from_secs(3));
        if rx.try_recv().is_ok() {
            panic!(
                "the endless copy-in ended before destroy: {:?}",
                copying.join().unwrap()
            );
        }
        runtime.destroy(id).unwrap();
        rx.recv_timeout(Duration::from_secs(30))
            .expect("copy-in did not return after the box was destroyed");
        assert!(copying.join().unwrap().is_err());
    });
    drop(boxed);
    assert!(runtime.runtime_log(&id).is_err(), "the box's log survived");
    assert!(!home.exists(), "the box's runtime home survived destroy");
    // Every file under the microsandbox home, the catalog's WAL and SHM files included.
    let residue = files_containing(&msb_home(), SECRET_VALUE.as_bytes());
    assert!(
        residue.is_empty(),
        "secret value on disk after destroy: {residue:?}"
    );
    let residue = files_containing(&msb_home(), ECHO_VALUE.as_bytes());
    assert!(
        residue.is_empty(),
        "echo secret value on disk after destroy: {residue:?}"
    );
    assert!(
        !box_lock(&msb_home().join("mb"), id.as_str()).exists(),
        "the box home's lock file survived destroy"
    );

    assert_eq!(snapshot(&worktree_path), host_before);
    // Destroy did not follow the guest's link out of /.msb.
    assert_eq!(
        std::fs::read_to_string(escape_canary.join("canary")).unwrap(),
        "host canary\n",
        "destroy followed a guest-planted link to a host path"
    );
    let _ = std::fs::remove_dir_all(&escape_canary);
    workspace.remove().unwrap();
    let _ = std::fs::remove_dir_all(&repo);
}

/// ADR-0012, INV-10: the host service a profile opens is one port on the host's loopback, built
/// by the production path (policy loader, `BoxPlan`, `MicrosandboxRuntime::new`, no `l2`
/// host upstream). The box reaches it as `HOST_ALIAS:<port>`; another port on the host's
/// loopback stays denied; the runtime verifies the upstream against the configured CA only
/// (a leaf from another CA fails); a placeholder sent to it is not substituted. INV-50: which
/// refused connections become a denial event under such a policy, which has no hostname rule.
#[test]
fn the_host_service_is_one_host_port_verified_against_its_own_ca_without_substitution() {
    let _one_box = one_box_at_a_time();
    require_kvm();
    let dir = temp_dir("host-service");
    let echo = echo_server(&dir);
    let (other_port, other_accepted) = tcp_counter();
    let profile = Profile::from_toml(
        "contract-host-service",
        &format!(
            "[host_service]\nport = {}\nupstream_ca = \"file:{}\"\nreason = \"contract test\"\n",
            echo.port,
            echo.ca_cert.display()
        ),
    )
    .unwrap();
    let policy = EffectivePolicy::from_profiles(vec![profile], None).unwrap();
    assert_eq!(policy.host_service().unwrap().port, echo.port);
    assert!(policy.egress_allow().is_empty());
    let runtime = MicrosandboxRuntime::new().unwrap();
    let spec = BoxSpec {
        image: BootImage::Dev(TEST_IMAGE.to_owned()),
        policy,
        // Bound to another host: the host service itself never gets a binding (the loader
        // rejects one), so its placeholder must not be substituted there.
        secrets: vec![SecretBinding {
            name: HOST_SERVICE_SECRET.to_owned(),
            placeholder: HOST_SERVICE_PLACEHOLDER.to_owned(),
            value: SecretValue::new(HOST_SERVICE_VALUE),
            hosts: vec![Hostname::parse("example.org").unwrap()],
            headers: vec![ECHO_HEADER.to_owned()],
        }],
        limits: Limits {
            vcpus: 1,
            memory_mib: 512,
            disk_mib: 1024,
            ..Limits::default()
        },
    };
    let id = runtime.start(&spec).unwrap();
    println!("box {}", id.as_str());
    let boxed = LiveBox {
        runtime: &runtime,
        id: id.clone(),
    };
    // Probes run in /workspace, which copy-in creates: copy in a one-file workspace first.
    runtime
        .copy_in(
            &id,
            CopyIn::Workspace,
            &mut std::io::Cursor::new(one_file_tar()),
        )
        .unwrap();
    let url = format!("https://{HOST_ALIAS}:{}/", echo.port);

    // The box reaches the host service on the configured port, TLS verified against its CA.
    let reached = boxed.probe(&format!("wget -q -T 20 -O - {url}"));
    assert_eq!(reached.exit_code, 0, "the host service is not reachable");
    assert_eq!(reached.stdout, "ok\n");
    assert_eq!(echo.requests().len(), 1, "{:?}", echo.requests());

    // Another port on the host's loopback stays denied, over TLS, plain HTTP and raw TCP.
    for script in [
        format!("wget -q -T 10 -O /dev/null https://{HOST_ALIAS}:{other_port}/"),
        format!("wget -q -T 10 -O /dev/null http://{HOST_ALIAS}:{other_port}/"),
    ] {
        assert_ne!(boxed.probe(&script).exit_code, 0, "{script} succeeded");
    }
    let raw = boxed.probe(&format!(
        "echo microbox-raw-probe | nc -w 5 {HOST_ALIAS} {other_port}; echo done"
    ));
    assert!(raw.stdout.contains("done"), "nc did not run: {raw:?}");
    // Plain HTTP to the service port itself does not get through either: the runtime
    // intercepts TLS there.
    let plain = boxed.probe(&format!(
        "wget -q -T 10 -O /dev/null http://{HOST_ALIAS}:{}/",
        echo.port
    ));
    println!(
        "plain HTTP to the host service port: exit {}",
        plain.exit_code
    );
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(
        other_accepted.load(Ordering::SeqCst),
        0,
        "a connection reached another port on the host's loopback"
    );

    // The host service opens no name: other names still get NXDOMAIN (INV-14).
    assert_ne!(
        boxed.probe("nslookup not-allowed.example.com").exit_code,
        0,
        "a name resolved next to the host service"
    );

    // Nor any address (INV-10).
    for url in [
        "https://1.1.1.1/",
        "http://1.1.1.1/",
        "http://169.254.169.254/",
        "http://1.1.1.1:8080/",
    ] {
        let script = format!("wget -q -T 10 -O /dev/null {url}");
        assert_ne!(boxed.probe(&script).exit_code, 0, "{script} succeeded");
    }

    // No substitution on the host service: the placeholder is blocked there as a secret
    // violation (it is bound to example.org only) and the value never arrives.
    let before = echo.requests().len();
    let sent = request_with_header(
        &boxed,
        &url,
        ECHO_HEADER,
        &format!("${HOST_SERVICE_SECRET}"),
    );
    let requests = echo.requests();
    println!("--- host service requests\n{requests:#?}");
    assert!(
        !requests.iter().any(|r| r.contains(HOST_SERVICE_VALUE)),
        "the secret value was substituted on the host service"
    );
    assert!(
        !sent.stdout.contains(HOST_SERVICE_VALUE) && !sent.stderr.contains(HOST_SERVICE_VALUE),
        "the guest saw the value"
    );
    assert_ne!(
        sent.exit_code, 0,
        "the placeholder reached the host service: microsandbox no longer blocks it there"
    );
    assert_eq!(requests.len(), before, "{requests:?}");
    let violations = runtime.secret_violations(&id).unwrap();
    println!("--- secret violations {violations:?}");
    assert!(
        violations.iter().any(|v| v.secret == HOST_SERVICE_SECRET),
        "no secret violation for the placeholder sent to the host service: {violations:?}"
    );

    // The upstream is verified against the configured CA only: a leaf for the same name from
    // another CA fails and no request reaches the service.
    echo.serve_wrong_leaf();
    let before = echo.requests().len();
    let wrong = boxed.probe(&format!("wget -q -T 20 -O /dev/null {url}"));
    assert_ne!(
        wrong.exit_code, 0,
        "the runtime accepted an upstream certificate from another CA"
    );
    assert_eq!(
        echo.requests().len(),
        before,
        "a request reached the service over an unverified upstream"
    );

    let lines = runtime.runtime_log(&id).unwrap();
    println!("--- policy-related runtime.log lines of the host service box");
    for line in lines.iter().filter(|l| {
        [
            "denied",
            "intercept",
            "violation",
            "upstream",
            "certificate",
        ]
        .iter()
        .any(|k| l.contains(k))
    }) {
        println!("{line}");
    }
    // INV-50: without a hostname rule the runtime reports a denied TLS connection on port 443, but
    // no other one, the attempts at the host's other port above included (docs/limits.md).
    let events = RuntimeLogParser::new().parse_lines(lines.iter().map(String::as_str));
    let to_addresses: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            EgressEvent::Denial(d) => Some((d.destination.as_str(), d.ip?, d.port?)),
            _ => None,
        })
        .collect();
    assert_eq!(
        to_addresses,
        [("1.1.1.1", "1.1.1.1".parse().unwrap(), 443)],
        "denials of connections to an address"
    );
    for address in ["1.1.1.1:80", "169.254.169.254", "1.1.1.1:8080"] {
        assert!(
            !lines
                .iter()
                .any(|l| l.contains(address) && l.contains("denied")),
            "the runtime now logs plain TCP to {address}: update docs/limits.md and the parser"
        );
    }
    assert!(
        !lines.iter().any(|l| l.contains(HOST_SERVICE_VALUE)),
        "a secret value is in the runtime log"
    );

    drop(boxed);
    let residue = files_containing(&msb_home(), HOST_SERVICE_VALUE.as_bytes());
    assert!(
        residue.is_empty(),
        "secret value on disk after destroy: {residue:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
