//! Writing POSIX (ustar + pax) tar archives: the headers of the workspace, of prepared packages
//! and of a stored image. Every entry belongs to 0:0 with mtime 0 and one of two file modes, so nothing of
//! the host but names, contents and the executable bit reaches a box.

use std::fs::File;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

pub(crate) const BLOCK: usize = 512;
/// Largest value of an 11-digit octal size field; bigger sizes go into a pax record.
const MAX_USTAR_SIZE: u64 = 0o77_777_777_777;

pub(crate) enum EntryKind {
    Dir,
    File { size: u64, executable: bool },
    Symlink(Vec<u8>),
}

pub(crate) struct Entry {
    pub(crate) rel: PathBuf,
    pub(crate) kind: EntryKind,
}

/// A new file only the CLI user could open, already without a name: nothing can replace it, and a
/// killed run leaves no copy behind (INV-42). `name` must not exist in `dir`.
pub(crate) fn unnamed_file(dir: &Path, name: &str) -> io::Result<File> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join(name);
    let file = File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)?;
    std::fs::remove_file(&path)?;
    Ok(file)
}

/// How many zero bytes follow contents of `size` bytes.
pub(crate) fn padding(size: u64) -> usize {
    let rem = (size % BLOCK as u64) as usize;
    if rem == 0 { 0 } else { BLOCK - rem }
}

/// The header block(s) of one entry: a pax extended header when the path, link target or size
/// does not fit ustar, then the ustar header.
pub(crate) fn header_for(entry: &Entry) -> io::Result<Vec<u8>> {
    let mut name = entry.rel.as_os_str().as_bytes().to_vec();
    let (typeflag, mode, size, link): (u8, u32, u64, &[u8]) = match &entry.kind {
        EntryKind::Dir => {
            name.push(b'/');
            (b'5', 0o755, 0, b"")
        }
        EntryKind::File { size, executable } => {
            (b'0', if *executable { 0o755 } else { 0o644 }, *size, b"")
        }
        EntryKind::Symlink(target) => (b'2', 0o777, 0, target.as_slice()),
    };
    let mut records = Vec::new();
    if name.len() > 100 {
        records.extend(pax_record(b"path", &name));
    }
    if link.len() > 100 {
        records.extend(pax_record(b"linkpath", link));
    }
    if size > MAX_USTAR_SIZE {
        records.extend(pax_record(b"size", size.to_string().as_bytes()));
    }
    let mut out = Vec::new();
    if !records.is_empty() {
        let len = records.len() as u64;
        out.extend(ustar_header(b"././@PaxHeader", b'x', 0o644, len, b""));
        out.extend(&records);
        out.resize(out.len() + padding(len), 0);
    }
    out.extend(ustar_header(
        &name[..name.len().min(100)],
        typeflag,
        mode,
        size.min(MAX_USTAR_SIZE),
        &link[..link.len().min(100)],
    ));
    Ok(out)
}

/// `"<len> <key>=<value>\n"`, where `<len>` counts the whole record including itself.
fn pax_record(key: &[u8], value: &[u8]) -> Vec<u8> {
    let body = key.len() + value.len() + 3; // ' ', '=', '\n'
    let mut len = body + 1;
    while len != body + len.to_string().len() {
        len = body + len.to_string().len();
    }
    let mut record = format!("{len} ").into_bytes();
    record.extend_from_slice(key);
    record.push(b'=');
    record.extend_from_slice(value);
    record.push(b'\n');
    record
}

fn ustar_header(name: &[u8], typeflag: u8, mode: u32, size: u64, link: &[u8]) -> [u8; BLOCK] {
    let mut h = [0u8; BLOCK];
    h[..name.len()].copy_from_slice(name);
    octal(&mut h[100..108], u64::from(mode));
    octal(&mut h[108..116], 0); // uid
    octal(&mut h[116..124], 0); // gid
    octal(&mut h[124..136], size);
    octal(&mut h[136..148], 0); // mtime
    h[156] = typeflag;
    h[157..157 + link.len()].copy_from_slice(link);
    h[257..263].copy_from_slice(b"ustar\0");
    h[263..265].copy_from_slice(b"00");
    // Checksum: sum of all bytes with the checksum field read as spaces.
    h[148..156].copy_from_slice(b"        ");
    let sum: u32 = h.iter().map(|&b| u32::from(b)).sum();
    octal(&mut h[148..155], u64::from(sum));
    h[155] = b' ';
    h
}

/// Zero-padded octal digits filling `field` except for a trailing NUL.
fn octal(field: &mut [u8], value: u64) {
    let digits = field.len() - 1;
    let text = format!("{value:0digits$o}");
    let text = text.as_bytes();
    // Callers keep values within the field; take the low digits should that ever change.
    field[..digits].copy_from_slice(&text[text.len() - digits..]);
    field[digits] = 0;
}
