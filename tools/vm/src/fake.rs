//! A scripted [`Runner`] for the tests: it records every command and
//! answers from a closure, so the code above it is tested without QEMU.

use std::cell::RefCell;
use std::fs;
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use rakitra_testkit::PrivateDir;

use crate::exec::{Cmd, ExecError, Output, Process, Runner};
use crate::tools::Tools;

/// Every host program the harness looks for.
pub(crate) const TOOLS: [&str; 6] = [
    "curl",
    "sha512sum",
    "qemu-img",
    "qemu-system-x86_64",
    "ssh",
    "ssh-keygen",
];

/// A private directory with an empty file for every host program, and
/// [`Tools`] that finds them there.
pub(crate) fn fake_tools() -> (PrivateDir, Tools) {
    let dir = rakitra_testkit::private_dir().unwrap();
    for tool in TOOLS {
        fs::write(dir.path().join(tool), "").unwrap();
    }
    let tools = Tools::in_dirs(vec![dir.path().to_owned()]);
    (dir, tools)
}

type Answer = Box<dyn FnMut(&Cmd) -> Result<Output, ExecError>>;

/// What a background process started by [`FakeRunner`] does.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Life {
    /// It keeps running, whatever happens.
    #[default]
    Runs,
    /// It exits once waited for, like a VM that powers off.
    PowersOff,
    /// It has already exited, like a QEMU that failed to start the VM.
    Exited,
}

/// What a background process started by [`FakeRunner`] does and saw.
#[derive(Debug, Default)]
pub(crate) struct FakeState {
    /// How it behaves.
    pub(crate) life: Life,
    /// `has_exited` fails with this many errors first.
    pub(crate) state_errors: u32,
    /// Whether `kill` was called.
    pub(crate) killed: bool,
    /// Whether the process was dropped, which kills a real one.
    pub(crate) dropped: bool,
    /// The timeouts `wait` was given.
    pub(crate) waits: Vec<Duration>,
}

/// The scripted runner.
pub(crate) struct FakeRunner {
    answer: Answer,
    /// Every command [`Runner::run`] got, in order.
    pub(crate) calls: Vec<Cmd>,
    /// Every command [`Runner::start`] got, with its log.
    pub(crate) started: Vec<(Cmd, std::path::PathBuf)>,
    /// The timeouts [`Runner::run`] got, in order.
    pub(crate) timeouts: Vec<Duration>,
    /// Every pause.
    pub(crate) pauses: Vec<Duration>,
    /// The state of the processes started, shared with them.
    pub(crate) process: Rc<RefCell<FakeState>>,
    /// When set, [`Runner::start`] fails.
    pub(crate) start_fails: bool,
}

impl FakeRunner {
    /// A runner where every program succeeds without output.
    pub(crate) fn silent() -> Self {
        Self::new(|_| Ok(ok("")))
    }

    pub(crate) fn new(answer: impl FnMut(&Cmd) -> Result<Output, ExecError> + 'static) -> Self {
        Self {
            answer: Box::new(answer),
            calls: Vec::new(),
            started: Vec::new(),
            timeouts: Vec::new(),
            pauses: Vec::new(),
            process: Rc::new(RefCell::new(FakeState::default())),
            start_fails: false,
        }
    }
}

impl Runner for FakeRunner {
    fn run(&mut self, cmd: &Cmd, timeout: Duration) -> Result<Output, ExecError> {
        self.calls.push(cmd.clone());
        self.timeouts.push(timeout);
        (self.answer)(cmd)
    }

    fn start(&mut self, cmd: &Cmd, log: &Path) -> Result<Box<dyn Process>, ExecError> {
        self.started.push((cmd.clone(), log.to_owned()));
        if self.start_fails {
            return Err(ExecError::NotAbsolute {
                program: cmd.program().to_owned(),
            });
        }
        Ok(Box::new(FakeProcess(Rc::clone(&self.process))))
    }

    fn pause(&mut self, pause: Duration) {
        self.pauses.push(pause);
    }
}

struct FakeProcess(Rc<RefCell<FakeState>>);

impl Drop for FakeProcess {
    fn drop(&mut self) {
        self.0.borrow_mut().dropped = true;
    }
}

impl Process for FakeProcess {
    fn has_exited(&mut self) -> Result<bool, ExecError> {
        let mut state = self.0.borrow_mut();
        if state.state_errors > 0 {
            state.state_errors = state.state_errors.saturating_sub(1);
            return Err(ExecError::NotAbsolute {
                program: "fake".into(),
            });
        }
        Ok(state.life == Life::Exited)
    }

