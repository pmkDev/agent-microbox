//! Requests of the short form on a host that can run boxes, and what it wrote.

use std::io::Write;
use std::sync::{Arc, Mutex};

use microbox::{
    BaseCommit, ClaudeRequest, HostEnv, Keyring, PolicyReview, Screen, SecretProviders,
};

use super::{
    AGENT_ARCHIVE, FakeDownload, FakeVerifier, TempDir, fixture_repo, image_request, kvm_present,
    no_toolchains, test_agent,
};

/// A request for the fixture repository. Its environment has `vars` and nothing else, there is no
/// credential store, and nobody is asked.
pub fn claude_request<'a>(
    dir: &TempDir,
    task: &str,
    vars: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> ClaudeRequest {
    ClaudeRequest {
        task: task.to_owned(),
        repo: fixture_repo(dir),
        events_dir: dir.path().join("events"),
        worktrees_dir: dir.path().join("worktrees"),
        state_dir: dir.path().join("state"),
        kvm: kvm_present(dir),
        secrets: SecretProviders {
            env: HostEnv::from_vars(vars),
            keyring: Keyring::with_program(dir.path().join("no-secret-tool")),
            ..SecretProviders::default()
        },
        image: image_request(Arc::new(FakeVerifier::accepting())),
        toolchains: no_toolchains(),
        agent: test_agent(FakeDownload::of(AGENT_ARCHIVE)),
    }
}

/// Says yes to the project policy that `request` would apply, as a user has done before.
pub fn approve(request: &ClaudeRequest) {
    let head = BaseCommit {
        repo: request.repo.clone(),
        rev: "HEAD".to_owned(),
    };
    let review = PolicyReview::read(&head, &request.state_dir).unwrap();
    review.unwrap().approve().unwrap();
}

/// Keeps what a [`Screen`] writes.
#[derive(Debug, Clone, Default)]
pub struct Written(Arc<Mutex<Vec<u8>>>);

impl Written {
    /// A screen that is a file.
    pub fn plain(&self) -> Arc<Screen> {
        Arc::new(Screen::new(self.clone(), false))
    }

    /// A screen that is a terminal.
    pub fn live(&self) -> Arc<Screen> {
        Arc::new(Screen::new(self.clone(), true))
    }

    pub fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
}

impl Write for Written {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
