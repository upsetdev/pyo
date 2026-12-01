//! Steps, as a checklist: the setup scripts' `pyo:progress` block in Rust,
//! with the same marks and the same rules.
//!
//! On a terminal the step that runs ticks on one line ("→ Downloading k3s…
//! 0:12"), then stays: done ("✓ Downloaded k3s 0:12", the time once it took
//! a while), failed ("✗ Downloading k3s") or still going on its own ("●
//! Starting the dashboard"), in color unless `NO_COLOR` is set. Elsewhere
//! (piped, a CI log) there are no colors and no line drawn over: each
//! step's line comes once (not again for a step with the same line), then
//! with its time every 20 seconds while it runs, then how it ended (once
//! for steps alike).

use std::{
    io::Write,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

/// Where lines go: the terminal, or a test's buffer.
pub type Sink = Arc<Mutex<Box<dyn Write + Send>>>;

pub fn sink(to: impl Write + Send + 'static) -> Sink {
    Arc::new(Mutex::new(Box::new(to)))
}

#[derive(Clone, Copy)]
pub enum Dot {
    Green,
    Yellow,
}

/// How a step ended.
enum End<'a> {
    Ok(Option<&'a str>),
    Fail,
    Wait(Option<&'a str>),
}

#[derive(Default)]
struct State {
    /// The step that runs. Empty: none.
    msg: String,
    t0: Option<Instant>,
    /// Off a terminal: when the step's line comes next, in its seconds.
    next: u64,
    last_msg: String,
    last_done: String,
    /// The last step that started, for the state file.
    step: String,
}

#[derive(Clone)]
struct Pen {
    tty: bool,
    color: bool,
    out: Sink,
    state: Arc<Mutex<State>>,
}

pub struct Ui {
    pen: Pen,
    err: Sink,
    ticker: Mutex<Option<(Arc<AtomicBool>, JoinHandle<()>)>>,
}

/// `1:20` for 80 seconds.
pub fn time_text(seconds: u64) -> String {
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

/// What a step did, from what it was doing: "Downloading k3s…" is
/// "Downloaded k3s".
pub fn done_text(msg: &str) -> String {
    let m = msg.strip_suffix('…').unwrap_or(msg);
    let (word, rest) = match m.find(' ') {
        Some(at) => m.split_at(at),
        None => (m, ""),
    };
    let done = match word {
        "Applying" => "Applied",
        "Building" => "Built",
        "Checking" => "Checked",
        "Connecting" => "Connected",
        "Copying" => "Copied",
        "Creating" => "Created",
        "Deleting" => "Deleted",
        "Downloading" => "Downloaded",
        "Getting" => "Got",
        "Installing" => "Installed",
        "Joining" => "Joined",
        "Moving" => "Moved",
        "Removing" => "Removed",
        "Restarting" => "Restarted",
        "Setting" => "Set",
        "Starting" => "Started",
        "Stopping" => "Stopped",
        "Updating" => "Updated",
        "Waiting" => "Waited",
        other => other,
    };
    format!("{done}{rest}")
}

/// The line of a step that still runs, off a terminal: nothing when it
/// isn't due. `next` is 0 for a step that just started.
pub fn tick_line(msg: &str, last_msg: &str, seconds: u64, next: u64) -> Option<String> {
    if seconds < next {
        None
    } else if next > 0 {
        Some(format!("→ {msg} {}\n", time_text(seconds)))
    } else if msg != last_msg {
        Some(format!("→ {msg}\n"))
    } else {
        Some(String::new())
    }
}

impl Pen {
    fn paint(&self, sgr: &str, text: &str) -> String {
        if self.color {
            format!("\x1b[{sgr}m{text}\x1b[0m")
        } else {
            text.to_owned()
        }
    }

    fn put(&self, text: &str) {
        let mut out = self.out.lock().unwrap_or_else(|e| e.into_inner());
        let _ = out.write_all(text.as_bytes());
        let _ = out.flush();
    }

    fn tick(&self) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(t0) = s.t0 else { return };
        let seconds = t0.elapsed().as_secs();
        if self.tty {
            self.put(&format!(
                "\r\x1b[K{} {} {}",
                self.paint("36", "→"),
                s.msg,
                self.paint("2", &time_text(seconds))
            ));
        } else if let Some(line) = tick_line(&s.msg, &s.last_msg, seconds, s.next) {
            self.put(&line);
            s.last_msg = s.msg.clone();
            s.next = seconds + 20;
        }
    }
}

impl Ui {
    /// `tty`: lines are drawn over. `color`: with colors. Errors go to
    /// `err`.
    pub fn new(tty: bool, color: bool, out: Sink, err: Sink) -> Ui {
        Ui {
            pen: Pen {
                tty,
                color,
                out,
                state: Arc::new(Mutex::new(State::default())),
            },
            err,
            ticker: Mutex::new(None),
        }
    }

    /// The process's own: standard output and standard error.
    pub fn real(no_color: bool) -> Ui {
        use std::io::IsTerminal;
        let tty = std::io::stdout().is_terminal();
        Ui::new(
            tty,
            tty && !no_color,
            sink(std::io::stdout()),
            sink(std::io::stderr()),
        )
    }

    /// A heading.
    pub fn say(&self, text: &str) {
        self.pen
            .put(&format!("{}\n", self.pen.paint("1", &format!("→ {text}"))));
    }

    /// The last line once all went well.
    pub fn ok_line(&self, text: &str) {
        self.pen.put(&format!(
            "{}\n",
            self.pen.paint("1;32", &format!("✓ {text}"))
        ));
    }

    /// How something is.
    pub fn dot(&self, color: Dot, text: &str) {
        let sgr = match color {
            Dot::Green => "32",
            Dot::Yellow => "33",
        };
        self.pen
            .put(&format!("{} {text}\n", self.pen.paint(sgr, "●")));
    }

    /// A plain line.
    pub fn line(&self, text: &str) {
        self.pen.put(&format!("{text}\n"));
    }

    /// A plain line on standard error: a tool's own words, shown with a
    /// failure.
    pub fn err_line(&self, text: &str) {
        let mut err = self.err.lock().unwrap_or_else(|e| e.into_inner());
        let _ = writeln!(err, "{text}");
        let _ = err.flush();
    }

    /// A step starts. It ticks until it ends.
    pub fn start(&self, msg: &str) {
        self.stop_ticker();
        {
            let mut s = self.pen.state.lock().unwrap_or_else(|e| e.into_inner());
            s.msg = msg.to_owned();
            s.step = msg.strip_suffix('…').unwrap_or(msg).to_owned();
            s.t0 = Some(Instant::now());
            s.next = 0;
        }
        self.pen.tick();
        let stop = Arc::new(AtomicBool::new(false));
        let (pen, stopped) = (self.pen.clone(), stop.clone());
        let thread = std::thread::spawn(move || {
            let mut last = Instant::now();
            while !stopped.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(100));
                if last.elapsed() >= Duration::from_secs(1) && !stopped.load(Ordering::Relaxed) {
                    last = Instant::now();
                    pen.tick();
                }
            }
        });
        *self.ticker.lock().unwrap_or_else(|e| e.into_inner()) = Some((stop, thread));
    }

    fn stop_ticker(&self) {
        let ticker = self
            .ticker
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some((stop, thread)) = ticker {
            stop.store(true, Ordering::Relaxed);
            let _ = thread.join();
        }
    }

    /// The step went well: "Downloading k3s…" becomes "✓ Downloaded k3s".
    pub fn ok(&self) {
        self.end(End::Ok(None));
    }

    /// The step went well, and this is what it did.
    pub fn ok_as(&self, done: &str) {
        self.end(End::Ok(Some(done)));
    }

    /// The step failed. Nothing when no step runs.
    pub fn fail(&self) {
        self.end(End::Fail);
    }

    /// The step goes on by itself.
    pub fn wait(&self, text: Option<&str>) {
        self.end(End::Wait(text));
    }

    fn end(&self, how: End) {
        self.stop_ticker();
        let pen = &self.pen;
        let mut s = pen.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(t0) = s.t0.take() else { return };
        let msg = std::mem::take(&mut s.msg);
        let plain = msg.strip_suffix('…').unwrap_or(&msg);
        let mut seconds = t0.elapsed().as_secs();
        let mut line = String::new();
        if pen.tty {
            line.push_str("\r\x1b[K");
        }
        match how {
            End::Ok(text) => {
                let done = text.map_or_else(|| done_text(&msg), str::to_owned);
                // The same step again (a file each): said once.
                if done == s.last_done {
                    drop(s);
                    pen.put(&line);
                    return;
                }
                line.push_str(&format!("{} {done}", pen.paint("32", "✓")));
                s.last_done = done;
            }
            End::Fail => {
                line.push_str(&pen.paint("31", &format!("✗ {plain}")));
                s.last_done.clear();
                seconds = 0;
            }
            End::Wait(text) => {
                line.push_str(&format!(
                    "{} {}",
                    pen.paint("33", "●"),
                    text.unwrap_or(plain)
                ));
                s.last_done.clear();
            }
        }
        if seconds >= 5 {
            line.push_str(&format!(" {}", pen.paint("2", &time_text(seconds))));
        }
        line.push('\n');
        drop(s);
        pen.put(&line);
    }

    /// The last step that started, without its "…".
    pub fn last_step(&self) -> String {
        self.pen
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .step
            .clone()
    }

    /// What went wrong: the running step fails, then one line that says
    /// what is wrong and what to do next.
    pub fn error(&self, plain: &str) {
        self.fail();
        self.err_line(&format!("Error: {plain}"));
    }
}

