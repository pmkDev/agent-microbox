//! The audit netlink socket of the box's kernel: this process as its audit daemon, the rules
//! that say what is reported, and the queue the records come from.
//!
//! The messages are built and read as bytes in the layout of `include/uapi/linux/audit.h`;
//! `rustix` offers the socket calls as safe functions.

use std::os::fd::OwnedFd;
use std::time::{Duration, Instant};

use rustix::io::Errno;
use rustix::net::{
    AddressFamily, RecvFlags, SendFlags, SocketFlags, SocketType, bind, netlink, recv, send,
    socket_with, sockopt,
};

use crate::audit::TABLES;

const NLMSG_ERROR: u16 = 2;
const NLM_F_REQUEST: u16 = 1;
const NLM_F_ACK: u16 = 4;
const HEADER: usize = 16;

const AUDIT_GET: u16 = 1000;
const AUDIT_SET: u16 = 1001;
const AUDIT_ADD_RULE: u16 = 1011;
/// The first message type that is a record, not an answer.
const FIRST_RECORD: u16 = 1100;
/// A message from user space with free text (`AUDIT_TRUSTED_APP`); only `CAP_AUDIT_WRITE` may
/// write one, so the agent cannot forge a barrier.
const BARRIER: u16 = 1121;

const STATUS_ENABLED: u32 = 1;
const STATUS_PID: u32 = 4;
const STATUS_BACKLOG_LIMIT: u32 = 0x10;
/// `audit_enabled`: rules can no longer be changed, by nobody, until the kernel restarts.
const LOCKED: u32 = 2;
/// Records the kernel queues before it makes the processes that cause them wait.
const BACKLOG: u32 = 16 * 1024;
const RECEIVE_BUFFER: usize = 32 * 1024 * 1024;

const ANSWER_PATIENCE: Duration = Duration::from_secs(5);

const LIST_EXIT: u32 = 4;
const LIST_EXCLUDE: u32 = 5;
const NEVER: u32 = 0;
const ALWAYS: u32 = 2;
const FIELD_ARCH: u32 = 11;
const FIELD_MSGTYPE: u32 = 12;
const FIELD_SUCCESS: u32 = 104;
const FIELD_ARG0: u32 = 200;
const EQUAL: u32 = 0x4000_0000;
const ANY_BIT: u32 = 0x0800_0000;
const CLONE_THREAD: u32 = 0x0001_0000;
/// `CWD`, `PATH` and `PROCTITLE`: parts of an event the recorder does not use.
const UNUSED_RECORDS: [u32; 3] = [1307, 1302, 1327];

#[derive(Debug, thiserror::Error)]
#[error("audit subsystem: cannot {what}: {why}")]
pub struct KernelError {
    what: &'static str,
    why: String,
}

fn failed(what: &'static str) -> impl Fn(Errno) -> KernelError {
    move |e| KernelError {
        what,
        why: e.to_string(),
    }
}

/// What came out of the queue.
#[derive(Debug)]
pub(crate) enum Message {
    Record {
        kind: u16,
        text: Vec<u8>,
    },
    /// [`Audit::send_barrier`] with this number: everything queued before it was read.
    Barrier {
        number: u64,
        text: Vec<u8>,
    },
}

/// This process as the kernel's audit daemon.
#[derive(Debug)]
pub(crate) struct Audit {
    records: OwnedFd,
    control: OwnedFd,
    buffer: Vec<u8>,
    /// The kernel's count of lost records when the recording began or was last asked.
    lost: u32,
}

impl Audit {
    /// Registers as the audit daemon, sets the rules and locks them.
    pub fn start() -> Result<Self, KernelError> {
        let records = open()?;
        // The daemon's address is that of the socket this request comes from.
        let pid = std::process::id();
        request(
            &records,
            AUDIT_SET,
            &status(
                STATUS_ENABLED | STATUS_PID | STATUS_BACKLOG_LIMIT,
                1,
                pid,
                BACKLOG,
            ),
            "register as the audit daemon",
        )?;
        let control = open()?;
        for rule in rules() {
            request(&control, AUDIT_ADD_RULE, &rule, "set a rule")?;
        }
        request(
            &control,
            AUDIT_SET,
            &status(STATUS_ENABLED, LOCKED, 0, 0),
            "lock the rules",
        )?;
        let mut audit = Self {
            records,
            control,
            buffer: vec![0; 64 * 1024],
            lost: 0,
        };
        audit.new_losses()?;
        Ok(audit)
    }

