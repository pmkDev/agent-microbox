//! The patch: the only artefact leaving the box (INV-31), validated before anything uses it
//! (INV-32).
//!
//! The bytes come from inside the box and are attacker-controlled. The validator is a strict
//! parser for the subset of `git diff --binary` output the box produces: anything it does not
//! fully account for is rejected as malformed, so that `git apply` never sees a section (for
//! example a traditional `---`/`+++` patch hidden after a hunk) the validator did not check.
//! It works on bytes, never panics, and never allocates in proportion to numbers it reads.

use std::fmt;

use serde::Serialize;

use crate::screen::visible;

/// Default patch size limit (docs/configuration.md, "Default limits").
pub const DEFAULT_PATCH_LIMIT_BYTES: u64 = 1024 * 1024;

/// Patch bytes as collected from the box. Nothing may use them before [`validate_patch`].
#[derive(Clone, PartialEq, Eq)]
pub struct UntrustedPatch(Vec<u8>);

impl UntrustedPatch {
    pub fn new(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for UntrustedPatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "UntrustedPatch({} bytes)", self.0.len())
    }
}

/// A patch that passed validation. Empty when the agent changed nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedPatch {
    bytes: Vec<u8>,
    files: Vec<String>,
}

impl ValidatedPatch {
    /// True when the diff is empty: the run succeeds with an empty result.
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    /// Every path the patch touches (old and new names), sorted and unique.
    pub fn files(&self) -> &[String] {
        &self.files
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }
}

/// Why a patch was rejected. Names are stable: they appear in `patch_rejected` events.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RejectReason {
    /// Larger than the patch size limit. Not parsed at all.
    TooLarge,
    /// Touches a `.git` directory (any case, at any depth).
    GitDir,
    /// Touches `.github/workflows/`.
    Workflow,
    /// Creates a symlink or changes a symlink's target (git mode 120000).
    Symlink,
    /// Sets a mode other than a regular or executable file (e.g. a gitlink, 160000).
    UnsupportedMode,
    /// Absolute path, `..`/`.`/empty component, backslash or control character.
    UnsafePath,
    /// Not well-formed `git diff --binary` output.
    Malformed,
}

impl RejectReason {
    pub fn as_str(self) -> &'static str {
        match self {
            RejectReason::TooLarge => "too_large",
            RejectReason::GitDir => "git_dir",
            RejectReason::Workflow => "workflow",
            RejectReason::Symlink => "symlink",
            RejectReason::UnsupportedMode => "unsupported_mode",
            RejectReason::UnsafePath => "unsafe_path",
            RejectReason::Malformed => "malformed",
        }
    }
}

/// One rule the patch broke.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Violation {
    pub reason: RejectReason,
    /// The offending path, as far as one exists (lossy UTF-8).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Extra context, e.g. the size or the malformed line number.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// A rejected patch: every violation found, each (reason, path) once, in order of appearance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatchRejection {
    violations: Vec<Violation>,
}

impl PatchRejection {
    pub fn violations(&self) -> &[Violation] {
        &self.violations
    }
}

impl fmt::Display for PatchRejection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("patch rejected:")?;
        for v in &self.violations {
            write!(f, " {}", v.reason.as_str())?;
            if let Some(path) = &v.path {
                write!(f, " ({})", visible(path))?;
            }
            if let Some(detail) = &v.detail {
                write!(f, " [{detail}]")?;
            }
            f.write_str(";")?;
        }
        Ok(())
    }
}

impl std::error::Error for PatchRejection {}

/// Validates patch bytes from the box against the rules of INV-32.
pub fn validate_patch(
    patch: UntrustedPatch,
    limit_bytes: u64,
) -> Result<ValidatedPatch, PatchRejection> {
    let bytes = patch.0;
    let size = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    if size > limit_bytes {
        return Err(PatchRejection {
            violations: vec![Violation {
                reason: RejectReason::TooLarge,
                path: None,
                detail: Some(format!("{size} bytes, limit {limit_bytes} bytes")),
            }],
        });
    }
    let mut checker = Checker::default();
    if let Err(Malformed { line, what }) = parse(&bytes, &mut checker) {
        checker.push(
            RejectReason::Malformed,
            None,
            Some(format!("line {line}: {what}")),
        );
    }
    if !checker.violations.is_empty() {
        return Err(PatchRejection {
            violations: checker.violations,
        });
    }
    let mut files = checker.files;
    files.sort();
    files.dedup();
    Ok(ValidatedPatch { bytes, files })
}

