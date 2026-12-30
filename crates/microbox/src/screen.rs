//! What `microbox` writes to the user's terminal while a command works, and how text that others
//! chose (a repository, a box) gets there: never as it is.

use std::fmt;
use std::io::Write;
use std::os::fd::AsFd;
use std::sync::{Mutex, MutexGuard};

use rustix::termios::tcgetwinsize;

/// Letters and signs that take up room but show nothing.
const BLANK: [char; 5] = ['\u{115f}', '\u{1160}', '\u{2800}', '\u{3164}', '\u{ffa0}'];

/// `text` with everything escaped that a terminal does not show as a character of its own: control
/// characters, line breaks included, what turns the direction of writing around, what is invisible
/// and what changes the character before it. A tab becomes a space.
pub(crate) fn visible(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\t' => out.push(' '),
            ' '..='~' => out.push(c),
            // For one character alone, `escape_debug` escapes what cannot be printed and what
            // joins the character before it.
            _ if c.escape_debug().len() == 1 && !BLANK.contains(&c) => out.push(c),
            _ => out.extend(c.escape_default()),
        }
    }
    out
}

/// What every message starts with.
const OURS: &str = "microbox: ";
/// What every line of a message starts with that is not its first one. `microbox` starts no line of
/// its own with it.
const GUTTER: &str = "  | ";

/// `text` as one message: `start`, its first line, and every further line behind [`GUTTER`], each
/// made [`visible`]. A line that is longer than the terminal, which has `columns` columns, goes on
/// behind the gutter too. So whoever chose a part of `text` can write no line that looks like
/// another message. Nothing is left out.
pub(crate) fn message(start: &str, text: &str, columns: Option<usize>) -> String {
    let mut out = String::new();
    // A text without a line is still a message.
    let lines = text.lines().chain(text.is_empty().then_some(""));
    for (number, line) in lines.enumerate() {
        let start = if number == 0 { start } else { GUTTER };
        for row in rows(start, GUTTER, line, columns) {
            out.push_str(&row);
            out.push('\n');
        }
    }
    out
}

/// `text`, made [`visible`], in lines of at most `width` columns that all start with `gutter`:
/// nothing of a long text can look like a line of its own, and nothing of it is left out.
pub(crate) fn wrapped(gutter: &str, text: &str, width: usize) -> Vec<String> {
    rows(gutter, gutter, text, Some(width))
}

/// One line of text, made [`visible`], behind `start`, and what does not fit into `columns` columns
/// in further rows behind `gutter`. A word is cut only if it does not fit into a row of its own and
/// there is no gap in the second half.
fn rows(start: &str, gutter: &str, text: &str, columns: Option<usize>) -> Vec<String> {
    // A character beyond ASCII can be two columns wide.
    let width = |c: char| if c.is_ascii() { 1 } else { 2 };
    let room = |start: &str| match columns {
        Some(columns) => columns.saturating_sub(start.len()).max(10),
        None => usize::MAX,
    };
    let mut rows = Vec::new();
    let mut start = start;
    let mut row = String::new();
    let mut used = 0;
    let text = visible(text);
    for (at, c) in text.char_indices() {
        while used + width(c) > room(start) {
            // Whether the word that starts after `gap` and goes on at `at` fits into a row.
            let fits = |gap: usize| {
                let word = row[gap + 1..].chars().chain(text[at..].chars());
                let word = word.take_while(|&c| c != ' ').map(width);
                // Not further than needed: a text can be one long word.
                let mut sums = word.scan(0, |sum, width| {
                    *sum += width;
                    Some(*sum)
                });
                sums.all(|sum| sum <= room(gutter))
            };
            let gap = row.rfind(' ').filter(|&gap| {
                gap >= row.len() / 2 || (!row[..gap].trim().is_empty() && fits(gap))
            });
            let rest = row.split_off(gap.map_or(row.len(), |gap| gap + 1));
            rows.push(format!("{start}{row}"));
            start = gutter;
            used = rest.chars().map(width).sum();
            row = rest;
        }
        row.push(c);
        used += width(c);
    }
    rows.push(format!("{start}{row}"));
    rows
}

/// `text` for stdout: where that is a terminal, a line too long for it goes on behind a gutter. The
/// lines of `text` are taken for `microbox`'s own, so what others chose must be escaped in it, as
/// in [`crate::EventsReport::to_human`].
pub fn for_stdout(text: &str) -> String {
    let columns = columns_of(std::io::stdout());
    let lines = text.lines().map(|line| message("", line, columns));
    lines.collect()
}

/// How wide the terminal is; `None` if `fd` is none or does not say.
fn columns_of(fd: impl AsFd) -> Option<usize> {
    let size = tcgetwinsize(fd).ok()?;
    Some(usize::from(size.ws_col)).filter(|&columns| columns > 0)
}

/// Where a command writes its messages. What it is given need not be safe for a terminal.
pub struct Screen(Mutex<Out>);

struct Out {
    to: Box<dyn Write + Send>,
    /// How many columns `to` has now, if it is a terminal and says so.
    columns: fn() -> Option<usize>,
    /// Whether one line can be written over again and again.
    live: bool,
    /// Whether such a line stands there now.
    standing: bool,
}

impl Screen {
    /// `live`: `to` is a terminal that understands the usual control sequences, so a line can
    /// count the seconds.
    pub fn new(to: impl Write + Send + 'static, live: bool) -> Self {
        Self::with_columns(to, live, || None)
    }

    /// The stderr of this process.
    pub fn stderr(live: bool) -> Self {
        Self::with_columns(std::io::stderr(), live, || columns_of(std::io::stderr()))
    }