    /// The next message, or `None` after a short wait.
    pub fn next(&mut self) -> Result<Option<Message>, KernelError> {
        let n = match recv(&self.records, &mut self.buffer[..], RecvFlags::empty()) {
            Ok((n, _)) => n,
            // `NOBUFS`: the buffer overflowed. What that cost shows at the next barrier.
            Err(Errno::AGAIN | Errno::INTR | Errno::NOBUFS) => return Ok(None),
            Err(e) => return Err(failed("read records")(e)),
        };
        let Some((kind, body)) = split(&self.buffer[..n]) else {
            return Ok(None);
        };
        if kind == BARRIER
            && let Some(number) = barrier_number(body)
        {
            return Ok(Some(Message::Barrier {
                number,
                text: body.to_vec(),
            }));
        }
        Ok((kind >= FIRST_RECORD).then(|| Message::Record {
            kind,
            text: body.to_vec(),
        }))
    }

    /// Queues a message behind every record so far.
    pub fn send_barrier(&self, number: u64) -> Result<(), KernelError> {
        let text = format!("{BARRIER_TEXT}{number}\0");
        request(
            &self.control,
            BARRIER,
            text.as_bytes(),
            "write to the queue",
        )
    }

    /// How many more records the kernel says it lost.
    pub fn new_losses(&mut self) -> Result<u32, KernelError> {
        let what = "read the status";
        // Without an acknowledgement: the kernel sends that and the answer in any order.
        send_message(&self.control, AUDIT_GET, NLM_F_REQUEST, &[], what)?;
        let answer = answer(&self.control, AUDIT_GET, what)?;
        let total = word(&answer, 6).ok_or(KernelError {
            what,
            why: "short answer".to_owned(),
        })?;
        let new = total.wrapping_sub(self.lost);
        self.lost = total;
        Ok(new)
    }
}

const BARRIER_TEXT: &str = "microbox-barrier-";

/// The number in `… msg='microbox-barrier-<n>…`.
fn barrier_number(body: &[u8]) -> Option<u64> {
    let text = String::from_utf8_lossy(body);
    let (_, rest) = text.split_once(BARRIER_TEXT)?;
    let digits = rest.split(|c: char| !c.is_ascii_digit()).next()?;
    digits.parse().ok()
}

/// A socket whose reads wait a moment at most.
fn open() -> Result<OwnedFd, KernelError> {
    let failed = failed("open the socket");
    let socket = socket_with(
        AddressFamily::NETLINK,
        SocketType::RAW,
        SocketFlags::CLOEXEC,
        Some(netlink::AUDIT),
    )
    .map_err(&failed)?;
    bind(&socket, &netlink::SocketAddrNetlink::new(0, 0)).map_err(&failed)?;
    sockopt::set_socket_recv_buffer_size_force(&socket, RECEIVE_BUFFER).map_err(&failed)?;
    sockopt::set_socket_timeout(
        &socket,
        sockopt::Timeout::Recv,
        Some(Duration::from_millis(100)),
    )
    .map_err(&failed)?;
    Ok(socket)
}

/// Sends one request and waits for the kernel's verdict.
fn request(
    socket: &OwnedFd,
    kind: u16,
    body: &[u8],
    what: &'static str,
) -> Result<(), KernelError> {
    send_message(socket, kind, NLM_F_REQUEST | NLM_F_ACK, body, what)?;
    answer(socket, NLMSG_ERROR, what).map(drop)
}

fn send_message(
    socket: &OwnedFd,
    kind: u16,
    flags: u16,
    body: &[u8],
    what: &'static str,
) -> Result<(), KernelError> {
    let length = u32::try_from(HEADER + body.len()).unwrap_or(u32::MAX);
    let mut message = Vec::with_capacity(HEADER + body.len());
    message.extend(length.to_ne_bytes());
    message.extend(kind.to_ne_bytes());
    message.extend(flags.to_ne_bytes());
    message.extend([0; 8]);
    message.extend(body);
    send(socket, &message, SendFlags::empty())
        .map(drop)
        .map_err(failed(what))
}