/// Validates what a patch did to its base commit: `changed` has the path and the new mode of every
/// file it added or changed.
///
/// [`validate_patch`] knows only the modes that a patch states, and a patch need not state the mode
/// of a file that the base commit has: git's own patch for a moved symlink says nothing of it.
pub(crate) fn validate_result(changed: &[(Vec<u8>, u32)]) -> Result<(), PatchRejection> {
    let mut checker = Checker::default();
    for (path, mode) in changed {
        if let Some(reason) = mode_violation(*mode) {
            let path = String::from_utf8_lossy(path).into_owned();
            checker.push(reason, Some(path), None);
        }
    }
    if checker.violations.is_empty() {
        return Ok(());
    }
    Err(PatchRejection {
        violations: checker.violations,
    })
}

/// Checks one path the patch names (old or new name), as raw bytes.
fn path_violations(path: &[u8]) -> Vec<RejectReason> {
    let mut found = Vec::new();
    let unsafe_path = path.is_empty()
        || path[0] == b'/'
        || path.iter().any(|&b| b == b'\\' || b < 0x20 || b == 0x7f)
        || path
            .split(|&b| b == b'/')
            .any(|c| c.is_empty() || c == b"." || c == b"..");
    if unsafe_path {
        found.push(RejectReason::UnsafePath);
    }
    if path.split(|&b| b == b'/').any(is_git_dir_name) {
        found.push(RejectReason::GitDir);
    }
    let mut components = path.split(|&b| b == b'/');
    if components
        .next()
        .is_some_and(|c| c.eq_ignore_ascii_case(b".github"))
        && components
            .next()
            .is_some_and(|c| c.eq_ignore_ascii_case(b"workflows"))
    {
        found.push(RejectReason::Workflow);
    }
    found
}

/// `.git` in any case, also with the trailing dots/spaces Windows ignores and as the NTFS short
/// name `git~1`.
fn is_git_dir_name(component: &[u8]) -> bool {
    let mut end = component.len();
    while end > 0 && matches!(component[end - 1], b'.' | b' ') {
        end -= 1;
    }
    let trimmed = &component[..end];
    trimmed.eq_ignore_ascii_case(b".git") || component.eq_ignore_ascii_case(b"git~1")
}

/// Checks a mode the patch gives to a file it creates or changes.
fn mode_violation(mode: u32) -> Option<RejectReason> {
    match mode {
        0o100644 | 0o100755 => None,
        0o120000 => Some(RejectReason::Symlink),
        _ => Some(RejectReason::UnsupportedMode),
    }
}

#[derive(Default)]
struct Checker {
    violations: Vec<Violation>,
    files: Vec<String>,
}

impl Checker {
    fn push(&mut self, reason: RejectReason, path: Option<String>, detail: Option<String>) {
        let duplicate = self
            .violations
            .iter()
            .any(|v| v.reason == reason && v.path == path && v.detail == detail);
        if !duplicate {
            self.violations.push(Violation {
                reason,
                path,
                detail,
            });
        }
    }

    fn check_path(&mut self, path: &[u8]) {
        let shown = String::from_utf8_lossy(path).into_owned();
        for reason in path_violations(path) {
            self.push(reason, Some(shown.clone()), None);
        }
    }
}

struct Malformed {
    line: usize,
    what: &'static str,
}

/// Lines of the patch with 1-based numbers. A final newline does not start another line.
struct Lines<'a> {
    lines: Vec<&'a [u8]>,
    next: usize,
}

impl<'a> Lines<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        let mut lines: Vec<&[u8]> = bytes.split(|&b| b == b'\n').collect();
        if bytes.is_empty() || bytes.ends_with(b"\n") {
            lines.pop();
        }
        Self { lines, next: 0 }
    }

    fn peek(&self) -> Option<&'a [u8]> {
        self.lines.get(self.next).copied()
    }

    fn take(&mut self) -> Option<&'a [u8]> {
        let line = self.peek();
        if line.is_some() {
            self.next += 1;
        }
        line
    }

    /// Line number of the line `peek` returns.
    fn number(&self) -> usize {
        self.next + 1
    }

    fn malformed(&self, what: &'static str) -> Malformed {
        Malformed {
            line: self.number(),
            what,
        }
    }
}

