//! What `microbox` writes to the user's terminal while a command works, and how text that others
//! chose (a repository, a box) gets there: never as it is.

use std::fmt;
use std::io::Write;
use std::sync::{Mutex, MutexGuard};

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

/// [`visible`] for text whose line breaks may stay.
pub(crate) fn visible_lines(text: &str) -> String {
    let lines: Vec<String> = text.lines().map(visible).collect();
    lines.join("\n")
}

/// `text`, made [`visible`], in lines of at most `width` columns that all start with `gutter`:
/// nothing of a long text can look like a line of its own, and nothing of it is left out.
pub(crate) fn wrapped(gutter: &str, text: &str, width: usize) -> Vec<String> {
    let room = width.saturating_sub(gutter.len()).max(10);
    let mut lines = Vec::new();
    let mut line = String::new();
    let mut used = 0;
    for c in visible(text).chars() {
        // A character beyond ASCII can be two columns wide.
        let columns = if c.is_ascii() { 1 } else { 2 };
        if used + columns > room {
            lines.push(format!("{gutter}{line}"));
            line.clear();
            used = 0;
        }
        line.push(c);
        used += columns;
    }
    lines.push(format!("{gutter}{line}"));
    lines
}

/// Where a command writes its messages. Every message passes [`visible_lines`].
pub struct Screen(Mutex<Out>);

struct Out {
    to: Box<dyn Write + Send>,
    /// Whether one line can be written over again and again.
    live: bool,
    /// Whether such a line stands there now.
    standing: bool,
}

impl Screen {
    /// `live`: `to` is a terminal that understands the usual control sequences, so a line can
    /// count the seconds.
    pub fn new(to: impl Write + Send + 'static, live: bool) -> Self {
        Self(Mutex::new(Out {
            to: Box::new(to),
            live,
            standing: false,
        }))
    }

    /// A message of `microbox`.
    pub(crate) fn say(&self, message: &str) {
        let mut text = String::new();
        for line in visible_lines(message).lines() {
            text.push_str(&format!("microbox: {line}\n"));
        }
        self.out().write_lines(&text);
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
}
