//! The run's own copy of an agent bundle's archive, compared with the checksum twice: as a whole
//! before a box starts, and piece by piece while it is read into the box.
//!
//! The copy has no name, but that is no lock: any process of the same user, a `pre-start` hook
//! for example, can open it below `/proc/<pid>/fd` and write to it.

use std::fs::File;
use std::io::{self, Read, Write};
use std::os::unix::fs::FileExt;
use std::path::Path;

use sha2::{Digest, Sha256};

use super::CopyError;
use crate::image::hex_digest;
use crate::tar::unnamed_file;

/// How much is compared, and then handed on, at a time.
const PIECE: usize = 256 * 1024;

/// A gzip tar archive whose bytes had the pinned checksum. Reading it gives exactly those bytes
/// or fails: each piece is read into memory, compared there with the same piece of the bytes that
/// had the checksum, and handed on from there.
#[derive(Debug)]
pub(crate) struct CheckedArchive {
    file: File,
    size: u64,
    /// The SHA-256 of every piece, taken from the same bytes as the checksum of the whole.
    pieces: Vec<[u8; 32]>,
    /// How many pieces were read.
    read: usize,
    /// The piece that is being handed on, and how much of it already was.
    piece: Vec<u8>,
    handed_on: usize,
    changed: Option<String>,
}

impl CheckedArchive {
    /// Copies `source` into a file `name` in `dir` that has no name any more, and compares the
    /// bytes that it copied with `size` and `sha256`.
    pub(super) fn copy(
        source: File,
        size: u64,
        sha256: &str,
        dir: &Path,
        name: &str,
    ) -> Result<Self, CopyError> {
        let mut file = unnamed_file(dir, name).map_err(CopyError::Host)?;
        // One byte more than it should have shows that it is too long.
        let mut source = source.take(size.saturating_add(1));
        let mut whole = Sha256::new();
        let mut pieces = Vec::new();
        let mut bytes = 0;
        let mut piece = Vec::with_capacity(PIECE);
        loop {
            piece.clear();
            source
                .by_ref()
                .take(PIECE as u64)
                .read_to_end(&mut piece)
                .map_err(|e| CopyError::Refused(format!("cannot be read: {e}")))?;
            if piece.is_empty() {
                break;
            }
            whole.update(&piece);
            pieces.push(Sha256::digest(&piece).into());
            file.write_all(&piece).map_err(CopyError::Host)?;
            bytes += piece.len() as u64;
        }
        if bytes != size {
            let found = if bytes > size { "more" } else { "fewer" };
            return Err(CopyError::Refused(format!(
                "has {found} than the pinned {size} bytes"
            )));
        }
        let found = hex_digest(whole);
        if found != sha256 {
            return Err(CopyError::Refused(format!(
                "has the SHA-256 {found}, not the pinned {sha256}"
            )));
        }
        Ok(Self {
            file,
            size,
            pieces,
            read: 0,
            piece: Vec::new(),
            handed_on: 0,
            changed: None,
        })
    }

    /// Why reading failed: the copy is no longer what was compared.
    pub(crate) fn changed(&self) -> Option<&str> {
        self.changed.as_deref()
    }

    /// Reads the next piece and compares it. There is none after the last one, whatever was
    /// appended to the file.
    fn next_piece(&mut self) -> Result<(), String> {
        let start = (self.read * PIECE) as u64;
        let len = self.size.saturating_sub(start).min(PIECE as u64);
        self.piece.resize(len as usize, 0);
        self.file
            .read_exact_at(&mut self.piece, start)
            .map_err(|e| match e.kind() {
                io::ErrorKind::UnexpectedEof => "it is shorter now".to_owned(),
                _ => format!("it cannot be read: {e}"),
            })?;
        if self.pieces[self.read] != <[u8; 32]>::from(Sha256::digest(&self.piece)) {
            return Err("it holds other bytes now".to_owned());
        }
        self.read += 1;
        self.handed_on = 0;
        Ok(())
    }
}

impl Read for CheckedArchive {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.handed_on == self.piece.len() && self.read < self.pieces.len() {
            if self.changed.is_none() {
                self.changed = self.next_piece().err();
            }
            if let Some(reason) = &self.changed {
                // Nothing of the piece is handed on, now or by another call.
                self.piece.clear();
                self.handed_on = 0;
                return Err(io::Error::other(reason.clone()));
            }
        }
        let n = out.len().min(self.piece.len() - self.handed_on);
        out[..n].copy_from_slice(&self.piece[self.handed_on..self.handed_on + n]);
        self.handed_on += n;
        Ok(n)
    }
}