    fn wait(&mut self, timeout: Duration) -> Result<bool, ExecError> {
        let mut state = self.0.borrow_mut();
        state.waits.push(timeout);
        Ok(state.life != Life::Runs)
    }

    fn kill(&mut self) -> Result<(), ExecError> {
        self.0.borrow_mut().killed = true;
        Ok(())
    }
}

/// An output with code 0 and `stdout`.
pub(crate) fn ok(stdout: &str) -> Output {
    Output {
        code: Some(0),
        stdout: stdout.as_bytes().to_vec(),
        stderr: vec![],
    }
}

/// An output with `code` and `stderr`.
pub(crate) fn failed(code: i32, stderr: &str) -> Output {
    Output {
        code: Some(code),
        stdout: vec![],
        stderr: stderr.as_bytes().to_vec(),
    }
}

/// What a successful `curl --output PATH` leaves behind.
pub(crate) fn curl_writes(cmd: &Cmd) -> Output {
    let argv = cmd.argv();
    let at = argv.iter().position(|arg| arg == "--output");
    if let Some(path) = at.and_then(|at| argv.get(at.saturating_add(1))) {
        fs::write(path, "downloaded").unwrap();
    }
    ok("")
}

/// [`with_vm_host`] with a `curl` that always works.
pub(crate) fn with_vm<R>(
    answer: impl FnMut(&str, usize) -> Result<Output, ExecError> + 'static,
    body: impl FnOnce(&mut crate::guest::Vm<'_>) -> R,
) -> (R, Vec<String>) {
    with_vm_host(answer, |cmd| Ok(curl_writes(cmd)), body)
}

/// Boots a [`Vm`] on a fake host and runs `body` on it.
///
/// `answer` gets every command line sent to the VM after the boot, with its
/// index counted from zero, and says what the VM did. Returns what `body`
/// returned and every command line the VM got after the boot.
pub(crate) fn with_vm_host<R>(
    mut answer: impl FnMut(&str, usize) -> Result<Output, ExecError> + 'static,
    mut curl: impl FnMut(&Cmd) -> Result<Output, ExecError> + 'static,
    body: impl FnOnce(&mut crate::guest::Vm<'_>) -> R,
) -> (R, Vec<String>) {
    use crate::guest::{Accel, Boot, Spec, Timeouts, Vm};
    use std::cell::Cell;

    let (tools_dir, tools) = fake_tools();
    let run_dir = rakitra_testkit::private_dir().unwrap();
    let log = rakitra_testkit::private_dir().unwrap();
    let live = Rc::new(Cell::new(false));
    let seen = Rc::new(RefCell::new(Vec::<String>::new()));
    let (live_in, seen_in) = (Rc::clone(&live), Rc::clone(&seen));
    let mut runner = FakeRunner::new(move |cmd: &Cmd| {
        let program = cmd.program().file_name().unwrap().to_str().unwrap();
        if program == "ssh-keygen" {
            let path = std::path::PathBuf::from(cmd.argv().last().unwrap());
            fs::write(
                &path,
                "-----BEGIN OPENSSH PRIVATE KEY-----\nAAAA\n-----END OPENSSH PRIVATE KEY-----\n",
            )
            .unwrap();
            fs::write(path.with_extension("pub"), "ssh-ed25519 AAAA rakitra-vm\n").unwrap();
        }
        if program == "curl" {
            return curl(cmd);
        }
        if !live_in.get() || program != "ssh" {
            return Ok(ok(""));
        }
        let typed = cmd.argv().last().unwrap().to_string_lossy().into_owned();
        let index = seen_in.borrow().len();
        seen_in.borrow_mut().push(typed.clone());
        answer(&typed, index)
    });
    // The guest's `poweroff` ends QEMU.
    runner.process.borrow_mut().life = Life::PowersOff;
    let boot = Boot {
        image: Path::new("/images/base.qcow2"),
        run_dir: run_dir.path(),
        log_dir: log.path(),
        spec: Spec::default(),
        timeouts: Timeouts::for_accel(Accel::Kvm),
    };
    let result = {
        let mut vm = Vm::boot(&mut runner, &tools, &boot).unwrap();
        live.set(true);
        body(&mut vm)
    };
    drop(tools_dir);
    let lines = seen.borrow().clone();
    (result, lines)
}

/// An error a fake host gives where the program cannot even be run.
pub(crate) fn unrunnable() -> ExecError {
    ExecError::NotAbsolute {
        program: "ssh".into(),
    }
}
