//! Removal of terminal control sequences from untrusted text.

use crate::ui::cells;
use std::iter::Peekable;
use std::str::Chars;

const TAB_STOP: usize = 4;

/// Removes escape sequences and control characters other than newlines, and expands tabs. All text
/// stays visible: a lone `\r` becomes a newline.
pub fn strip_ansi(input: &str) -> String {
    if input.contains('\r') {
        let lines = input.replace("\r\n", "\n");
        return replay_output(&lines.trim_end_matches('\r').replace('\r', "\n"));
    }
    replay_output(input)
}

/// Reduces command output to what a terminal would show in the end: like [`strip_ansi`], but lines
/// redrawn with `\r` keep only their final text.
pub fn replay_output(input: &str) -> String {
    if !input.contains(|c: char| c.is_control() && c != '\n') {
        return input.to_owned();
    }
    let mut out = String::with_capacity(input.len());
    let mut line_start = 0;
    // The last position in `out` known to be on a tab stop.
    let mut tab_origin = 0;
    let mut returned = false;
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\n' => {
                out.push(c);
                line_start = out.len();
                tab_origin = line_start;
                returned = false;
            }
            // The old text stays until something is drawn over it, as in "100%\r\r\n".
            '\r' => returned = true,
            '\x08' => {
                if !returned && out.len() > line_start {
                    out.pop();
                    if out.len() < tab_origin {
                        tab_origin = line_start;
                    }
                }
            }
            '\x1b' => {
                if let Some(introducer) = chars.next_if(|c| (' '..='~').contains(c)) {
                    skip_sequence(introducer, &mut chars);
                }
            }
            // A C1 control is the one-character form of ESC and a character from '@' to '_'.
            '\u{80}'..='\u{9f}' => skip_sequence(char::from(c as u8 - 0x40), &mut chars),
            _ if c != '\t' && c.is_control() => {}
            _ => {
                if std::mem::take(&mut returned) {
                    out.truncate(line_start);
                    tab_origin = line_start;
                }
                if c == '\t' {
                    let column = cells::width(&out[tab_origin..]);
                    out.push_str(&" ".repeat(TAB_STOP - column % TAB_STOP));
                    tab_origin = out.len();
                } else {
                    out.push(c);
                }
            }
        }
    }
    out
}

/// Skips the rest of the escape sequence that starts with ESC and `introducer`.
fn skip_sequence(introducer: char, chars: &mut Peekable<Chars<'_>>) {
    match introducer {
        '[' => {
            while chars.next_if(|c| (' '..='?').contains(c)).is_some() {}
            chars.next_if(|c| ('@'..='~').contains(c));
        }
        // OSC, DCS, SOS, PM and APC carry a string. A newline ends it too, so that a missing
        // terminator cannot hide the rest of the text.
        ']' | 'P' | 'X' | '^' | '_' => {
            while let Some(c) = chars.next_if(|&c| c != '\n' && c != '\x1b') {
                if matches!(c, '\x07' | '\u{9c}') {
                    return;
                }
            }
            // Leaves the ESC of a string terminator, which is itself a complete sequence.
        }
        ' '..='/' => {
            while chars.next_if(|c| (' '..='/').contains(c)).is_some() {}
            chars.next_if(|c| ('0'..='~').contains(c));
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removes_every_kind_of_escape_sequence() {
        for (input, expected) in [
            ("\x1b[1;31mred\x1b[0m", "red"),
            ("\x1b[?25l\x1b[2Jhi\x1b[ q", "hi"),
            ("\x1b(B\x1b[mhi", "hi"),
            ("\x1b7x\x1b8\x1b=\x1b>", "x"),
            (
                "\x1b]0;title\x07a\x1b]8;;http://x\x1b\\b\u{9d}0;t\u{9c}c",
                "abc",
            ),
            ("\x1bP1$r0m\x1b\\a\x1b_apc\x1b\\b\x1b^pm\x1b\\c", "abc"),
            ("\u{9b}31mred", "red"),
            ("\x1b]0;never closed\nnext", "\nnext"),
            ("cut\x1b[3", "cut"),
            ("cut\x1b", "cut"),
            ("\x1b[3\nnext", "\nnext"),
        ] {
            assert_eq!(strip_ansi(input), expected, "{input:?}");
        }
    }

    #[test]
    fn keeps_newline_as_the_only_control_character() {
        let all: String = ('\0'..='\u{9f}').collect();
        assert!(!strip_ansi(&all).contains(|c: char| c.is_control() && c != '\n'));
        assert_eq!(strip_ansi("a\0\x07\x0b\x0c\x7f\u{85}b\nc"), "ab\nc");
        assert_eq!(strip_ansi("日本 é ❤️\n"), "日本 é ❤️\n");
    }

    #[test]
    fn applies_carriage_returns_and_backspaces() {
        for (input, expected) in [
            ("a\r\nb\r\n", "a\nb\n"),
            ("10%\r20%\rdone", "done"),
            ("log\n10%\r\x1b[K20%", "log\n20%"),
            ("50%\r", "50%"),
            ("50%\r\r\nnext", "50%\nnext"),
            ("N\x08NA\x08A", "NA"),
            ("a\n\x08\x08b", "a\nb"),
        ] {
            assert_eq!(replay_output(input), expected, "{input:?}");
        }
    }

    #[test]
    fn keeps_text_before_a_carriage_return_outside_command_output() {
        assert_eq!(strip_ansi("rm -rf x \rls\r\n"), "rm -rf x \nls\n");
    }

    #[test]
    fn expands_tabs_to_stops() {
        assert_eq!(strip_ansi("\ta\tbcd\te"), "    a   bcd e");
        assert_eq!(strip_ansi("日\tx\n\ty"), "日  x\n    y");
        assert_eq!(strip_ansi("abc\t\x08\x08\tx"), "ab  x");
    }
}
