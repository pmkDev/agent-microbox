//! An image registry on the host's loopback (plain HTTP) that breaks off downloads. It hands
//! out the published image it is asked for, which it fetches from GHCR with `curl`; the large
//! blobs (the layers) are the ones it breaks off.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// A blob of at least this size is a layer and not the image's config.
const LAYER: usize = 100 * 1024;

/// Where the image comes from.
const UPSTREAM: &str = "ghcr.io";

pub struct Registry {
    port: u16,
    repository: String,
    digest: String,
    state: Arc<State>,
}

struct State {
    token: String,
    /// How many more layer downloads break off.
    left_to_break: Mutex<usize>,
    /// The layer downloads that broke off, by path.
    broken: Mutex<Vec<String>>,
    fetched: Mutex<HashMap<String, Arc<Answer>>>,
}

struct Answer {
    content_type: String,
    body: Vec<u8>,
}

impl Registry {
    /// Serves `image` (`ghcr.io/<repository>@<digest>`) and breaks off the first `breaks`
    /// downloads of a layer in the middle.
    pub fn start(image: &str, breaks: usize) -> Self {
        let (name, digest) = image.split_once('@').unwrap();
        let repository = name.strip_prefix(&format!("{UPSTREAM}/")).unwrap();
        let answer = curl(&[&format!(
            "https://{UPSTREAM}/token?scope=repository:{repository}:pull"
        )]);
        let answer: serde_json::Value = serde_json::from_slice(&answer).unwrap();
        let state = Arc::new(State {
            token: answer["token"].as_str().unwrap().to_owned(),
            left_to_break: Mutex::new(breaks),
            broken: Mutex::default(),
            fetched: Mutex::default(),
        });
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let shared = Arc::clone(&state);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let state = Arc::clone(&shared);
                std::thread::spawn(move || state.serve(stream));
            }
        });
        Self {
            port,
            repository: repository.to_owned(),
            digest: digest.to_owned(),
            state,
        }
    }

    /// The image as this registry offers it.
    pub fn image(&self) -> String {
        format!(
            "127.0.0.1:{}/{}@{}",
            self.port, self.repository, self.digest
        )
    }

    /// The layer downloads that broke off so far.
    pub fn broken(&self) -> Vec<String> {
        self.state.broken.lock().unwrap().clone()
    }

    /// Writes a microsandbox configuration into `dir` that allows plain HTTP to this registry
    /// and has an image cache of its own, so that the image is always downloaded. For
    /// `MSB_CONFIG_PATH`.
    pub fn runtime_config(&self, dir: &Path) -> PathBuf {
        let path = dir.join("microsandbox.json");
        let host = format!("127.0.0.1:{}", self.port);
        let config = serde_json::json!({
            "registries": { "hosts": { host: { "insecure": true } } },
            "paths": { "cache": dir.join("image-cache") },
        });
        std::fs::write(&path, config.to_string()).unwrap();
        path
    }
}

impl State {
    /// Answers one request and closes the connection.
    fn serve(&self, mut stream: TcpStream) {
        let _ = stream.set_read_timeout(Some(Duration::from_secs(20)));
        let mut head = Vec::new();
        let mut buf = [0u8; 4096];
        while !head.windows(4).any(|w| w == b"\r\n\r\n") {
            match stream.read(&mut buf) {
                Ok(0) | Err(_) => return,
                Ok(n) => head.extend_from_slice(&buf[..n]),
            }
        }
        let head = String::from_utf8_lossy(&head).into_owned();
        let path = head.split(' ').nth(1).unwrap_or_default().to_owned();
        if !path.contains("/manifests/") && !path.contains("/blobs/") {
            // `/v2/`: no login needed.
            let _ = stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            return;
        }
        let answer = self.fetch(&path);
        let mut body = &answer.body[..];
        if path.contains("/blobs/") && body.len() >= LAYER {
            let mut left = self.left_to_break.lock().unwrap();
            if *left > 0 {
                *left -= 1;
                body = &body[..body.len() / 2];
                self.broken.lock().unwrap().push(path.clone());
            }
        }
        // The whole length also when only a part of the body follows.
        let _ = write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            answer.content_type,
            answer.body.len()
        );
        let _ = stream.write_all(body);
    }

    /// `path` from the upstream registry, once.
    fn fetch(&self, path: &str) -> Arc<Answer> {
        if let Some(answer) = self.fetched.lock().unwrap().get(path) {
            return Arc::clone(answer);
        }
        let mut output = curl(&[
            "--header",
            &format!("Authorization: Bearer {}", self.token),
            "--header",
            "Accept: application/vnd.oci.image.index.v1+json",
            "--header",
            "Accept: application/vnd.oci.image.manifest.v1+json",
            "--write-out",
            "\n%{content_type}",
            &format!("https://{UPSTREAM}{path}"),
        ]);
        let end = output.iter().rposition(|&b| b == b'\n').unwrap();
        let content_type = String::from_utf8(output[end + 1..].to_vec()).unwrap();
        output.truncate(end);
        let answer = Arc::new(Answer {
            content_type,
            body: output,
        });
        self.fetched
            .lock()
            .unwrap()
            .insert(path.to_owned(), Arc::clone(&answer));
        answer
    }
}

fn curl(args: &[&str]) -> Vec<u8> {
    let output = Command::new("curl")
        .args(["--fail", "--silent", "--show-error", "--location"])
        .args(["--retry", "3"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "curl: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}
