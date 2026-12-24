//! Live control: drive a running game one command per line, for agents and MCP servers.
//!
//! `PK_CONTROL=stdin` reads commands from standard input; replies are lines on standard
//! output starting with `[control]`. The game starts paused (before its first frame) and
//! runs only when told to, on the fixed 1/60 s clock, so every run with the same commands
//! gives the same frames. With `PK_HEADLESS=1` there is no window at all.
//!
//! | Command | Effect, reply |
//! |---|---|
//! | `step [n]` | Run n frames (default 1); `ok frame=N` when done |
//! | `run` / `pause` | Run freely (windowed) or stop again |
//! | `tap menu.play`, `drag 10,10 200,10 8`, `key Space`, `type "abc"` ... | An input-script command, starting next frame (`ok queued for frame N`); `step` to see it |
//! | `capture /tmp/a.png` | Write the current frame (`ok wrote ...`) |
//! | `dump` / `dump /tmp/a.json` | The frame and the game's state as JSON, on the reply line or in a file |
//! | `targets` | Names of the targets on screen |
//! | `frame` | `ok frame=N` |
//! | `quit` | Exit |
//!
//! End of input quits.

use std::sync::mpsc::{channel, Receiver};

pub(crate) struct Control {
    rx: Receiver<String>,
    /// Running freely (`run`).
    pub running: bool,
    /// Frames still to run for `step`.
    pub steps: u64,
    /// Report `ok frame=N` after this frame (the last of a `step`).
    pub ack: bool,
    /// Block for commands while paused (headless; a window keeps redrawing instead).
    pub headless: bool,
}

impl Control {
    pub fn from_env() -> Option<Control> {
        let mode = crate::platform::engine_env("CONTROL")?;
        if mode != "stdin" && mode != "1" {
            eprintln!("[control] {}_CONTROL={mode}: only 'stdin' is supported", crate::platform::config().env_prefix);
            return None;
        }
        let (tx, rx) = channel();
        std::thread::Builder::new()
            .name("palmkiln-control".into())
            .spawn(move || {
                use std::io::BufRead;
                for line in std::io::stdin().lock().lines() {
                    let Ok(line) = line else { break };
                    if tx.send(line).is_err() {
                        return;
                    }
                }
                let _ = tx.send("quit".into());
            })
            .expect("control thread");
        println!("[control] ready (paused before frame 1)");
        Some(Control { rx, running: false, steps: 0, ack: false, headless: false })
    }

    pub fn try_recv(&self) -> Option<String> {
        self.rx.try_recv().ok()
    }

    pub fn recv(&self) -> Option<String> {
        Some(self.rx.recv().unwrap_or_else(|_| "quit".into()))
    }

    pub fn after_frame(&mut self, frame: u64) {
        if self.ack {
            self.ack = false;
            println!("[control] ok frame={frame}");
        }
    }
}