/// Paths and modes of one `diff --git` section.
#[derive(Default)]
struct Section {
    header_paths: Vec<Vec<u8>>,
    named_paths: Vec<Vec<u8>>,
    new_modes: Vec<u32>,
}

fn parse(bytes: &[u8], checker: &mut Checker) -> Result<(), Malformed> {
    let mut lines = Lines::new(bytes);
    while lines.peek().is_some() {
        let section = parse_section(&mut lines)?;
        let paths: Vec<&Vec<u8>> = section
            .header_paths
            .iter()
            .chain(&section.named_paths)
            .collect();
        for path in &paths {
            checker.check_path(path);
        }
        for &mode in &section.new_modes {
            if let Some(reason) = mode_violation(mode) {
                for path in &paths {
                    checker.push(
                        reason,
                        Some(String::from_utf8_lossy(path).into_owned()),
                        None,
                    );
                }
            }
        }
        let names = if section.named_paths.is_empty() {
            section.header_paths
        } else {
            section.named_paths
        };
        checker.files.extend(
            names
                .iter()
                .map(|p| String::from_utf8_lossy(p).into_owned()),
        );
    }
    Ok(())
}

fn parse_section(lines: &mut Lines<'_>) -> Result<Section, Malformed> {
    let mut section = Section::default();
    let header = lines
        .peek()
        .and_then(|l| l.strip_prefix(b"diff --git "))
        .ok_or_else(|| lines.malformed("expected `diff --git` header"))?;
    section.header_paths = header_paths(header).ok_or_else(|| lines.malformed("bad header"))?;
    lines.take();

    // Extended header lines.
    while let Some(line) = lines.peek() {
        if let Some(rest) = strip_any(line, &[b"new file mode ", b"new mode "]) {
            let mode = parse_mode(rest).ok_or_else(|| lines.malformed("bad mode"))?;
            section.new_modes.push(mode);
        } else if let Some(rest) = strip_any(line, &[b"deleted file mode ", b"old mode "]) {
            parse_mode(rest).ok_or_else(|| lines.malformed("bad mode"))?;
        } else if let Some(rest) = strip_any(
            line,
            &[b"rename from ", b"rename to ", b"copy from ", b"copy to "],
        ) {
            let path = parse_name(rest, false).ok_or_else(|| lines.malformed("bad path"))?;
            section.named_paths.push(path);
        } else if let Some(rest) = strip_any(line, &[b"similarity index ", b"dissimilarity index "])
        {
            if !is_percent(rest) {
                return Err(lines.malformed("bad similarity index"));
            }
        } else if let Some(rest) = line.strip_prefix(b"index ") {
            if let Some(mode) = parse_index(rest).ok_or_else(|| lines.malformed("bad index"))? {
                section.new_modes.push(mode);
            }
        } else {
            break;
        }
        lines.take();
    }

    match lines.peek() {
        None => Ok(section),
        Some(line) if line.starts_with(b"diff --git ") => Ok(section),
        Some(line) if line.starts_with(b"--- ") => {
            parse_text(lines, &mut section)?;
            Ok(section)
        }
        Some(b"GIT binary patch") => {
            lines.take();
            parse_binary(lines)?;
            Ok(section)
        }
        Some(_) => Err(lines.malformed("unexpected line in header")),
    }
}

fn strip_any<'a>(line: &'a [u8], prefixes: &[&[u8]]) -> Option<&'a [u8]> {
    prefixes.iter().find_map(|p| line.strip_prefix(*p))
}

