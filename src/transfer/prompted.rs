//! Runs a program that asks for a password on its terminal, and types it there. The password is then in no
//! argument, no environment variable and no file.

use std::{
    ffi::OsStr,
    fs::File,
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd as _, FromRawFd as _, OwnedFd},
        unix::process::CommandExt as _,
    },
    process::{Child, Command, Stdio},
    ptr, thread,
    time::Duration,
};

use anyhow::{Context as _, Result, bail};

const CHECK_INTERVAL: Duration = Duration::from_millis(50);
const MAX_MESSAGE_BYTES: u64 = 64 * 1024;

/// Three functions of the system's C library, too few for a dependency.
mod libc {
    use std::ffi::{c_char, c_int, c_ulong, c_void};

    /// Makes a terminal the one that `/dev/tty` means.
    #[cfg(target_os = "macos")]
    pub const TIOCSCTTY: c_ulong = 0x2000_7461;
    #[cfg(target_os = "linux")]
    pub const TIOCSCTTY: c_ulong = 0x540E;

    unsafe extern "C" {
        pub fn openpty(
            main: *mut c_int,
            program: *mut c_int,
            name: *mut c_char,
            settings: *const c_void,
            size: *const c_void,
        ) -> c_int;
        pub fn setsid() -> c_int;
        pub fn ioctl(file: c_int, request: c_ulong, ...) -> c_int;
    }
}