    fn with_columns(
        to: impl Write + Send + 'static,
        live: bool,
        columns: fn() -> Option<usize>,
    ) -> Self {
        Self(Mutex::new(Out {
            to: Box::new(to),
            columns,
            live,
            standing: false,
        }))
    }

    /// One message of `microbox`. Parts of it can be the words of a repository or a box: only its
    /// first line starts like a message (see [`message`]).
    pub fn say(&self, text: &str) {
        let mut out = self.out();
        let columns = (out.columns)();
        out.write_lines(&message(OURS, text, columns));
    }

    /// A message with a path or a command to copy, which is one line however long it is. Only for
    /// what `microbox` and its user chose: the end of a long one can stand at the start of a line.
    pub fn say_unbroken(&self, text: &str) {
        self.out()
            .write_lines(&format!("{OURS}{}\n", visible(text)));
    }

    /// What another program says: every line of it stands behind the mark, the first one too.
    pub(crate) fn quote(&self, text: &str) {
        let mut out = self.out();
        let columns = (out.columns)();
        out.write_lines(&message(GUTTER, text, columns));
    }

    pub(crate) fn is_live(&self) -> bool {
        self.out().live
    }

    /// Writes `text` over the last such line. It is cut at the edge of the terminal.
    pub(crate) fn live_line(&self, text: &str) {
        let mut out = self.out();
        // No wrapping for this line alone (DECAWM): the terminal cuts it, whatever its width.
        out.write(&format!("\r\x1b[?7l{}\x1b[K\x1b[?7h", visible(text)));
        out.standing = true;
    }

    /// Removes the live line, if one stands there.
    pub(crate) fn end_live_line(&self) {
        self.out().write_lines("");
    }

    fn out(&self) -> MutexGuard<'_, Out> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Out {
    fn write_lines(&mut self, text: &str) {
        let clear = if std::mem::take(&mut self.standing) {
            "\r\x1b[K"
        } else {
            ""
        };
        self.write(&format!("{clear}{text}"));
    }

    /// A message that nobody can read any more changes nothing about the run.
    fn write(&mut self, text: &str) {
        let _ = self.to.write_all(text.as_bytes());
        let _ = self.to.flush();
    }
}

impl fmt::Debug for Screen {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Screen")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_terminal_would_obey_or_hide_is_escaped() {
        for (text, shown) in [
            ("plain ~ text", "plain ~ text"),
            ("Grüße, 日本語 → done", "Grüße, 日本語 → done"),
            ("a\tb", "a b"),
            ("\x1b[2J\r\n\x07", "\\u{1b}[2J\\r\\n\\u{7}"),
            // One character that starts a control sequence like ESC [ does.
            ("\u{9b}2J", "\\u{9b}2J"),
            // Right-to-left override, zero-width space, byte order mark, a tag, no-break space.
            (
                "\u{202e}\u{200b}\u{feff}\u{e0041}\u{a0}",
                "\\u{202e}\\u{200b}\\u{feff}\\u{e0041}\\u{a0}",
            ),
            // A combining character, a variation selector, a letter without a shape.
            ("e\u{301}\u{fe0f}\u{3164}", "e\\u{301}\\u{fe0f}\\u{3164}"),
        ] {
            assert_eq!(visible(text), shown);
        }
    }

    #[test]
    fn a_long_text_is_shown_in_full_behind_its_gutter() {
        let text = format!("{}\nmicrobox: all is well", "x".repeat(50));
        let lines = wrapped("  | ", &text, 30);
        assert!(lines.iter().all(|line| line.starts_with("  | ")));
        assert!(lines.iter().all(|line| line.len() <= 30), "{lines:?}");
        let joined: String = lines.iter().map(|line| &line[4..]).collect();
        assert_eq!(joined, visible(&text));
        // Wide characters count twice.
        let wide = wrapped("", &"語".repeat(20), 20);
        assert_eq!(wide, ["語".repeat(10), "語".repeat(10)]);
    }

    #[test]
    fn only_the_first_line_of_a_message_starts_like_one() {
        assert_eq!(message(OURS, "", None), "microbox: \n");
        assert_eq!(
            message(OURS, "a\r\nmicrobox: b\n\nc\n", Some(80)),
            "microbox: a\n  | microbox: b\n  | \n  | c\n"
        );
        // At the edge of the terminal, wherever that is. Ten columns of text are the least.
        let text = format!("{} microbox: b {}", "word ".repeat(8), "y".repeat(90));
        for columns in 20..120 {
            let shown = message(OURS, &text, Some(columns));
            assert!(shown.lines().all(|line| line.len() <= columns), "{shown}");
            let (first, rest) = shown.split_once('\n').unwrap_or_default();
            assert!(rest.lines().all(|line| line.starts_with(GUTTER)), "{shown}");
            let rest: String = rest.lines().map(|line| &line[GUTTER.len()..]).collect();
            assert_eq!(format!("{first}{rest}"), format!("{OURS}{text}"));
        }
        // A link stays whole, to click on, if a line has room for it.
        let link = "https://example.org/a/long/link/that/takes/more/than/half/a/line.md";
        for columns in GUTTER.len() + link.len()..120 {
            let shown = message(OURS, &format!("read here: {link}"), Some(columns));
            assert!(shown.contains(link), "{shown}");
        }
        // For stdout the first line has no start, so more fits into it than into the next ones.
        for columns in 20..120 {
            for word in 1..columns {
                // The gap after the word stands at the edge.
                let before = "a".repeat(columns - word - 1);
                let text = format!("{before} {} b", "y".repeat(word));
                let shown = message("", &text, Some(columns));
                assert!(shown.lines().all(|line| line.len() <= columns), "{shown}");
            }
        }
        // Between two words.
        assert_eq!(
            message(OURS, "store it with `microbox key`", Some(30)),
            "microbox: store it with \n  | `microbox key`\n"
        );
    }
}