fn parse_text(lines: &mut Lines<'_>, section: &mut Section) -> Result<(), Malformed> {
    for (marker, prefix) in [(&b"--- "[..], &b"a/"[..]), (b"+++ ", b"b/")] {
        let rest = lines
            .peek()
            .and_then(|l| l.strip_prefix(marker))
            .ok_or_else(|| lines.malformed("expected file name line"))?;
        if rest != b"/dev/null" {
            let name = parse_name(rest, true).ok_or_else(|| lines.malformed("bad path"))?;
            let path = name
                .strip_prefix(prefix)
                .ok_or_else(|| lines.malformed("file name without a/ or b/ prefix"))?;
            section.named_paths.push(path.to_vec());
        }
        lines.take();
    }
    if !lines.peek().is_some_and(|l| l.starts_with(b"@@ ")) {
        return Err(lines.malformed("expected hunk"));
    }
    while let Some(line) = lines.peek() {
        if line.starts_with(b"diff --git ") {
            break;
        }
        let (mut old, mut new) =
            parse_hunk_header(line).ok_or_else(|| lines.malformed("bad hunk header"))?;
        lines.take();
        let mut last_was_content = false;
        while old > 0 || new > 0 || lines.peek().is_some_and(|l| l.starts_with(b"\\")) {
            let line = lines
                .peek()
                .ok_or_else(|| lines.malformed("hunk ends early"))?;
            match line.first() {
                Some(b' ') if old > 0 && new > 0 => {
                    old -= 1;
                    new -= 1;
                }
                Some(b'-') if old > 0 => old -= 1,
                Some(b'+') if new > 0 => new -= 1,
                Some(b'\\') if last_was_content => {}
                _ => return Err(lines.malformed("line does not fit the hunk")),
            }
            last_was_content = line.first() != Some(&b'\\');
            lines.take();
        }
    }
    Ok(())
}

/// `@@ -l[,n] +l[,n] @@[ context]` -> (n_old, n_new).
fn parse_hunk_header(line: &[u8]) -> Option<(u64, u64)> {
    let rest = line.strip_prefix(b"@@ -")?;
    let end = rest.windows(3).position(|w| w == b" @@")?;
    let ranges = &rest[..end];
    let after = &rest[end + 3..];
    if !(after.is_empty() || after.starts_with(b" ")) {
        return None;
    }
    let mut parts = ranges.split(|&b| b == b' ');
    let old = parse_range(parts.next()?)?;
    let new = parse_range(parts.next()?.strip_prefix(b"+")?)?;
    if parts.next().is_some() {
        return None;
    }
    Some((old, new))
}

fn parse_range(range: &[u8]) -> Option<u64> {
    let mut parts = range.splitn(2, |&b| b == b',');
    parse_decimal(parts.next()?)?;
    match parts.next() {
        Some(count) => parse_decimal(count),
        None => Some(1),
    }
}

fn parse_decimal(digits: &[u8]) -> Option<u64> {
    if digits.is_empty() || digits.len() > 19 || !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(digits).ok()?.parse().ok()
}

/// One or two `literal N` / `delta N` blocks of base85 lines, each ended by an empty line.
fn parse_binary(lines: &mut Lines<'_>) -> Result<(), Malformed> {
    for block in 0..2 {
        let Some(line) = lines.peek() else {
            return if block == 0 {
                Err(lines.malformed("binary patch without data"))
            } else {
                Ok(())
            };
        };
        let Some(size) = strip_any(line, &[b"literal ", b"delta "]) else {
            if block == 0 {
                return Err(lines.malformed("expected literal or delta"));
            }
            break;
        };
        parse_decimal(size).ok_or_else(|| lines.malformed("bad binary size"))?;
        lines.take();
        loop {
            let line = lines
                .take()
                .ok_or_else(|| lines.malformed("binary data ends early"))?;
            if line.is_empty() {
                break;
            }
            let valid = line.len() >= 2
                && line[0].is_ascii_alphabetic()
                && line[1..].iter().all(|&b| is_base85(b));
            if !valid {
                return Err(Malformed {
                    line: lines.number() - 1,
                    what: "bad binary data line",
                });
            }
        }
    }
    match lines.peek() {
        None => Ok(()),
        Some(line) if line.starts_with(b"diff --git ") => Ok(()),
        Some(_) => Err(lines.malformed("unexpected line after binary patch")),
    }
}

fn is_base85(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"!#$%&()*+-;<=>?@^_`{|}~".contains(&b)
}

/// Six octal digits.
pub(crate) fn parse_mode(text: &[u8]) -> Option<u32> {
    if text.len() != 6 || !text.iter().all(|b| (b'0'..=b'7').contains(b)) {
        return None;
    }
    u32::from_str_radix(std::str::from_utf8(text).ok()?, 8).ok()
}

