//! A program in a terminal of its own: what it writes becomes a screen of cells, and what the person types goes to it.
//! The window that draws the screen is `view::terminal`.

use std::{
    collections::HashMap,
    path::Path,
    sync::{Arc, Mutex, MutexGuard, Once, PoisonError},
    thread,
    time::{Duration, Instant},
};

use alacritty_terminal::{
    Term,
    event::{Event, EventListener, WindowSize},
    event_loop::{EventLoop, EventLoopSender, Msg},
    grid::{Dimensions, Scroll},
    index::{Point, Side},
    selection::{Selection, SelectionType},
    sync::FairMutex,
    term::{Config, TermMode, viewport_to_point},
    tty,
};
use anyhow::{Context as _, Result};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

#[cfg(unix)]
use rustix::process::{Pid, Signal, kill_process_group};

#[cfg(unix)]
use crate::{platform, ssh::libc};

/// Lines above the screen that can be scrolled back to.
const HISTORY: usize = 5_000;
/// A program that was asked to end gets this long.
const TIME_TO_END: Duration = Duration::from_secs(2);

/// The programs that have not ended, so that none stays behind when Swale quits.
static RUNNING: Mutex<Vec<u32>> = Mutex::new(Vec::new());

#[derive(Clone)]
pub struct Listener {
    events: UnboundedSender<Event>,
    program: u32,
}

impl EventListener for Listener {
    fn send_event(&self, event: Event) {
        if matches!(event, Event::ChildExit(_)) {
            // Its number can soon belong to another program.
            forget(self.program);
        }
        // Nobody listens any more when the window is closing.
        _ = self.events.send(event);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Size {
    pub columns: usize,
    pub lines: usize,
}

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.lines
    }

    fn screen_lines(&self) -> usize {
        self.lines
    }

    fn columns(&self) -> usize {
        self.columns
    }
}

impl From<Size> for WindowSize {
    fn from(size: Size) -> Self {
        // Only programs that draw pictures ask how large a cell is.
        Self { num_cols: size.columns as u16, num_lines: size.lines as u16, cell_width: 1, cell_height: 1 }
    }
}

pub struct Program<'a> {
    pub file: &'a Path,
    pub arguments: Vec<String>,
    pub folder: &'a Path,
    /// Beside what Swale itself was started with.
    pub environment: HashMap<String, String>,
}

/// Dropping it ends the program.
pub struct Terminal {
    screen: Arc<FairMutex<Term<Listener>>>,
    input: EventLoopSender,
    size: Size,
    program: u32,
}

impl Terminal {
    pub fn start(program: Program, size: Size) -> Result<(Self, UnboundedReceiver<Event>)> {
        let could_not_start = || said!("Could not start %{file}", file = program.file.display());
        let file = program.file.to_str().context(said!("The path is not readable text"))?;
        let mut environment = program.environment;
        environment.insert("TERM".into(), "xterm-256color".into());
        environment.insert("COLORTERM".into(), "truecolor".into());
        let options = tty::Options {
            shell: Some(tty::Shell::new(file.to_owned(), program.arguments)),
            working_directory: Some(program.folder.to_owned()),
            // Its last words say why it ended.
            drain_on_exit: true,
            env: environment,
            #[cfg(windows)]
            escape_args: true,
        };
        let pty = tty::new(&options, size.into(), 0).with_context(could_not_start)?;
        let program = number_of(&pty);
        end_at_exit(program);
        let (sender, events) = unbounded_channel();
        let listener = Listener { events: sender, program };
        let config = Config { scrolling_history: HISTORY, ..Config::default() };
        let screen = Arc::new(FairMutex::new(Term::new(config, &size, listener.clone())));
        let event_loop =
            EventLoop::new(screen.clone(), listener, pty, true, false).with_context(could_not_start)?;
        let input = event_loop.channel();
        event_loop.spawn();
        Ok((Self { screen, input, size, program }, events))
    }

    /// For drawing. The program waits while this is held.
    pub fn with_screen<T>(&self, read: impl FnOnce(&Term<Listener>) -> T) -> T {
        read(&self.screen.lock())
    }

    pub fn write(&self, bytes: impl Into<Vec<u8>>) {
        let bytes = bytes.into();
        // Zero bytes would stop it from listening.
        if !bytes.is_empty() {
            _ = self.input.send(Msg::Input(bytes.into()));
        }
    }

    /// What the person typed. It brings the end back on screen.
    pub fn type_in(&self, bytes: impl Into<Vec<u8>>) {
        let mut screen = self.screen.lock();
        screen.selection = None;
        screen.scroll_display(Scroll::Bottom);
        drop(screen);
        self.write(bytes);
    }

    /// Marked as pasted where the program knows that, so a line break in it sends nothing.
    pub fn paste(&self, text: &str) {
        let knows_pasting = self.screen.lock().mode().contains(TermMode::BRACKETED_PASTE);
        self.type_in(if knows_pasting {
            // Nothing in the text can end the paste early.
            format!("\x1b[200~{}\x1b[201~", text.replace('\x1b', ""))
        } else {
            text.replace("\r\n", "\r").replace('\n', "\r")
        });
    }

