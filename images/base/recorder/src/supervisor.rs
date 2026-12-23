//! One recorded run of the agent's command: register, start the audit, start the command, send
//! its records while it runs, and close the recording before the command's exit code is passed
//! on. While this process lives the command is recorded; when it ends early, the box's command
//! has ended too, so the run cannot succeed unrecorded.

use std::collections::{HashSet, VecDeque};
use std::ffi::OsString;
use std::os::unix::process::ExitStatusExt;
use std::process::{Command, ExitStatus};
use std::sync::mpsc::{Receiver, SyncSender, TryRecvError, channel, sync_channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::agent::{AgentError, AgentGroup, confine};
use crate::kernel::{Audit, KernelError, Message};
use crate::procfs;
use crate::recording::{Record, Recording};
use crate::service::{Endpoint, HostService, ServiceError};

/// How long records wait to be sent together, and how many at most.
const FLUSH_AFTER: Duration = Duration::from_millis(100);
const FLUSH_AT: usize = 512;
/// Batches that wait for the host service. When they are full, reading pauses; the kernel's
/// queue fills, and then the kernel makes the box's processes wait.
const QUEUE: usize = 64;
/// Time between two barriers. Much less than the kernel needs to give out every pid once.
const BARRIER_EVERY: Duration = Duration::from_millis(100);
/// Every how many barriers the kernel is asked for its own count of losses.
const ASK_EVERY: u64 = 10;
/// How long the kernel's queue may deliver nothing while a barrier is in it.
const BARRIER_PATIENCE: Duration = Duration::from_secs(10);

#[derive(Debug, thiserror::Error)]
pub enum RecorderError {
    #[error(transparent)]
    Agent(#[from] AgentError),
    #[error("{0} processes of the agent did not end")]
    LeftRunning(u64),
    #[error(transparent)]
    Kernel(#[from] KernelError),
    #[error(transparent)]
    Service(#[from] ServiceError),
    #[error("cannot start {}: {why}", program.display())]
    Command {
        program: OsString,
        why: std::io::Error,
    },
    #[error("cannot list the box's processes: {0}")]
    Processes(std::io::Error),
    #[error("the kernel's audit queue delivers nothing")]
    Deaf,
    #[error("the sending thread ended unexpectedly")]
    Sender,
}

/// Runs `command` recorded and returns its exit code (128 + n after signal n). An error means
/// that the recording is not complete; the command and its processes are ended then, as far as
/// they can be.
pub fn supervise(endpoint: &Endpoint, command: &[OsString]) -> Result<u8, RecorderError> {
    let service = HostService::register(endpoint)?;
    let pids_until_reuse = confine()?;
    let agent = AgentGroup::create()?;
    let mut audit = Audit::start()?;
    let mut recording = Recording::new(pids_until_reuse);
    first_barrier(&mut audit, &mut recording)?;
    let (pid, status) = agent.start_inside(|| watch(command))??;
    recording.begin(pid);
    // Started first: the agent must not inherit this. A recorder killed for memory would end
    // the run, not hide anything, so failing here is no reason to stop.
    let _ = std::fs::write("/proc/self/oom_score_adj", "-1000");
    let (batches, sender) = send_in_background(service);
    let mut session = Session {
        audit,
        recording,
        pending: Vec::new(),
        flushed: Instant::now(),
        batches,
        agent,
        barriers: VecDeque::new(),
        sent: 0,
        heard: Instant::now(),
    };
    let result = session.run(&status);
    if result.is_err() {
        // Before waiting for the sender: nothing goes on unrecorded.
        let _ = session.agent.end();
    }
    drop(session);
    // Why the sender gave up says more than that it did.
    sender.join().map_err(|_| RecorderError::Sender)??;
    result.map(exit_code)
}

/// Proves before the command starts that the kernel's queue reaches this process, and fixes the
/// number from which on no event may be missing. What the kernel queued before belongs to no
/// run.
fn first_barrier(audit: &mut Audit, recording: &mut Recording) -> Result<(), RecorderError> {
    audit.send_barrier(0)?;
    let deadline = Instant::now() + BARRIER_PATIENCE;
    while Instant::now() < deadline {
        if let Some(Message::Barrier { number: 0, text }) = audit.next()? {
            recording.barrier(now_ms(), &text, HashSet::new(), 0);
            return Ok(());
        }
    }
    Err(RecorderError::Deaf)
}

fn exit_code(status: ExitStatus) -> u8 {
    status
        .code()
        .or_else(|| status.signal().map(|s| 128 + s))
        .and_then(|code| u8::try_from(code).ok())
        .unwrap_or(1)
}

/// Starts `command` and returns its pid; the receiver gets its exit status.
fn watch(command: &[OsString]) -> Result<(u32, Receiver<ExitStatus>), RecorderError> {
    let program = command.first().cloned().unwrap_or_default();
    let mut child = Command::new(&program)
        .args(command.iter().skip(1))
        .spawn()
        .map_err(|why| RecorderError::Command { program, why })?;
    let pid = child.id();
    let (ended, status) = channel();
    std::thread::spawn(move || {
        if let Ok(status) = child.wait() {
            let _ = ended.send(status);
        }
    });
    Ok((pid, status))
}

type Sender = JoinHandle<Result<(), ServiceError>>;

fn send_in_background(mut service: HostService) -> (SyncSender<Vec<Record>>, Sender) {
    let (batches, queue) = sync_channel::<Vec<Record>>(QUEUE);
    let thread = std::thread::spawn(move || {
        for batch in queue {
            service.send(&batch)?;
        }
        Ok(())
    });
    (batches, thread)
}

struct Session {
    audit: Audit,
    recording: Recording,
    pending: Vec<Record>,
    flushed: Instant,
    batches: SyncSender<Vec<Record>>,
    agent: AgentGroup,
    /// The barriers in the kernel's queue, and who was alive just before each was put there.
    barriers: VecDeque<(u64, HashSet<u32>)>,
    /// The number of the last barrier.
    sent: u64,
    /// When the kernel's queue last delivered something.
    heard: Instant,
}

impl Session {
    /// Records until the command ended and everything it caused was read.
    fn run(&mut self, command: &Receiver<ExitStatus>) -> Result<ExitStatus, RecorderError> {
        let mut last = Instant::now();
        let status = loop {
            self.read()?;
            if last.elapsed() >= BARRIER_EVERY {
                last = Instant::now();
                self.send_barrier()?;
            }
            match command.try_recv() {
                Ok(status) => break status,
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => return Err(RecorderError::Sender),
            }
        };
        // Nothing of the agent may go on unrecorded once this process is gone.
        let left_running = self.agent.end()?;
        // Nobody is left who could cause or hold up a report: all are in front of these barriers.
        // Three, because the last one judges only who was known two barriers before.
        for _ in 0..3 {
            self.send_barrier()?;
        }
        while !self.barriers.is_empty() {
            self.read()?;
        }
        let counted = u64::from(self.audit.new_losses()?);
        self.pending
            .extend(self.recording.finish(now_ms(), counted));
        self.pending
            .push(self.recording.end(now_ms(), left_running));
        self.flush()?;
        if left_running > 0 {
            return Err(RecorderError::LeftRunning(left_running));
        }
        Ok(status)
    }

    fn send_barrier(&mut self) -> Result<(), RecorderError> {
        // In this order: who began before the last barrier and is not alive now did everything
        // before this one.
        let alive = procfs::running().map_err(RecorderError::Processes)?;
        self.sent += 1;
        self.audit.send_barrier(self.sent)?;
        if self.barriers.is_empty() {
            self.heard = Instant::now();
        }
        self.barriers.push_back((self.sent, alive));
        Ok(())
    }

    /// Takes one message, or waits a moment for it, and sends what is due.
    fn read(&mut self) -> Result<(), RecorderError> {
        let message = self.audit.next()?;
        if message.is_some() {
            self.heard = Instant::now();
        }
        match message {
            Some(Message::Record { kind, text }) => {
                self.pending.extend(self.recording.feed(kind, &text));
            }
            Some(Message::Barrier { number, text }) => {
                // An earlier one that did not arrive leaves a gap in the kernel's numbers.
                while self.barriers.front().is_some_and(|b| b.0 < number) {
                    self.barriers.pop_front();
                }
                if let Some((_, alive)) = self.barriers.pop_front() {
                    let counted = if number.is_multiple_of(ASK_EVERY) {
                        u64::from(self.audit.new_losses()?)
                    } else {
                        0
                    };
                    self.pending
                        .extend(self.recording.barrier(now_ms(), &text, alive, counted));
                }
            }
            None if !self.barriers.is_empty() && self.heard.elapsed() >= BARRIER_PATIENCE => {
                // The queue lost them all, and maybe more.
                self.barriers.clear();
                self.pending.push(self.recording.lost(now_ms(), 1));
            }
            None => {}
        }
        if self.pending.len() >= FLUSH_AT || self.flushed.elapsed() >= FLUSH_AFTER {
            self.flush()?;
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<(), RecorderError> {
        self.flushed = Instant::now();
        if self.pending.is_empty() {
            return Ok(());
        }
        // Fails only when the sending thread gave up; joining it tells why.
        self.batches
            .send(std::mem::take(&mut self.pending))
            .map_err(|_| RecorderError::Sender)
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}
