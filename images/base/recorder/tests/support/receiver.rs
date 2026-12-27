//! A stand-in for the receiving side of `docs/process-recorder.md`: a TLS server on the
//! loopback with its own test CA. Shared by the recorder's L1 tests and the L2 tests of the
//! microsandbox adapter (`contract`), of `run()` (`run_l2`) and of the CLI (`binary_l2`).

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

/// The key the stand-in hands out. A dummy: it protects nothing.
pub const KEY: &str = "dummy-secret-0000-process-recorder";
const NAME: &str = "host.microsandbox.internal";

/// What the receiver was told and how it is to misbehave.
#[derive(Default)]
pub struct State {
    /// Every register request's body, refused ones included.
    pub registrations: Vec<Value>,
    /// The accepted records by `seq`.
    pub records: BTreeMap<u64, Value>,
    /// The size of the largest request body.
    pub largest: usize,
    /// Requests refused with 401 or 409, as `<path> <status>`.
    pub refused: Vec<String>,
    /// Answers every request with this status instead.
    pub always: Option<u16>,
    /// Closes the connection after storing this many more batches, without an answer.
    pub drop_answers: u32,
    /// Hands out this key instead of [`KEY`].
    pub key: Option<String>,
}

pub struct Receiver {
    pub port: u16,
    pub ca: PathBuf,
    state: Arc<Mutex<State>>,
}

impl Receiver {
    /// Starts a receiver on a free port; its CA certificate goes to `dir`.
    pub fn start(dir: &Path) -> Self {
        Self::start_on(dir, 0)
    }

    /// Starts a receiver on `port` (0: a free one); its CA certificate goes to `dir`.
    pub fn start_on(dir: &Path, port: u16) -> Self {
        use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair};
        let ca_key = KeyPair::generate().unwrap();
        let mut ca_params = CertificateParams::new(Vec::<String>::new()).unwrap();
        ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let ca_cert = ca_params.self_signed(&ca_key).unwrap();
        let issuer = Issuer::new(ca_params, ca_key);
        let key = KeyPair::generate().unwrap();
        let leaf = CertificateParams::new(vec![NAME.to_owned()])
            .unwrap()
            .signed_by(&key, &issuer)
            .unwrap();
        // The recorder's own provider; why ring stays: `Client::new` in src/service.rs.
        #[allow(deprecated)]
        let provider = rustls::crypto::ring::default_provider();
        let config = rustls::ServerConfig::builder_with_provider(Arc::new(provider))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![leaf.der().clone()],
                rustls::pki_types::PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
            )
            .unwrap();
        let ca = dir.join("receiver-ca.pem");
        std::fs::write(&ca, ca_cert.pem()).unwrap();

        let listener = TcpListener::bind(("127.0.0.1", port)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let state = Arc::new(Mutex::new(State::default()));
        let (shared, config) = (Arc::clone(&state), Arc::new(config));
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (state, config) = (Arc::clone(&shared), Arc::clone(&config));
                std::thread::spawn(move || serve(stream, config, &state));
            }
        });
        Self { port, ca, state }
    }

    /// Looks at the state or changes it.
    pub fn with<T>(&self, f: impl FnOnce(&mut State) -> T) -> T {
        f(&mut self.state.lock().unwrap())
    }

    /// The accepted records in order.
    pub fn records(&self) -> Vec<Value> {
        self.with(|s| s.records.values().cloned().collect())
    }
}

/// Serves the requests of one connection until the client closes it.
fn serve(stream: TcpStream, config: Arc<rustls::ServerConfig>, state: &Mutex<State>) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(60)));
    let connection = rustls::ServerConnection::new(config).unwrap();
    let mut tls = rustls::StreamOwned::new(connection, stream);
    let mut buffer = Vec::new();
    while let Some((head, body)) = request(&mut tls, &mut buffer) {
        let Some((status, answer)) = answer(&head, &body, state) else {
            return;
        };
        let text = if answer.is_null() {
            String::new()
        } else {
            answer.to_string()
        };
        let response = format!(
            "HTTP/1.1 {status} X\r\nContent-Length: {}\r\n\r\n{text}",
            text.len()
        );
        if tls.write_all(response.as_bytes()).is_err() || tls.flush().is_err() {
            return;
        }
    }
}

fn request(tls: &mut impl Read, buffer: &mut Vec<u8>) -> Option<(String, Vec<u8>)> {
    loop {
        if let Some(end) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buffer[..end]).into_owned();
            let length: usize = header(&head, "content-length")
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
            if buffer.len() >= end + 4 + length {
                let body = buffer[end + 4..end + 4 + length].to_vec();
                buffer.drain(..end + 4 + length);
                return Some((head, body));
            }
        }
        let mut chunk = [0; 16 * 1024];
        match tls.read(&mut chunk) {
            Ok(n) if n > 0 => buffer.extend_from_slice(&chunk[..n]),
            _ => return None,
        }
    }
}

fn header(head: &str, name: &str) -> Option<String> {
    head.lines().skip(1).find_map(|line| {
        let (field, value) = line.split_once(':')?;
        field
            .eq_ignore_ascii_case(name)
            .then(|| value.trim().to_owned())
    })
}

/// The status and JSON answer to one request; `None` closes the connection.
fn answer(head: &str, body: &[u8], state: &Mutex<State>) -> Option<(u16, Value)> {
    let mut state = state.lock().unwrap();
    let path = head.split(' ').nth(1).unwrap_or("").to_owned();
    if let Some(status) = state.always {
        return Some((status, Value::Null));
    }
    state.largest = state.largest.max(body.len());
    let body: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let key = state.key.clone().unwrap_or_else(|| KEY.to_owned());
    match path.as_str() {
        "/process-recorder/v1/register" => {
            state.registrations.push(body);
            if state.registrations.len() > 1 {
                state.refused.push(format!("{path} 409"));
                return Some((409, Value::Null));
            }
            Some((201, json!({ "key": key })))
        }
        "/process-recorder/v1/records" => {
            if header(head, "authorization") != Some(format!("Bearer {key}")) {
                state.refused.push(format!("{path} 401"));
                return Some((401, Value::Null));
            }
            for record in body["records"].as_array().unwrap() {
                let seq = record["seq"].as_u64().unwrap();
                state.records.entry(seq).or_insert_with(|| record.clone());
            }
            if state.drop_answers > 0 {
                state.drop_answers -= 1;
                return None;
            }
            Some((204, Value::Null))
        }
        _ => Some((404, Value::Null)),
    }
}