    pub fn resize(&mut self, size: Size) {
        if self.size == size {
            return;
        }
        self.size = size;
        self.screen.lock().resize(size);
        _ = self.input.send(Msg::Resize(size.into()));
    }

    pub fn size(&self) -> Size {
        self.size
    }

    /// Up is positive.
    pub fn scroll(&self, lines: i32, column: usize, line: usize) {
        let mut screen = self.screen.lock();
        let mode = *screen.mode();
        let times = lines.unsigned_abs() as usize;
        if mode.intersects(TermMode::MOUSE_MODE) && mode.contains(TermMode::SGR_MOUSE) {
            let button = if lines > 0 { 64 } else { 65 };
            drop(screen);
            self.write(format!("\x1b[<{button};{};{}M", column + 1, line + 1).repeat(times));
        } else if mode.contains(TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL) {
            drop(screen);
            self.write(if lines > 0 { "\x1bOA" } else { "\x1bOB" }.repeat(times));
        } else {
            screen.scroll_display(Scroll::Delta(lines));
        }
    }

    pub fn uses_application_keys(&self) -> bool {
        self.screen.lock().mode().contains(TermMode::APP_CURSOR)
    }

    pub fn select_from(&self, cell: Point<usize>, side: Side) {
        let mut screen = self.screen.lock();
        let place = viewport_to_point(screen.grid().display_offset(), cell);
        screen.selection = Some(Selection::new(SelectionType::Simple, place, side));
    }

    pub fn select_to(&self, cell: Point<usize>, side: Side) {
        let mut screen = self.screen.lock();
        let place = viewport_to_point(screen.grid().display_offset(), cell);
        if let Some(selection) = &mut screen.selection {
            selection.update(place, side);
        }
    }

    pub fn selected_text(&self) -> Option<String> {
        self.screen.lock().selection_to_string().filter(|text| !text.is_empty())
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        _ = self.input.send(Msg::Shutdown);
        let program = self.program;
        if forget(program) {
            // The window does not wait for it.
            thread::spawn(move || end(&[program]));
        }
    }
}

fn running() -> MutexGuard<'static, Vec<u32>> {
    RUNNING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether it was still among the running ones.
fn forget(program: u32) -> bool {
    let mut running = running();
    let place = running.iter().position(|&other| other == program);
    place.map(|place| running.swap_remove(place)).is_some()
}

fn end_at_exit(program: u32) {
    static HANDLER: Once = Once::new();
    HANDLER.call_once(|| {
        #[cfg(unix)]
        // SAFETY: the handler is a plain function that lives as long as the process and does not panic.
        unsafe {
            libc::atexit(end_all)
        };
    });
    running().push(program);
}

#[cfg(unix)]
extern "C" fn end_all() {
    let programs = std::mem::take(&mut *running());
    if !programs.is_empty() {
        end(&programs);
    }
}

#[cfg(unix)]
fn number_of(pty: &tty::Pty) -> u32 {
    pty.child().id()
}

/// Windows ends the programs of a terminal along with it.
#[cfg(windows)]
fn number_of(_: &tty::Pty) -> u32 {
    0
}

#[cfg(windows)]
fn end(_: &[u32]) {}

/// Asks the programs and everything they started to end, and then makes them. Each has a group of its own, because it
/// is the first one in its terminal.
#[cfg(unix)]
fn end(programs: &[u32]) {
    let tell = |signal| {
        for program in programs.iter().filter_map(|&program| Pid::from_raw(program as i32)) {
            // One that is gone needs nothing.
            _ = kill_process_group(program, signal);
        }
    };
    tell(Signal::HUP);
    let deadline = Instant::now() + TIME_TO_END;
    while Instant::now() < deadline && programs.iter().any(|&program| platform::is_running(program)) {
        thread::sleep(Duration::from_millis(20));
    }
    // Also what a program left behind when it ended.
    tell(Signal::KILL);
}

/// Modifiers and the name of a key, as the window gives them.
#[derive(Clone, Copy, Debug, Default)]
pub struct Key<'a> {
    pub name: &'a str,
    /// What it types, with Shift and Alt.
    pub text: Option<&'a str>,
    pub control: bool,
    pub alt: bool,
    pub shift: bool,
}

