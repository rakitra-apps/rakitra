use std::fs::File;
use std::io::Cursor;

use super::*;

fn line(text: &str) -> Answer {
    Answer::Line(text.to_owned())
}

fn hidden(bytes: &[u8]) -> io::Result<Answer> {
    read_hidden(&mut Cursor::new(bytes))
}

fn visible(bytes: &[u8]) -> io::Result<Answer> {
    read_line(&mut Cursor::new(bytes))
}

#[test]
fn a_line_loses_its_end() {
    let cases: [(&[u8], Answer); 7] = [
        (b"abc\n", line("abc")),
        (b"abc\r\n", line("abc")),
        (b"abc", line("abc")),
        (b"\n", line("")),
        (b"\r\n", line("")),
        (b"a\rb\n", line("a\rb")),
        (b"", Answer::End),
    ];
    for (bytes, answer) in cases {
        assert_eq!(visible(bytes).unwrap(), answer, "{bytes:?}");
    }
}

#[test]
fn lines_are_read_one_at_a_time() {
    let mut input = Cursor::new(&b"one\ntwo\n"[..]);

    let answers = [
        read_line(&mut input).unwrap(),
        read_line(&mut input).unwrap(),
        read_line(&mut input).unwrap(),
    ];

    assert_eq!(answers, [line("one"), line("two"), Answer::End]);
}

#[test]
fn a_line_is_capped_and_must_be_utf8() {
    let longest = "a".repeat(MAX_ANSWER);
    let over = "a".repeat(MAX_ANSWER + 1);

    assert_eq!(
        visible(format!("{longest}\r\n").as_bytes()).unwrap(),
        line(&longest)
    );
    assert_eq!(visible(longest.as_bytes()).unwrap(), line(&longest));
    for bytes in [
        format!("{over}\n").into_bytes(),
        over.clone().into_bytes(),
        format!("{longest}aa\n").into_bytes(),
        b"\xff\n".to_vec(),
    ] {
        let error = visible(&bytes).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }
}

#[test]
fn a_hidden_answer_ends_at_enter_or_the_end_of_input() {
    let cases: [(&[u8], Answer); 6] = [
        (b"pw\r", line("pw")),
        (b"pw\n", line("pw")),
        (b"pw\rrest", line("pw")),
        (b"pw", line("pw")),
        (b"\r", line("")),
        (b"", Answer::End),
    ];
    for (bytes, answer) in cases {
        assert_eq!(hidden(bytes).unwrap(), answer, "{bytes:?}");
    }
}

#[test]
fn the_escape_sequences_of_keys_are_no_part_of_a_hidden_answer() {
    let cases: [(&[u8], Answer); 12] = [
        // Arrows, Home and End, as CSI and as SS3.
        (b"p\x1b[Dw\r", line("pw")),
        (b"\x1b[Apw\x1b[B\r", line("pw")),
        (b"p\x1bOHw\x1bOF\r", line("pw")),
        // Parameters before the final byte: Ctrl-Right, Delete.
        (b"p\x1b[1;5Cw\x1b[3~\r", line("pw")),
        // An Alt chord and a lone Escape.
        (b"p\x1bxw\r", line("pw")),
        ("p\x1bé w\r".as_bytes(), line("pé w")),
        // A control key still acts within a sequence, and ends it.
        (b"p\x1b[\x03", Answer::Interrupted),
        (b"p\x1b\rw", line("p")),
        (b"p\x1b[1\x7fw\r", line("w")),
        (b"p\x1b\x1bw\r", line("p")),
        (b"\x1b[A", Answer::End),
        (b"pw\x1b[", line("pw")),
    ];
    for (bytes, answer) in cases {
        assert_eq!(hidden(bytes).unwrap(), answer, "{bytes:?}");
    }
}

#[test]
fn control_keys_edit_or_stop_a_hidden_answer() {
    let cases: [(&[u8], Answer); 17] = [
        (b"\x03", Answer::Interrupted),
        (b"pw\x1c\r", Answer::Interrupted),
        (b"pw\x03\r", Answer::Interrupted),
        (b"\x04", Answer::End),
        (b"\x04pw\r", Answer::End),
        (b"p\x04w\r", line("pw")),
        (b"pwx\x7f\r", line("pw")),
        (b"pwx\x08\r", line("pw")),
        (b"\x7f\x08pw\r", line("pw")),
        ("pé\x7f\r".as_bytes(), line("p")),
        ("p🚀\x7fw\r".as_bytes(), line("pw")),
        (b"wrong\x15pw\r", line("pw")),
        (b"p\x00\x01\x1b\x1f\x1aw\r", line("pw")),
        (b"\x1b\x07\x0c\x0b\x16\x17\x18\x19\r", line("")),
        (b"p\tw\r", line("p\tw")),
        (b"p\x09\x0aw", line("p\t")),
        (b"\x1b\x04\r", Answer::End),
    ];
    for (bytes, answer) in cases {
        assert_eq!(hidden(bytes).unwrap(), answer, "{bytes:?}");
    }
}

#[test]
fn a_hidden_answer_is_capped_and_must_be_utf8() {
    let longest = "a".repeat(MAX_ANSWER);

    assert_eq!(
        hidden(format!("{longest}\r").as_bytes()).unwrap(),
        line(&longest)
    );
    // Editing makes room again.
    assert_eq!(
        hidden(format!("{longest}\x7fb\r").as_bytes()).unwrap(),
        line(&format!("{}b", "a".repeat(MAX_ANSWER - 1)))
    );
    // Reading stops at the first byte past the cap.
    let mut endless = Cursor::new(format!("{longest}bcd\r").into_bytes());
    assert!(read_hidden(&mut endless).is_err());
    assert_eq!(endless.position(), u64::try_from(MAX_ANSWER + 1).unwrap());
    for bytes in [format!("{longest}b").into_bytes(), b"\xff\r".to_vec()] {
        let error = hidden(&bytes).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }
}

