//! The sending side of the protocol (`docs/process-recorder.md`): HTTP/1.1 over TLS to the
//! box's host service, one connection, kept open.

use std::fmt;
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName};
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};
use serde::{Deserialize, Serialize};

use crate::recording::Record;

/// The host service's name inside a box, also the name in its certificate (ADR-0012).
pub const HOST_SERVICE: &str = "host.microsandbox.internal";

const PROTOCOL: u32 = 1;
const REGISTER: &str = "/process-recorder/v1/register";
const RECORDS: &str = "/process-recorder/v1/records";

/// How long one connection attempt, read or write may take.
const IO_TIMEOUT: Duration = Duration::from_secs(10);
const RETRY_PAUSE: Duration = Duration::from_millis(200);
/// How large a request gets before the next record goes into another one. A single record is
/// below 1 MiB, so no request reaches the 16 MiB the protocol asks receivers to accept.
const MAX_REQUEST: usize = 8 * 1024 * 1024;
/// The largest response the recorder reads.
const MAX_RESPONSE: usize = 64 * 1024;

/// Where the host service is and what it is verified against.
#[derive(Debug, Clone)]
pub struct Endpoint {
    /// `<host>:<port>` to connect to.
    pub address: String,
    /// PEM file with the CA that signed the certificate for [`HOST_SERVICE`].
    pub ca: PathBuf,
    /// How long a request is retried before it counts as failed.
    pub patience: Duration,
}

#[derive(Debug, thiserror::Error)]
pub enum ServiceError {
    #[error("cannot read the CA certificate {}: {why}", path.display())]
    Ca { path: PathBuf, why: String },
    #[error("cannot reach the host service at {address}: {why}")]
    Unreachable { address: String, why: String },
    #[error("the host service answered {path} with {status}")]
    Refused { path: &'static str, status: u16 },
    #[error("the host service's answer to the registration holds no usable key")]
    NoKey,
}

/// The run's key. `Debug` never shows it; it lives in this process's memory only.
struct Key(String);

impl fmt::Debug for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Key(..)")
    }
}

#[derive(Debug)]
struct Client {
    endpoint: Endpoint,
    tls: Arc<ClientConfig>,
    connection: Option<StreamOwned<ClientConnection, TcpStream>>,
}

/// A host service this recorder is registered with.
#[derive(Debug)]
pub struct HostService {
    client: Client,
    key: Key,
}

#[derive(Serialize)]
struct Registration {
    protocol: u32,
}

#[derive(Deserialize)]
struct Registered {
    key: String,
}

impl HostService {
    /// Registers and takes the run's key.
    pub fn register(endpoint: &Endpoint) -> Result<Self, ServiceError> {
        let mut client = Client::new(endpoint)?;
        let body = json(&Registration { protocol: PROTOCOL });
        let answer = client.post(REGISTER, None, &body)?;
        let key = serde_json::from_slice::<Registered>(&answer)
            .map_err(|_| ServiceError::NoKey)?
            .key;
        // It goes into a header line.
        if !(16..=512).contains(&key.len()) || !key.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(ServiceError::NoKey);
        }
        Ok(Self {
            client,
            key: Key(key),
        })
    }

    /// Delivers `records`, in one or several requests and as many attempts as the endpoint's patience allows. An attempt
    /// whose answer got lost is repeated, so the service may see records twice.
    pub fn send(&mut self, records: &[Record]) -> Result<(), ServiceError> {
        let mut records = records.iter().map(json);
        while let Some(first) = records.next() {
            let mut body = b"{\"records\":[".to_vec();
            body.extend(first);
            while body.len() < MAX_REQUEST
                && let Some(record) = records.next()
            {
                body.push(b',');
                body.extend(record);
            }
            body.extend(b"]}");
            self.client.post(RECORDS, Some(&self.key), &body)?;
        }
        Ok(())
    }
}

/// These types always serialize: no map with foreign keys, no failing `Serialize`.
#[allow(clippy::expect_used)]
fn json(value: &impl Serialize) -> Vec<u8> {
    serde_json::to_vec(value).expect("protocol types serialize")
}

impl Client {
    fn new(endpoint: &Endpoint) -> Result<Self, ServiceError> {
        let fail = |why: String| ServiceError::Ca {
            path: endpoint.ca.clone(),
            why,
        };
        let mut roots = RootCertStore::empty();
        for cert in CertificateDer::pem_file_iter(&endpoint.ca).map_err(|e| fail(e.to_string()))? {
            roots
                .add(cert.map_err(|e| fail(e.to_string()))?)
                .map_err(|e| fail(e.to_string()))?;
        }
        if roots.is_empty() {
            return Err(fail("it holds no certificate".to_owned()));
        }
        // rustls 0.23.48 deprecates its ring provider because ring has no post-quantum key exchange.
        // This connection ends on the box's own host, and the other provider, aws-lc-rs, would add
        // a large C library to what runs in every box.
        #[allow(deprecated)]
        let provider = rustls::crypto::ring::default_provider();
        let tls = ClientConfig::builder_with_provider(Arc::new(provider))
            .with_safe_default_protocol_versions()
            .map_err(|e| fail(e.to_string()))?
            .with_root_certificates(roots)
            .with_no_client_auth();
        Ok(Self {
            endpoint: endpoint.clone(),
            tls: Arc::new(tls),
            connection: None,
        })
    }

