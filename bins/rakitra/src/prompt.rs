//! Questions to the person at the terminal ([ADR 0016]).
//!
//! A hidden answer (a password, a TOTP code) is read with the terminal's
//! echo off. The terminal is put back as it was when the answer is read,
//! when reading fails, and when the person presses `Ctrl-C`: signals are off
//! while the answer is read, so `Ctrl-C` arrives as a byte and the guard
//! that restores the terminal runs before the CLI exits.
//!
//! [ADR 0016]: https://github.com/rakitra-apps/rakitra/blob/develop/docs/adr/0016-cli.md#prompt-dan-secret

use std::io::{self, BufRead, Read, Write};
use std::os::fd::{AsFd, BorrowedFd};

use rustix::termios::{self, LocalModes, OptionalActions, SpecialCodeIndex, Termios};

/// The longest answer read, in bytes: a password of 1024 characters in
/// any normal form fits.
pub const MAX_ANSWER: usize = 4096;

/// What a question got.
#[derive(Debug, PartialEq, Eq)]
pub enum Answer {
    /// A line, without its end.
    Line(String),
    /// The input ended (`Ctrl-D`, or a pipe that closed) before a line.
    End,
    /// The person pressed `Ctrl-C`.
    Interrupted,
}

/// Something that can ask the person a question.
pub trait Prompt {
    /// Shows `label` and reads the answer, without echo when `hidden`.
    ///
    /// # Errors
    ///
    /// When the terminal cannot be read or set, and when the answer is
    /// longer than [`MAX_ANSWER`] bytes or not UTF-8.
    fn ask(&mut self, label: &str, hidden: bool) -> io::Result<Answer>;
}

/// The terminal: questions go to `output`, answers come from `input`, and
/// `tty`, the same terminal as `input`, is the one made quiet.
#[derive(Debug)]
pub struct Terminal<I, T, O> {
    input: I,
    tty: T,
    output: O,
}

impl<I, T, O> Terminal<I, T, O> {
    /// A terminal reading `input` from the TTY `tty` and writing `output`.
    pub const fn new(input: I, tty: T, output: O) -> Self {
        Self { input, tty, output }
    }

    /// What the terminal reads answers from, for reading it as a pipe.
    pub const fn input(&mut self) -> &mut I {
        &mut self.input
    }
}

impl<I: BufRead, T: AsFd, O: Write> Prompt for Terminal<I, T, O> {
    fn ask(&mut self, label: &str, hidden: bool) -> io::Result<Answer> {
        self.output.write_all(label.as_bytes())?;
        self.output.flush()?;
        if !hidden {
            return read_line(&mut self.input);
        }
        let answer = {
            let _quiet = Quiet::new(self.tty.as_fd())?;
            read_hidden(&mut self.input)
        };
        // The Enter was not echoed: end the line the label began.
        self.output.write_all(b"\n")?;
        self.output.flush()?;
        answer
    }
}

/// The terminal with echo, line editing and signals off, until dropped.
struct Quiet<'fd> {
    fd: BorrowedFd<'fd>,
    saved: Termios,
}

impl<'fd> Quiet<'fd> {
    fn new(fd: BorrowedFd<'fd>) -> io::Result<Self> {
        let saved = termios::tcgetattr(fd)?;
        let mut quiet = saved.clone();
        quiet.local_modes = quiet_modes(quiet.local_modes);
        quiet.special_codes[SpecialCodeIndex::VMIN] = 1;
        quiet.special_codes[SpecialCodeIndex::VTIME] = 0;
        // Flush: what was typed before the question is not the answer.
        termios::tcsetattr(fd, OptionalActions::Flush, &quiet)?;
        Ok(Self { fd, saved })
    }
}

impl Drop for Quiet<'_> {
    fn drop(&mut self) {
        // Nothing else can be done when the terminal refuses.
        let _ = termios::tcsetattr(self.fd, OptionalActions::Now, &self.saved);
    }
}

