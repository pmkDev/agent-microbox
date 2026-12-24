//! A complete recorded run (INV-60), for the L2 tests of `run()` and of the `microbox` binary:
//! the task, what it starts, and a stand-in for AMP's forwarder, the host service of the
//! built-in `amp-forwarder` profile.
//!
//! A run takes only built-in profiles, so the stand-in has to be where that profile looks for
//! the forwarder: on its port, with its CA certificate at its path. That path belongs to root,
//! so this needs `sudo` without a password, as on a GitHub-hosted runner.

#[allow(dead_code)]
#[path = "../../../../images/base/recorder/tests/support/receiver.rs"]
mod receiver;
#[path = "../../../../images/base/recorder/tests/support/tree.rs"]
mod tree;

use std::path::Path;
use std::process::Command;

use receiver::Receiver;

pub const PROFILE: &str = "amp-forwarder";
/// `port` and `upstream_ca` of `profiles/amp-forwarder.toml`.
const PORT: u16 = 8443;
const CA: &str = "/var/run/amp/forwarder/ca.pem";

/// The task, and the script it runs, to be committed in the run's repository.
pub const TASK: &str = "sh build.sh";
pub const SCRIPT: (&str, &str) = (
    "build.sh",
    r#"/bin/true
( /bin/echo "two words" )
sh -c '/bin/false; exit 3'
perl -e 'exec "/bin/echo", "from perl"'
echo built > built.txt
"#,
);
/// Every program [`TASK`] starts, in the form of [`tree::tree`].
const STARTS: [&str; 9] = [
    // The entrypoint's own step from root to the agent user, then the task.
    "0 -> setpriv []",
    "setpriv => /bin/sh -c sh build.sh [{\"code\":0}]",
    "/bin/sh -c sh build.sh -> sh build.sh [{\"code\":0}]",
    "sh build.sh -> /bin/true [{\"code\":0}]",
    "sh build.sh -> /bin/echo two words [{\"code\":0}]",
    "sh build.sh -> sh -c /bin/false; exit 3 [{\"code\":3}]",
    "sh -c /bin/false; exit 3 -> /bin/false [{\"code\":1}]",
    "sh build.sh -> perl -e exec \"/bin/echo\", \"from perl\" []",
    "perl -e exec \"/bin/echo\", \"from perl\" => /bin/echo from perl [{\"code\":0}]",
];

/// Listens where the profile expects the forwarder. One per test process: the port stays taken
/// until the process ends. Dropping it removes the CA certificate.
pub struct Forwarder {
    receiver: Receiver,
}

impl Forwarder {
    /// `dir` is a directory of the test.
    pub fn start(dir: &Path) -> Self {
        assert!(
            !Path::new(CA).exists(),
            "{CA} exists: a real forwarder, or left behind by a killed test; remove it first"
        );
        let receiver = Receiver::start_on(dir, PORT);
        let ca = receiver.ca.to_str().unwrap();
        assert!(
            sudo(&["install", "-D", "-m", "0644", ca, CA]),
            "cannot write {CA}: this test needs sudo without a password"
        );
        Self { receiver }
    }

    /// The recording of [`TASK`] is complete (docs/process-recorder.md) and holds exactly the
    /// programs the task started, directly or through its script.
    pub fn assert_recorded_the_task(&self) {
        let records = self.receiver.records();
        let tree = tree::tree(&records);
        println!("recorded: {tree:#?}");
        assert_eq!(tree, STARTS.map(str::to_owned).into());

        let seqs: Vec<u64> = records.iter().map(|r| r["seq"].as_u64().unwrap()).collect();
        assert_eq!(seqs, (1..=seqs.len() as u64).collect::<Vec<_>>());
        let end = records.last().unwrap();
        assert_eq!(end["type"], "end", "{end}");
        assert_eq!(end["starts"], STARTS.len(), "{end}");
        assert_eq!((&end["lost"], &end["left_running"]), (&0.into(), &0.into()));
        self.receiver.with(|s| {
            assert_eq!(s.registrations.len(), 1);
            assert!(s.refused.is_empty(), "{:?}", s.refused);
        });
    }
}

impl Drop for Forwarder {
    fn drop(&mut self) {
        sudo(&["rm", "-f", CA]);
    }
}

fn sudo(command: &[&str]) -> bool {
    let status = Command::new("sudo").arg("-n").args(command).status();
    status.is_ok_and(|s| s.success())
}