/// Waits for the message of type `kind` and returns its body; an error the kernel reports
/// meanwhile is one. Records that arrive before it belong to nothing that is recorded yet.
fn answer(socket: &OwnedFd, kind: u16, what: &'static str) -> Result<Vec<u8>, KernelError> {
    let deadline = Instant::now() + ANSWER_PATIENCE;
    let mut buffer = vec![0; 16 * 1024];
    while Instant::now() < deadline {
        let n = match recv(socket, &mut buffer[..], RecvFlags::empty()) {
            Ok((n, _)) => n,
            Err(Errno::AGAIN | Errno::INTR) => continue,
            Err(e) => return Err(failed(what)(e)),
        };
        let Some((got, body)) = split(&buffer[..n]) else {
            continue;
        };
        if got == NLMSG_ERROR
            && let Some(code) = word(body, 0).filter(|&code| code != 0)
        {
            let errno = code.cast_signed().saturating_neg();
            return Err(failed(what)(Errno::from_raw_os_error(errno)));
        }
        if got == kind {
            return Ok(body.to_vec());
        }
    }
    Err(failed(what)(Errno::TIMEDOUT))
}

/// Type and body of the netlink message in `datagram`.
fn split(datagram: &[u8]) -> Option<(u16, &[u8])> {
    let kind = u16::from_ne_bytes(datagram.get(4..6)?.try_into().ok()?);
    Some((kind, datagram.get(HEADER..)?))
}

fn word(body: &[u8], index: usize) -> Option<u32> {
    let bytes = body.get(index * 4..index * 4 + 4)?;
    Some(u32::from_ne_bytes(bytes.try_into().ok()?))
}

fn bytes(words: &[u32]) -> Vec<u8> {
    words.iter().flat_map(|w| w.to_ne_bytes()).collect()
}

/// `struct audit_status`.
fn status(mask: u32, enabled: u32, pid: u32, backlog_limit: u32) -> Vec<u8> {
    bytes(&[mask, enabled, 0, pid, 0, backlog_limit, 0, 0, 0, 0, 0])
}

/// Reports every successful program start and process fork and every exit call, through either
/// system call table. New threads are no processes, so they are left out where the flags tell:
/// `clone3` keeps its flags in memory, and a thread it reports as a process does no harm.
fn rules() -> Vec<Vec<u8>> {
    let mut rules = Vec::new();
    for table in &TABLES {
        let arch = (FIELD_ARCH, table.arch, EQUAL);
        let success = (FIELD_SUCCESS, 1, EQUAL);
        rules.push(rule(
            LIST_EXIT,
            NEVER,
            &[table.clone],
            &[arch, (FIELD_ARG0, CLONE_THREAD, ANY_BIT)],
        ));
        let starts = [table.exec.as_slice(), &table.fork].concat();
        rules.push(rule(LIST_EXIT, ALWAYS, &starts, &[arch, success]));
        rules.push(rule(LIST_EXIT, ALWAYS, &[table.exit_group], &[arch]));
    }
    for kind in UNUSED_RECORDS {
        rules.push(rule(
            LIST_EXCLUDE,
            ALWAYS,
            &[],
            &[(FIELD_MSGTYPE, kind, EQUAL)],
        ));
    }
    rules
}

/// `struct audit_rule_data`: `fields` holds (field, value, operator); no `calls` means all.
fn rule(list: u32, action: u32, calls: &[u32], fields: &[(u32, u32, u32)]) -> Vec<u8> {
    const SLOTS: usize = 64;
    let mut mask = [if calls.is_empty() { u32::MAX } else { 0 }; SLOTS];
    for &call in calls {
        mask[call as usize / 32] |= 1 << (call % 32);
    }
    let mut names = [0; SLOTS];
    let mut values = [0; SLOTS];
    let mut operators = [0; SLOTS];
    for (i, &(name, value, operator)) in fields.iter().enumerate() {
        (names[i], values[i], operators[i]) = (name, value, operator);
    }
    let count = u32::try_from(fields.len()).unwrap_or(0);
    let mut words = vec![list, action, count];
    for block in [mask, names, values, operators] {
        words.extend(block);
    }
    words.push(0);
    bytes(&words)
}