/// A reader that fails.
struct Broken;

impl Read for Broken {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        Err(io::ErrorKind::ConnectionReset.into())
    }
}

#[test]
fn a_failing_input_is_an_error() {
    let error = read_hidden(&mut Broken).unwrap_err();

    assert_eq!(error.kind(), io::ErrorKind::ConnectionReset);
}

#[test]
fn quiet_modes_turn_off_echo_editing_and_signals_only() {
    let all = LocalModes::all();
    let off = LocalModes::ECHO | LocalModes::ICANON | LocalModes::ISIG | LocalModes::IEXTEN;

    assert_eq!(quiet_modes(all), all - off);
    assert_eq!(quiet_modes(off), LocalModes::empty());
    assert_eq!(
        quiet_modes(LocalModes::ECHOE | LocalModes::ECHO),
        LocalModes::ECHOE
    );
}

fn not_a_tty() -> File {
    File::open("/dev/null").unwrap()
}

#[test]
fn a_visible_question_shows_its_label_and_reads_a_line() {
    let mut output = Vec::new();
    let mut terminal = Terminal::new(Cursor::new(&b"alice\n"[..]), not_a_tty(), &mut output);

    let answer = terminal.ask("Username: ", false).unwrap();

    assert_eq!(answer, line("alice"));
    assert_eq!(output, b"Username: ");
}

#[test]
fn a_hidden_question_needs_a_terminal() {
    let mut output = Vec::new();
    let mut terminal = Terminal::new(Cursor::new(&b"pw\n"[..]), not_a_tty(), &mut output);

    let error = terminal.ask("Password: ", true).unwrap_err();

    // Not read: a pipe or a file is never taken for a quiet terminal.
    assert_eq!(error.raw_os_error(), Some(25), "{error}");
    assert_eq!(output, b"Password: ");
}

/// An output that has gone away.
struct Closed;

impl Write for Closed {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        Err(io::ErrorKind::BrokenPipe.into())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn a_label_that_cannot_be_shown_is_an_error() {
    let mut terminal = Terminal::new(Cursor::new(&b"alice\n"[..]), not_a_tty(), Closed);

    let error = terminal.ask("Username: ", false).unwrap_err();

    assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
}

/// A new pseudo-terminal's master side. On Linux its termios calls act on
/// the pair, so the terminal's modes can be set and read through it.
fn pty() -> File {
    File::options()
        .read(true)
        .write(true)
        .open("/dev/ptmx")
        .unwrap()
}

/// The modes that matter here: local modes, VMIN and VTIME.
fn modes(tty: &File) -> (LocalModes, u8, u8) {
    let now = termios::tcgetattr(tty).unwrap();
    (
        now.local_modes,
        now.special_codes[SpecialCodeIndex::VMIN],
        now.special_codes[SpecialCodeIndex::VTIME],
    )
}

#[test]
fn a_quiet_terminal_is_restored_when_dropped() {
    let tty = pty();
    let before = modes(&tty);
    assert!(
        before
            .0
            .contains(LocalModes::ECHO | LocalModes::ICANON | LocalModes::ISIG)
    );

    let quiet = Quiet::new(tty.as_fd()).unwrap();
    assert_eq!(modes(&tty), (quiet_modes(before.0), 1, 0));
    drop(quiet);

    assert_eq!(modes(&tty), before);
}

/// Input that records the terminal's modes at each read.
struct Watched {
    bytes: Cursor<Vec<u8>>,
    tty: File,
    seen: Vec<(LocalModes, u8, u8)>,
}

impl Read for Watched {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.seen.push(modes(&self.tty));
        self.bytes.read(buf)
    }
}

impl BufRead for Watched {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        self.seen.push(modes(&self.tty));
        self.bytes.fill_buf()
    }

    fn consume(&mut self, amount: usize) {
        self.bytes.consume(amount);
    }
}

#[test]
fn a_hidden_question_is_read_quietly_and_the_terminal_restored() {
    for (typed, answer) in [(&b"pw\r"[..], line("pw")), (b"p\x03", Answer::Interrupted)] {
        let tty = pty();
        let before = modes(&tty);
        let input = Watched {
            bytes: Cursor::new(typed.to_vec()),
            tty: tty.try_clone().unwrap(),
            seen: Vec::new(),
        };
        let mut terminal = Terminal::new(input, tty, Vec::new());

        assert_eq!(terminal.ask("Password: ", true).unwrap(), answer);

        let quiet = (quiet_modes(before.0), 1, 0);
        assert_ne!(terminal.input.seen.len(), 0);
        assert!(
            terminal.input.seen.iter().all(|seen| *seen == quiet),
            "{typed:?}"
        );
        assert_eq!(modes(&terminal.tty), before);
        assert_eq!(terminal.output, b"Password: \n");
    }
}

#[test]
fn a_visible_question_leaves_the_terminal_as_it_is() {
    let tty = pty();
    let before = modes(&tty);
    let input = Watched {
        bytes: Cursor::new(b"ana\n".to_vec()),
        tty: tty.try_clone().unwrap(),
        seen: Vec::new(),
    };
    let mut terminal = Terminal::new(input, tty, Vec::new());

    assert_eq!(terminal.ask("Username: ", false).unwrap(), line("ana"));

    assert!(terminal.input.seen.iter().all(|seen| *seen == before));
    assert_eq!(terminal.output, b"Username: ");
}