/// `modes` without echo, line editing and signals: the answer is read a
/// byte at a time, and `Ctrl-C` arrives as a byte.
#[must_use]
pub fn quiet_modes(modes: LocalModes) -> LocalModes {
    modes
        .difference(LocalModes::ECHO)
        .difference(LocalModes::ICANON)
        .difference(LocalModes::ISIG)
        .difference(LocalModes::IEXTEN)
}

/// Reads one line from `input`, with its end (`\n` or `\r\n`) removed.
///
/// # Errors
///
/// When `input` fails, and when the line is longer than [`MAX_ANSWER`]
/// bytes or not UTF-8.
pub fn read_line<R: BufRead + ?Sized>(input: &mut R) -> io::Result<Answer> {
    let mut line = Vec::new();
    input
        .take(
            u64::try_from(MAX_ANSWER)
                .unwrap_or(u64::MAX)
                .saturating_add(2),
        )
        .read_until(b'\n', &mut line)?;
    if line.is_empty() {
        return Ok(Answer::End);
    }
    if line.last() == Some(&b'\n') {
        line.pop();
        if line.last() == Some(&b'\r') {
            line.pop();
        }
    }
    finish(line)
}

/// Reads one answer typed with the terminal quiet: a byte at a time, with
/// `Backspace` and `Ctrl-U` editing it.
///
/// # Errors
///
/// When `input` fails, and when the answer is longer than [`MAX_ANSWER`]
/// bytes or not UTF-8.
pub fn read_hidden<R: Read + ?Sized>(input: &mut R) -> io::Result<Answer> {
    let mut line = Vec::new();
    let mut byte = [0_u8; 1];
    let mut escape = Escape::Off;
    loop {
        if input.read(&mut byte)? == 0 {
            return if line.is_empty() {
                Ok(Answer::End)
            } else {
                finish(line)
            };
        }
        let key = byte[0];
        // The rest of a key's escape sequence: an arrow, Home or an Alt
        // chord is no part of an answer. A control key still acts, and
        // a character beyond ASCII is typed text.
        if escape != Escape::Off && (0x20..0x7f).contains(&key) {
            escape = match (escape, key) {
                (Escape::Started, b'[') | (Escape::Sequence, 0x20..=0x3f) => Escape::Sequence,
                (Escape::Started, b'O') => Escape::Last,
                _ => Escape::Off,
            };
            continue;
        }
        escape = Escape::Off;
        match key {
            b'\r' | b'\n' => return finish(line),
            // Ctrl-C and Ctrl-\, the keys that would signal without raw mode.
            0x03 | 0x1c => return Ok(Answer::Interrupted),
            // Ctrl-D on an empty answer ends the input, as in a shell.
            0x04 if line.is_empty() => return Ok(Answer::End),
            // Backspace and Delete: drop the last character, all its bytes.
            0x08 | 0x7f => while line.pop().is_some_and(|last| last & 0xc0 == 0x80) {},
            // Ctrl-U: start again.
            0x15 => line.clear(),
            0x1b => escape = Escape::Started,
            // Any other control key, Ctrl-D within an answer included, is
            // no part of an answer; a tab may be.
            0x00..=0x08 | 0x0a..=0x1f => {}
            // The cap first: an endless input is not kept.
            _ if line.len() == MAX_ANSWER => return Err(too_long()),
            other => line.push(other),
        }
    }
}

/// Where [`read_hidden`] is in a key's escape sequence.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Escape {
    /// In none.
    Off,
    /// After `ESC`.
    Started,
    /// After `ESC [`: parameters until a final byte.
    Sequence,
    /// After `ESC O`: one more byte.
    Last,
}

/// `line` as text, when it is short enough and UTF-8.
fn finish(line: Vec<u8>) -> io::Result<Answer> {
    if line.len() > MAX_ANSWER {
        return Err(too_long());
    }
    String::from_utf8(line)
        .map(Answer::Line)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "the answer is not UTF-8"))
}

fn too_long() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("the answer is longer than {MAX_ANSWER} bytes"),
    )
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
