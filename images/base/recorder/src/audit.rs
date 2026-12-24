//! The text format of the kernel's audit records: one event (one system call) arrives as
//! several records with the same serial number, closed by an end record.

use std::collections::HashMap;

/// Record types (`include/uapi/linux/audit.h`).
const SYSCALL: u16 = 1300;
const EXECVE: u16 = 1309;
const EOE: u16 = 1320;
const ANOM_ABEND: u16 = 1701;

/// `AUDIT_ARCH_X86_64` and `AUDIT_ARCH_I386`: the two system call tables the box's kernel
/// may offer. The rules in [`crate::kernel`] cover both.
pub(crate) const ARCH_64: u32 = 0xc000_003e;
pub(crate) const ARCH_32: u32 = 0x4000_0003;

/// The audited system calls of one table.
pub(crate) struct Calls {
    pub arch: u32,
    pub exec: [u32; 2],
    /// `clone`, `fork`, `vfork` and `clone3`: also what starts a thread.
    pub fork: [u32; 4],
    pub exit_group: u32,
}

pub(crate) const TABLES: [Calls; 2] = [
    Calls {
        arch: ARCH_64,
        exec: [59, 322],
        fork: [56, 57, 58, 435],
        exit_group: 231,
    },
    Calls {
        arch: ARCH_32,
        exec: [11, 358],
        fork: [120, 2, 190, 435],
        exit_group: 252,
    },
];

/// What happened, from one complete event.
#[derive(Debug)]
pub(crate) enum Event {
    Exec {
        pid: u32,
        ppid: u32,
        uid: u32,
        exe: Vec<u8>,
        argv: Vec<Vec<u8>>,
    },
    Fork {
        parent: u32,
        uid: u32,
        child: u32,
    },
    /// It can have used up a pid all the same.
    FailedFork {
        parent: u32,
    },
    Exit {
        pid: u32,
        code: u8,
    },
    /// Killed by a signal that writes a core dump, such as a segmentation fault.
    Crash {
        pid: u32,
        signal: u32,
    },
}

impl Event {
    /// The process that did it.
    pub fn process(&self) -> u32 {
        match *self {
            Self::Exec { pid, .. }
            | Self::Fork { parent: pid, .. }
            | Self::FailedFork { parent: pid }
            | Self::Exit { pid, .. }
            | Self::Crash { pid, .. } => pid,
        }
    }
}

/// Collects the records of open events.
#[derive(Debug, Default)]
pub(crate) struct Assembler {
    open: HashMap<u64, Open>,
}

#[derive(Debug, Default)]
struct Open {
    syscall: Option<Vec<u8>>,
    /// The `EXECVE` records' text behind the header, in order.
    execve: Vec<Vec<u8>>,
}

impl Assembler {
    /// Takes one record; returns the time and event it completed, if any. `Err` with the time (0
    /// when even that is unreadable) for a record or event that cannot be read.
    pub fn add(&mut self, kind: u16, text: &[u8]) -> Result<Option<(u64, Event)>, u64> {
        if !matches!(kind, SYSCALL | EXECVE | EOE | ANOM_ABEND) {
            return Ok(None);
        }
        let (time_ms, serial, body) = header(text).ok_or(0u64)?;
        match kind {
            SYSCALL => self.open.entry(serial).or_default().syscall = Some(body.to_vec()),
            EXECVE => self
                .open
                .entry(serial)
                .or_default()
                .execve
                .push(body.to_vec()),
            ANOM_ABEND => {
                let crash = number(body, "pid").zip(number(body, "sig"));
                let (pid, signal) = crash.ok_or(time_ms)?;
                return Ok(Some((time_ms, Event::Crash { pid, signal })));
            }
            _ => {
                let open = self.open.remove(&serial).unwrap_or_default();
                let syscall = open.syscall.ok_or(time_ms)?;
                return event(&syscall, &open.execve)
                    .map(|e| e.map(|e| (time_ms, e)))
                    .ok_or(time_ms);
            }
        }
        Ok(None)
    }

    /// Drops the open events and returns how many there were.
    pub fn discard_open(&mut self) -> u64 {
        let open = self.open.len() as u64;
        self.open.clear();
        open
    }
}

/// The event of a system call; `Some(None)` for a call that is none of ours.
fn event(syscall: &[u8], execve: &[Vec<u8>]) -> Option<Option<Event>> {
    let arch = u32::from_str_radix(text(field(syscall, "arch")?)?, 16).ok()?;
    let call: u32 = number(syscall, "syscall")?;
    let pid = number(syscall, "pid")?;
    let Some(calls) = TABLES.iter().find(|t| t.arch == arch) else {
        return Some(None);
    };
    // `exit=` of a fork is the child's pid as the parent's pid namespace sees it. The box has
    // only one such namespace while it is recorded: [`crate::agent::confine`].
    Some(if calls.exec.contains(&call) {
        Some(Event::Exec {
            pid,
            ppid: number(syscall, "ppid")?,
            uid: number(syscall, "uid")?,
            exe: string(field(syscall, "exe")?)?,
            argv: argv(execve)?,
        })
    } else if calls.fork.contains(&call) {
        Some(match number::<i64>(syscall, "exit")? {
            child @ 1.. => Event::Fork {
                parent: pid,
                uid: number(syscall, "uid")?,
                child: u32::try_from(child).ok()?,
            },
            _ => Event::FailedFork { parent: pid },
        })
    } else if call == calls.exit_group {
        // The kernel keeps the low byte of the code.
        let code = u64::from_str_radix(text(field(syscall, "a0")?)?, 16).ok()?;
        Some(Event::Exit {
            pid,
            code: code.to_le_bytes()[0],
        })
    } else {
        None
    })
}