/// What a terminal sends for a key. None for keys that mean nothing there.
pub fn bytes_of(key: Key, uses_application_keys: bool) -> Option<Vec<u8>> {
    let arrow = |letter: char| {
        let modifiers = 1 + u8::from(key.shift) + 2 * u8::from(key.alt) + 4 * u8::from(key.control);
        match (modifiers, uses_application_keys) {
            (1, true) => format!("\x1bO{letter}"),
            (1, false) => format!("\x1b[{letter}"),
            _ => format!("\x1b[1;{modifiers}{letter}"),
        }
    };
    let sequence = match key.name {
        // A line break that does not send, as Claude Code sets it up in other terminals.
        "enter" if key.shift || key.alt => "\x1b\r".into(),
        "enter" => "\r".into(),
        "tab" if key.shift => "\x1b[Z".into(),
        "tab" => "\t".into(),
        "escape" => "\x1b".into(),
        "backspace" if key.alt => "\x1b\x7f".into(),
        "backspace" => "\x7f".into(),
        "delete" => "\x1b[3~".into(),
        "up" => arrow('A'),
        "down" => arrow('B'),
        "right" => arrow('C'),
        "left" => arrow('D'),
        "home" => arrow('H'),
        "end" => arrow('F'),
        "pageup" => "\x1b[5~".into(),
        "pagedown" => "\x1b[6~".into(),
        "space" if key.control => "\0".into(),
        // AltGr counts as control and alt on Windows, and still writes.
        letter if key.control && !key.alt => {
            let letter = letter.bytes().next().filter(|_| letter.len() == 1)?;
            // `a` to `z` and `[ \ ] _` have a control character.
            return matches!(letter, b'a'..=b'z' | b'['..=b']' | b'_').then(|| vec![letter & 0x1f]);
        }
        _ => key.text?.to_owned(),
    };
    Some(sequence.into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_become_what_a_terminal_sends() {
        let sent = |key: Key| bytes_of(key, false).map(|bytes| String::from_utf8(bytes).unwrap());
        let key = |name| Key { name, ..Key::default() };
        assert_eq!(sent(key("enter")).as_deref(), Some("\r"));
        assert_eq!(sent(Key { shift: true, ..key("enter") }).as_deref(), Some("\x1b\r"));
        assert_eq!(sent(key("up")).as_deref(), Some("\x1b[A"));
        assert_eq!(sent(Key { alt: true, ..key("left") }).as_deref(), Some("\x1b[1;3D"));
        assert_eq!(bytes_of(key("up"), true).unwrap(), b"\x1bOA");
        assert_eq!(sent(Key { control: true, ..key("c") }).as_deref(), Some("\x03"));
        // Alt+Q writes this on a Turkish keyboard.
        assert_eq!(sent(Key { alt: true, text: Some("@"), ..key("q") }).as_deref(), Some("@"));
        assert_eq!(sent(Key { text: Some("ğ"), ..key("ğ") }).as_deref(), Some("ğ"));
        assert_eq!(sent(key("f13")), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_program_gets_what_is_typed_and_its_answer_is_on_the_screen() {
        let program = Program {
            file: Path::new("/bin/sh"),
            arguments: vec!["-c".into(), "read line; echo \"$GREETING $line\"".into()],
            folder: Path::new("/"),
            environment: HashMap::from([("GREETING".into(), "Hello".into())]),
        };
        let (terminal, mut events) = Terminal::start(program, Size { columns: 40, lines: 5 }).unwrap();
        terminal.paste("Swale");
        terminal.type_in("\r");
        // The thread that reads the program sends this at its end.
        while !matches!(events.blocking_recv(), Some(Event::Exit) | None) {}
        terminal.select_from(Point::new(0, alacritty_terminal::index::Column(0)), Side::Left);
        terminal.select_to(Point::new(4, alacritty_terminal::index::Column(39)), Side::Right);
        let text = terminal.selected_text().unwrap();
        assert!(text.contains("Hello Swale"), "{text:?}");
    }

    #[cfg(unix)]
    #[test]
    fn nothing_of_a_program_stays_behind_even_when_it_does_not_listen() {
        let noted = std::env::temp_dir().join(format!("swale-terminal-end-{}", std::process::id()));
        // Both ignore the request to end.
        let script = format!("trap '' HUP; sleep 60 & echo $$ $! > '{}'; wait", noted.display());
        let program = Program {
            file: Path::new("/bin/sh"),
            arguments: vec!["-c".into(), script],
            folder: Path::new("/"),
            environment: HashMap::new(),
        };
        let (terminal, _events) = Terminal::start(program, Size { columns: 40, lines: 5 }).unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        let programs = loop {
            let text = std::fs::read_to_string(&noted).unwrap_or_default();
            let programs: Vec<u32> = text.split_whitespace().map(|number| number.parse().unwrap()).collect();
            if programs.len() == 2 {
                break programs;
            }
            assert!(Instant::now() < deadline, "it did not start");
            thread::sleep(Duration::from_millis(20));
        };
        assert!(programs.iter().all(|&program| platform::is_running(program)));
        drop(terminal);
        while programs.iter().any(|&program| platform::is_running(program)) {
            assert!(Instant::now() < deadline, "{programs:?} goes on");
            thread::sleep(Duration::from_millis(20));
        }
        std::fs::remove_file(noted).unwrap();
    }
}