/// `index <hex>..<hex>[ <mode>]` -> the mode, if any.
fn parse_index(text: &[u8]) -> Option<Option<u32>> {
    let mut parts = text.split(|&b| b == b' ');
    let hashes = parts.next()?;
    let mut ends = hashes.splitn(2, |&b| b == b'.');
    let from = ends.next()?;
    let to = ends.next()?.strip_prefix(b".")?;
    let is_hash = |h: &[u8]| !h.is_empty() && h.len() <= 64 && h.iter().all(u8::is_ascii_hexdigit);
    if !is_hash(from) || !is_hash(to) {
        return None;
    }
    let mode = match parts.next() {
        Some(mode) => Some(parse_mode(mode)?),
        None => None,
    };
    if parts.next().is_some() {
        return None;
    }
    Some(mode)
}

fn is_percent(text: &[u8]) -> bool {
    text.strip_suffix(b"%")
        .and_then(parse_decimal)
        .is_some_and(|n| n <= 100)
}

/// A file name: C-quoted (`"..."`) or raw. In `---`/`+++` lines a raw name ends at a tab.
fn parse_name(text: &[u8], tab_ends_raw: bool) -> Option<Vec<u8>> {
    if text.first() == Some(&b'"') {
        let (name, rest) = unquote(text)?;
        if !(rest.is_empty() || (tab_ends_raw && rest.starts_with(b"\t"))) {
            return None;
        }
        return Some(name);
    }
    let raw = if tab_ends_raw {
        text.split(|&b| b == b'\t').next().unwrap_or(text)
    } else {
        text
    };
    if raw.is_empty() {
        return None;
    }
    Some(raw.to_vec())
}

/// Decodes a git C-quoted name starting at `text[0] == '"'`. Returns the name and the rest.
fn unquote(text: &[u8]) -> Option<(Vec<u8>, &[u8])> {
    let mut out = Vec::new();
    let mut i = 1;
    loop {
        let b = *text.get(i)?;
        i += 1;
        match b {
            b'"' => return Some((out, &text[i..])),
            b'\\' => {
                let e = *text.get(i)?;
                i += 1;
                let decoded = match e {
                    b'a' => 0x07,
                    b'b' => 0x08,
                    b't' => b'\t',
                    b'n' => b'\n',
                    b'v' => 0x0b,
                    b'f' => 0x0c,
                    b'r' => b'\r',
                    b'"' => b'"',
                    b'\\' => b'\\',
                    b'0'..=b'3' => {
                        let digits = text.get(i - 1..i + 2)?;
                        if !digits.iter().all(|d| (b'0'..=b'7').contains(d)) {
                            return None;
                        }
                        i += 2;
                        digits.iter().fold(0u8, |acc, d| (acc << 3) | (d - b'0'))
                    }
                    _ => return None,
                };
                out.push(decoded);
            }
            _ => out.push(b),
        }
    }
}

/// Every plausible (old, new) reading of a `diff --git` header, without the `a/`/`b/` prefixes.
/// An unquoted header with spaces is ambiguous; all readings are returned so that each is checked.
fn header_paths(header: &[u8]) -> Option<Vec<Vec<u8>>> {
    let mut paths = Vec::new();
    if header.first() == Some(&b'"') {
        let (old, rest) = unquote(header)?;
        let new = parse_name(rest.strip_prefix(b" ")?, false)?;
        paths.push(old.strip_prefix(b"a/")?.to_vec());
        paths.push(new.strip_prefix(b"b/")?.to_vec());
        return Some(paths);
    }
    let old_side = header.strip_prefix(b"a/")?;
    for (i, _) in old_side.iter().enumerate().filter(|&(_, &b)| b == b' ') {
        let new_text = &old_side[i + 1..];
        if !(new_text.starts_with(b"b/") || new_text.starts_with(b"\"b/")) {
            continue;
        }
        let Some(new) = parse_name(new_text, false) else {
            continue;
        };
        let Some(new) = new.strip_prefix(b"b/") else {
            continue;
        };
        paths.push(old_side[..i].to_vec());
        paths.push(new.to_vec());
    }
    if paths.is_empty() {
        return None;
    }
    paths.dedup();
    Some(paths)
}