/// The time and the serial number of a record.
pub(crate) fn stamp(record: &[u8]) -> Option<(u64, u64)> {
    header(record).map(|(time_ms, serial, _)| (time_ms, serial))
}

/// Splits `audit(<seconds>.<millis>:<serial>): <body>`.
fn header(record: &[u8]) -> Option<(u64, u64, &[u8])> {
    let end = record.iter().position(|&b| b == b')')?;
    let stamp = text(record.get(..end)?)?.strip_prefix("audit(")?;
    let (time, serial) = stamp.split_once(':')?;
    let (seconds, millis) = time.split_once('.')?;
    let time_ms = seconds
        .parse::<u64>()
        .ok()?
        .checked_mul(1000)?
        .checked_add(millis.parse().ok()?)?;
    let body = record.get(end + 1..)?;
    Some((
        time_ms,
        serial.parse().ok()?,
        body.strip_prefix(b":").unwrap_or(body),
    ))
}

/// The value of `name=`. The kernel hex-encodes every string with a space, a quote or a control
/// character, so a guest cannot write a field of its own into a value.
fn field<'a>(body: &'a [u8], name: &str) -> Option<&'a [u8]> {
    body.split(|&b| b == b' ')
        .find_map(|f| f.strip_prefix(name.as_bytes())?.strip_prefix(b"="))
}

fn number<T: std::str::FromStr>(body: &[u8], name: &str) -> Option<T> {
    text(field(body, name)?)?.parse().ok()
}

fn text(bytes: &[u8]) -> Option<&str> {
    std::str::from_utf8(bytes).ok()
}

/// A string value: quoted, or hex when it holds anything unusual.
fn string(value: &[u8]) -> Option<Vec<u8>> {
    if let Some(quoted) = value.strip_prefix(b"\"") {
        return quoted.strip_suffix(b"\"").map(<[u8]>::to_vec);
    }
    if value == b"(null)" {
        return Some(Vec::new());
    }
    hex(value)
}

fn hex(value: &[u8]) -> Option<Vec<u8>> {
    let (pairs, rest) = value.as_chunks::<2>();
    if !rest.is_empty() {
        return None;
    }
    pairs
        .iter()
        .map(|pair| u8::from_str_radix(text(pair)?, 16).ok())
        .collect()
}

/// The arguments: `a<i>=<string>`, or where one does not fit into a record `a<i>_len=<n>` and
/// its pieces `a<i>[<k>]=<string>`, spread over any number of records. `<n>` counts the
/// characters of all pieces as they are written, without quotes. `None` when anything is
/// missing.
fn argv(records: &[Vec<u8>]) -> Option<Vec<Vec<u8>>> {
    let argc: usize = number(records.first()?, "argc")?;
    let mut argv: Vec<Vec<u8>> = Vec::new();
    // What is still to come of the last argument: characters, and the next piece's number.
    let (mut left, mut next) = (0, 0);
    for field in records.iter().flat_map(|r| r.split(|&b| b == b' ')) {
        let Some(at) = field.iter().position(|&b| b == b'=') else {
            continue;
        };
        let (name, value) = (text(&field[..at])?, &field[at + 1..]);
        let Some(name) = name.strip_prefix('a').filter(|n| *n != "rgc") else {
            continue;
        };
        if let Some((index, piece)) = name.split_once('[') {
            let piece: usize = piece.strip_suffix(']')?.parse().ok()?;
            if index.parse::<usize>().ok()? + 1 != argv.len() || piece != next {
                return None;
            }
            let written = value
                .strip_prefix(b"\"")
                .map_or(value.len(), |v| v.len().saturating_sub(1));
            left = usize::checked_sub(left, written)?;
            next += 1;
            argv.last_mut()?.extend(string(value)?);
            continue;
        }
        // The next argument begins: the last one must be whole.
        let (index, whole) = match name.strip_suffix("_len") {
            Some(index) => (index, None),
            None => (name, Some(string(value)?)),
        };
        if left > 0 || index.parse::<usize>().ok()? != argv.len() {
            return None;
        }
        if whole.is_none() {
            (left, next) = (text(value)?.parse().ok()?, 0);
        }
        argv.push(whole.unwrap_or_default());
    }
    (left == 0 && argv.len() == argc).then_some(argv)
}