impl Drop for Ui {
    fn drop(&mut self) {
        self.stop_ticker();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::Shared;

    fn ui(tty: bool) -> (Ui, Shared) {
        let buf = Shared::default();
        (
            Ui::new(tty, tty, sink(buf.clone()), sink(buf.clone())),
            buf,
        )
    }

    #[test]
    fn what_a_step_did_comes_from_what_it_was_doing() {
        assert_eq!(done_text("Downloading k3s…"), "Downloaded k3s");
        assert_eq!(
            done_text("Getting an HTTPS certificate for sbx-1.tail1234.ts.net…"),
            "Got an HTTPS certificate for sbx-1.tail1234.ts.net"
        );
        assert_eq!(done_text("Joining Pyo as sbx-1…"), "Joined Pyo as sbx-1");
        assert_eq!(done_text("Waiting…"), "Waited");
        assert_eq!(done_text("Something else…"), "Something else");
    }

    #[test]
    fn times_read_as_minutes_and_seconds() {
        assert_eq!(time_text(0), "0:00");
        assert_eq!(time_text(12), "0:12");
        assert_eq!(time_text(80), "1:20");
        assert_eq!(time_text(3600), "60:00");
    }

    #[test]
    fn off_a_terminal_a_step_s_line_comes_once_then_every_20_seconds() {
        let msg = "Checking the HTTPS address…";
        assert_eq!(tick_line(msg, "", 0, 0).as_deref(), Some("→ Checking the HTTPS address…\n"));
        // A step with the same line as the one before: not again.
        assert_eq!(tick_line(msg, msg, 0, 0).as_deref(), Some(""));
        assert_eq!(tick_line(msg, msg, 19, 20), None);
        assert_eq!(tick_line(msg, msg, 20, 20).as_deref(), Some("→ Checking the HTTPS address… 0:20\n"));
        assert_eq!(tick_line(msg, msg, 80, 80).as_deref(), Some("→ Checking the HTTPS address… 1:20\n"));
    }

    #[test]
    fn off_a_terminal_there_are_no_colors_and_no_line_drawn_over() {
        let (ui, buf) = ui(false);
        ui.start("Downloading the sandbox files…");
        ui.ok();
        ui.start("Starting the sandbox daemon…");
        ui.fail();
        ui.start("Starting the dashboard…");
        ui.wait(None);
        ui.say("Joined before: updating the daemon");
        ui.dot(Dot::Yellow, "gVisor, because this server has no usable KVM.");
        ui.ok_line("Removed the Pyo sandbox daemon");
        ui.error("It didn't work. Run the same command again.");
        assert_eq!(
            buf.text(),
            "→ Downloading the sandbox files…\n✓ Downloaded the sandbox files\n\
             → Starting the sandbox daemon…\n✗ Starting the sandbox daemon\n\
             → Starting the dashboard…\n● Starting the dashboard\n\
             → Joined before: updating the daemon\n\
             ● gVisor, because this server has no usable KVM.\n\
             ✓ Removed the Pyo sandbox daemon\n\
             Error: It didn't work. Run the same command again.\n"
        );
        assert_eq!(ui.last_step(), "Starting the dashboard");
    }

    #[test]
    fn steps_alike_are_said_once() {
        let (ui, buf) = ui(false);
        for _ in 0..2 {
            ui.start("Downloading the release's checksums…");
            ui.ok();
        }
        ui.start("Joining Pyo as sbx-1…");
        ui.ok_as("Joined Pyo as sbx-1");
        // A failure ends the running step, and only that.
        ui.error("Stopped.");
        ui.fail();
        assert_eq!(
            buf.text(),
            "→ Downloading the release's checksums…\n✓ Downloaded the release's checksums\n\
             → Joining Pyo as sbx-1…\n✓ Joined Pyo as sbx-1\nError: Stopped.\n"
        );
    }

    #[test]
    fn on_a_terminal_the_line_is_drawn_over_in_color() {
        let (ui, buf) = ui(true);
        ui.start("Downloading k3s…");
        ui.ok();
        assert_eq!(
            buf.text(),
            "\r\x1b[K\x1b[36m→\x1b[0m Downloading k3s… \x1b[2m0:00\x1b[0m\r\x1b[K\x1b[32m✓\x1b[0m Downloaded k3s\n"
        );
    }
}