    /// The body of a 2xx answer. Connection failures and 5xx are retried while the patience
    /// lasts; any other status is final.
    fn post(
        &mut self,
        path: &'static str,
        key: Option<&Key>,
        body: &[u8],
    ) -> Result<Vec<u8>, ServiceError> {
        let deadline = Instant::now() + self.endpoint.patience;
        loop {
            let error = match self.attempt(path, key, body) {
                Ok((status, answer)) if (200..300).contains(&status) => return Ok(answer),
                Ok((status, _)) if status < 500 => {
                    return Err(ServiceError::Refused { path, status });
                }
                Ok((status, _)) => ServiceError::Refused { path, status },
                Err(e) => ServiceError::Unreachable {
                    address: self.endpoint.address.clone(),
                    why: e.to_string(),
                },
            };
            self.connection = None;
            if Instant::now() + RETRY_PAUSE >= deadline {
                return Err(error);
            }
            std::thread::sleep(RETRY_PAUSE);
        }
    }

    fn attempt(
        &mut self,
        path: &str,
        key: Option<&Key>,
        body: &[u8],
    ) -> std::io::Result<(u16, Vec<u8>)> {
        let mut connection = match self.connection.take() {
            Some(connection) => connection,
            None => self.connect()?,
        };
        let mut request = format!(
            "POST {path} HTTP/1.1\r\nHost: {HOST_SERVICE}\r\n\
             Content-Type: application/json\r\nContent-Length: {}\r\n",
            body.len()
        );
        if let Some(Key(key)) = key {
            request.push_str(&format!("Authorization: Bearer {key}\r\n"));
        }
        request.push_str("\r\n");
        let mut request = request.into_bytes();
        request.extend_from_slice(body);
        connection.write_all(&request)?;
        connection.flush()?;
        let answer = read_answer(&mut connection)?;
        self.connection = Some(connection);
        Ok(answer)
    }

    fn connect(&self) -> std::io::Result<StreamOwned<ClientConnection, TcpStream>> {
        let mut last = std::io::Error::other("the name has no address");
        for address in self.endpoint.address.to_socket_addrs()? {
            match TcpStream::connect_timeout(&address, IO_TIMEOUT) {
                Ok(stream) => {
                    stream.set_read_timeout(Some(IO_TIMEOUT))?;
                    stream.set_write_timeout(Some(IO_TIMEOUT))?;
                    stream.set_nodelay(true)?;
                    let name = ServerName::try_from(HOST_SERVICE).map_err(std::io::Error::other)?;
                    let connection = ClientConnection::new(Arc::clone(&self.tls), name)
                        .map_err(std::io::Error::other)?;
                    return Ok(StreamOwned::new(connection, stream));
                }
                Err(e) => last = e,
            }
        }
        Err(last)
    }
}

/// Reads one response: status and body. The protocol requires `Content-Length` for a body.
fn read_answer(from: &mut impl Read) -> std::io::Result<(u16, Vec<u8>)> {
    let bad = |why: &str| std::io::Error::new(std::io::ErrorKind::InvalidData, why.to_owned());
    let mut bytes = Vec::new();
    let mut chunk = [0; 4096];
    loop {
        if let Some(end) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = std::str::from_utf8(&bytes[..end]).map_err(|_| bad("unreadable answer"))?;
            let mut lines = head.split("\r\n");
            let status = lines
                .next()
                .and_then(|l| l.strip_prefix("HTTP/1.1 "))
                .and_then(|l| l.get(..3))
                .and_then(|s| s.parse().ok())
                .ok_or_else(|| bad("not an HTTP/1.1 answer"))?;
            let mut length = 0;
            for (name, value) in lines.filter_map(|l| l.split_once(':')) {
                if name.eq_ignore_ascii_case("transfer-encoding") {
                    return Err(bad("an answer needs Content-Length"));
                }
                if name.eq_ignore_ascii_case("content-length") {
                    length = value
                        .trim()
                        .parse()
                        .map_err(|_| bad("bad Content-Length"))?;
                }
            }
            if length > MAX_RESPONSE {
                return Err(bad("the answer is too large"));
            }
            let body = end + 4;
            while bytes.len() < body + length {
                match from.read(&mut chunk)? {
                    0 => return Err(std::io::ErrorKind::UnexpectedEof.into()),
                    n => bytes.extend_from_slice(&chunk[..n]),
                }
            }
            bytes.truncate(body + length);
            return Ok((status, bytes.split_off(body)));
        }
        if bytes.len() > MAX_RESPONSE {
            return Err(bad("the answer is too large"));
        }
        match from.read(&mut chunk)? {
            0 => return Err(std::io::ErrorKind::UnexpectedEof.into()),
            n => bytes.extend_from_slice(&chunk[..n]),
        }
    }
}