/// Large data on its way to or from a program, so it is never in a file that others could read.
pub enum Pipe<'a> {
    None,
    /// Takes what the program writes. When this fails the program ends, and `run` fails with its error.
    Output(&'a mut (dyn Write + Send)),
    Input(&'a mut (dyn Read + Send)),
}

/// Blocks until the program ends, and fails with what it wrote as an error. `is_stopped` is asked often.
pub fn run(
    program: &OsStr,
    arguments: &[String],
    password: Option<&str>,
    pipe: Pipe<'_>,
    mut is_stopped: impl FnMut() -> bool,
) -> Result<()> {
    let (main, terminal) = open_terminal().context(said!("Could not open a terminal for the program"))?;
    let terminal_number = terminal.as_raw_fd();
    let mut command = Command::new(program);
    command.args(arguments).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
    match pipe {
        Pipe::None => {}
        Pipe::Output(_) => _ = command.stdout(Stdio::piped()),
        Pipe::Input(_) => _ = command.stdin(Stdio::piped()),
    }
    // Settings such as PGPASSWORD or PGOPTIONS would change what the program does.
    command.env_clear();
    for name in ["PATH", "HOME", "TMPDIR"] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    command.env("LC_ALL", "C");
    // SAFETY: only calls functions that are allowed between fork and exec, with a file that is open there.
    unsafe {
        command.pre_exec(move || {
            if libc::setsid() == -1 || libc::ioctl(terminal_number, libc::TIOCSCTTY, 0) == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child =
        command.spawn().with_context(|| said!("Could not start %{program}", program = program.display()))?;
    // Reading from the main side ends only when nobody has the other one.
    drop(terminal);
    let answering = thread::spawn({
        let password = password.map(str::to_owned);
        move || answer_prompt(main, password)
    });
    let errors = child.stderr.take().context(said!("The program has no error output"))?;
    let reading = thread::spawn(move || {
        let mut text = Vec::new();
        let mut errors = errors;
        // The rest is read too, so the program does not wait for it.
        _ = (&mut errors).take(MAX_MESSAGE_BYTES).read_to_end(&mut text);
        _ = io::copy(&mut errors, &mut io::sink());
        String::from_utf8_lossy(&text).into_owned()
    });
    let (input, output) = (child.stdin.take(), child.stdout.take());
    let (status, piped) = thread::scope(|scope| {
        // Each end closes with its thread, which ends the program when the other side is broken.
        let piping = scope.spawn(move || match (pipe, input, output) {
            (Pipe::Output(target), _, Some(mut output)) => io::copy(&mut output, target).map(drop),
            (Pipe::Input(source), Some(mut input), _) => match io::copy(source, &mut input) {
                // The program ended before it read everything, and says why itself.
                Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
                copied => copied.map(drop),
            },
            _ => Ok(()),
        });
        let status = wait(&mut child, &mut is_stopped);
        (status, piping.join().unwrap_or_else(|_| Err(io::Error::other(tr!("The copy ended early")))))
    });
    _ = answering.join();
    let message = reading.join().unwrap_or_default();
    piped?;
    match status? {
        Some(status) if status.success() => Ok(()),
        Some(_) if message.trim().is_empty() => {
            bail!(said!("%{program} failed without saying why", program = program.display()))
        }
        Some(_) => bail!("{}", message.trim()),
        None => bail!(said!("Stopped")),
    }
}

/// None when it was stopped.
fn wait(child: &mut Child, is_stopped: &mut dyn FnMut() -> bool) -> Result<Option<std::process::ExitStatus>> {
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Some(status));
        }
        if is_stopped() {
            child.kill()?;
            child.wait()?;
            return Ok(None);
        }
        thread::sleep(CHECK_INTERVAL);
    }
}

fn open_terminal() -> io::Result<(File, OwnedFd)> {
    let (mut main, mut terminal) = (-1, -1);
    // SAFETY: both numbers are written before they are used, and the other arguments may be null.
    let opened =
        unsafe { libc::openpty(&mut main, &mut terminal, ptr::null_mut(), ptr::null(), ptr::null()) };
    if opened == -1 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: openpty just opened them, and nothing else owns them.
    Ok(unsafe { (File::from_raw_fd(main), OwnedFd::from_raw_fd(terminal)) })
}

/// Types the password at the first prompt. A second prompt means it was wrong, and gets an empty answer, so the
/// program ends by itself.
fn answer_prompt(mut main: File, mut password: Option<String>) {
    let mut seen = Vec::new();
    let mut buffer = [0; 256];
    while let Ok(read) = main.read(&mut buffer) {
        if read == 0 {
            return;
        }
        seen.extend_from_slice(&buffer[..read]);
        let is_prompt = String::from_utf8_lossy(&seen).to_lowercase().contains("password");
        if is_prompt && seen.ends_with(b": ") {
            seen.clear();
            let answer = format!("{}\n", password.take().unwrap_or_default());
            if main.write_all(answer.as_bytes()).is_err() {
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Asks like the database tools do: on the terminal, without echo.
    const ASKS: &str = r#"printf 'Password: ' > /dev/tty; read -r answer < /dev/tty
        [ "$answer" = "s3cret word" ] || { echo "wrong password" >&2; exit 1; }"#;

    fn run_shell(script: &str, password: Option<&str>) -> Result<()> {
        run(OsStr::new("/bin/sh"), &["-c".into(), script.into()], password, Pipe::None, || false)
    }

    #[test]
    fn types_the_password_at_the_prompt() {
        run_shell(ASKS, Some("s3cret word")).unwrap();
        assert_eq!(run_shell(ASKS, Some("other")).unwrap_err().to_string(), "wrong password");
        assert_eq!(run_shell(ASKS, None).unwrap_err().to_string(), "wrong password");
    }

    #[test]
    fn data_goes_through_without_a_file() {
        let run_shell = |script: &str, pipe: Pipe| {
            run(OsStr::new("/bin/sh"), &["-c".into(), script.into()], None, pipe, || false)
        };
        let mut output = Vec::new();
        run_shell("echo written", Pipe::Output(&mut output)).unwrap();
        assert_eq!(output, b"written\n");
        run_shell("[ $(wc -c) -eq 100000 ]", Pipe::Input(&mut vec![b'a'; 100_000].as_slice())).unwrap();
        let refused =
            run_shell("echo too few >&2; exit 1", Pipe::Input(&mut vec![b'a'; 1_000_000].as_slice()));
        assert_eq!(refused.unwrap_err().to_string(), "too few");

        /// As a record that is full.
        struct Full;
        impl Write for Full {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::Error::other("full"))
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        // It would write forever.
        assert_eq!(run_shell("yes", Pipe::Output(&mut Full)).unwrap_err().to_string(), "full");
    }

    #[test]
    fn stops_a_program_that_hangs() {
        let mut checks = 0;
        let stopped = run(OsStr::new("/bin/sleep"), &["30".into()], None, Pipe::None, || {
            checks += 1;
            checks > 2
        });
        assert_eq!(stopped.unwrap_err().to_string(), "Stopped");
    }
}
