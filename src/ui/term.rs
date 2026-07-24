//! Terminal ownership: raw mode, serialized output, and the streaming spinner.
//!
//! The program keeps the terminal in raw mode for its whole run. That is what
//! makes Ctrl-C interrupt a *response* instead of killing the process, and it
//! is what lets the line editor exist at all. The cost is that a bare `\n` no
//! longer returns the carriage, so every write goes through [`Term::print`],
//! which translates newlines on the way out.
//!
//! Output is behind a mutex because the spinner runs on its own thread and
//! would otherwise interleave mid-escape-sequence with streamed text.

use std::io::{IsTerminal, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub struct Term {
    out: Mutex<std::io::Stdout>,
    /// False when stdout is piped: no raw mode, no newline translation, no
    /// spinner. Makes `cc7 -p "..." > file.md` produce clean markdown.
    tty: bool,
    raw: AtomicBool,
    /// Set by the Ctrl-C watcher, cleared at the start of each turn.
    interrupted: Arc<AtomicBool>,
}

impl Term {
    pub fn new() -> Term {
        let tty = std::io::stdout().is_terminal() && std::io::stdin().is_terminal();
        let term = Term {
            out: Mutex::new(std::io::stdout()),
            tty,
            raw: AtomicBool::new(false),
            interrupted: Arc::new(AtomicBool::new(false)),
        };
        if tty && crossterm::terminal::enable_raw_mode().is_ok() {
            term.raw.store(true, Ordering::SeqCst);
        }
        term
    }

    pub fn is_tty(&self) -> bool {
        self.tty
    }

    pub fn width(&self) -> usize {
        if self.tty {
            super::term_size().0.clamp(20, 200)
        } else {
            // Piped output has no width; pick something that reads well in a
            // file without wrapping mid-sentence at 80.
            100
        }
    }

    /// Write text, translating newlines for raw mode.
    pub fn print(&self, text: &str) {
        if text.is_empty() {
            return;
        }
        let payload = if self.raw.load(Ordering::SeqCst) {
            translate_newlines(text)
        } else {
            text.to_string()
        };
        if let Ok(mut out) = self.out.lock() {
            let _ = out.write_all(payload.as_bytes());
            let _ = out.flush();
        }
    }

    /// The shared interrupt flag. Cleared at the start of every turn.
    pub fn interrupt_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.interrupted)
    }

    pub fn clear_interrupt(&self) {
        self.interrupted.store(false, Ordering::SeqCst);
    }

    pub fn interrupted(&self) -> bool {
        self.interrupted.load(Ordering::SeqCst)
    }
}

impl Default for Term {
    fn default() -> Term {
        Term::new()
    }
}

impl Drop for Term {
    fn drop(&mut self) {
        if self.raw.load(Ordering::SeqCst) {
            let _ = crossterm::terminal::disable_raw_mode();
        }
        if self.tty {
            // Never leave the cursor hidden or a colour latched; a crashed
            // client that does is genuinely annoying to recover from.
            let _ = write!(std::io::stdout(), "\x1b[?25h\x1b[0m\r\n");
            let _ = std::io::stdout().flush();
        }
    }
}

/// Rewrite bare `\n` as `\r\n` so output lines up in raw mode.
///
/// A `\n` already preceded by `\r` is left alone, so text that was written for
/// a raw terminal does not gain a blank line.
pub fn translate_newlines(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + text.len() / 16);
    let mut prev = '\0';
    for c in text.chars() {
        if c == '\n' && prev != '\r' {
            out.push('\r');
        }
        out.push(c);
        prev = c;
    }
    out
}

/// Watches for Ctrl-C while a request is in flight.
///
/// Runs on its own thread because the streaming read blocks. Exits as soon as
/// [`Watcher::stop`] is called (or the guard drops), so only one consumer of
/// terminal events is ever live.
pub struct Watcher {
    running: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Watcher {
    pub fn start(term: &Term) -> Watcher {
        let running = Arc::new(AtomicBool::new(true));
        if !term.tty {
            return Watcher {
                running,
                handle: None,
            };
        }
        let flag = term.interrupt_flag();
        let alive = Arc::clone(&running);
        let handle = std::thread::spawn(move || {
            use crossterm::event::{self, Event, KeyCode, KeyModifiers};
            while alive.load(Ordering::SeqCst) {
                // Short poll so `stop()` is responsive; the thread spends
                // essentially all its time parked in `poll`.
                match event::poll(Duration::from_millis(60)) {
                    Ok(true) => {
                        if let Ok(Event::Key(k)) = event::read() {
                            let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
                            if ctrl && matches!(k.code, KeyCode::Char('c')) {
                                flag.store(true, Ordering::SeqCst);
                            }
                        }
                    }
                    Ok(false) => {}
                    Err(_) => break,
                }
            }
        });
        Watcher {
            running,
            handle: Some(handle),
        }
    }

    pub fn stop(&mut self) {
        self.running.store(false, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        self.stop();
    }
}

/// A one-line activity indicator shown while waiting for the first token.
///
/// Erases itself the moment real output arrives, so it never fights with
/// streamed text for the same line.
pub struct Spinner {
    active: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

pub const FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

impl Spinner {
    pub fn start(term: Arc<Term>, label: String, colour: super::theme::Rgb) -> Spinner {
        let active = Arc::new(AtomicBool::new(true));
        if !term.is_tty() {
            return Spinner {
                active,
                handle: None,
            };
        }
        let alive = Arc::clone(&active);
        let handle = std::thread::spawn(move || {
            let start = Instant::now();
            let mut frame = 0usize;
            while alive.load(Ordering::SeqCst) {
                let secs = start.elapsed().as_secs();
                let time = if secs > 0 {
                    format!(" {secs}s")
                } else {
                    String::new()
                };
                term.print(&format!(
                    "\r\x1b[2K{}{} {label}{}{}",
                    colour.fg(),
                    FRAMES[frame % FRAMES.len()],
                    time,
                    super::theme::RESET
                ));
                frame += 1;
                std::thread::sleep(Duration::from_millis(90));
            }
            // Leave the line clean for whatever prints next.
            term.print("\r\x1b[2K");
        });
        Spinner {
            active,
            handle: Some(handle),
        }
    }

    pub fn stop(&mut self) {
        if self.active.swap(false, Ordering::SeqCst) {
            if let Some(h) = self.handle.take() {
                let _ = h.join();
            }
        }
    }
}

impl Drop for Spinner {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newlines_gain_a_carriage_return() {
        assert_eq!(translate_newlines("a\nb"), "a\r\nb");
        assert_eq!(translate_newlines("a\n\nb"), "a\r\n\r\nb");
    }

    #[test]
    fn existing_crlf_is_left_alone() {
        // Double-translating would insert a blank line on every write.
        assert_eq!(translate_newlines("a\r\nb"), "a\r\nb");
    }

    #[test]
    fn text_without_newlines_is_unchanged() {
        assert_eq!(translate_newlines("plain"), "plain");
        assert_eq!(translate_newlines(""), "");
        assert_eq!(
            translate_newlines("\x1b[31mred\x1b[0m"),
            "\x1b[31mred\x1b[0m"
        );
    }

    #[test]
    fn translation_preserves_every_non_newline_character() {
        let src = "日本\n語\ttab\r\nend";
        let out = translate_newlines(src);
        let strip = |s: &str| s.replace(['\r', '\n'], "");
        assert_eq!(strip(&out), strip(src));
    }

    #[test]
    fn spinner_frames_are_all_single_width() {
        for f in FRAMES {
            assert_eq!(
                super::super::display_width(f),
                1,
                "{f:?} is not one cell wide"
            );
        }
    }

    #[test]
    fn a_non_tty_term_is_inert() {
        // Under `cargo test` stdout is captured, so this exercises the piped
        // path: no raw mode, no translation, no spinner thread.
        let t = Term::new();
        if !t.is_tty() {
            assert_eq!(t.width(), 100);
            let mut s = Spinner::start(
                Arc::new(Term::new()),
                "x".into(),
                super::super::theme::Rgb(1, 2, 3),
            );
            s.stop();
            let mut w = Watcher::start(&t);
            w.stop();
        }
    }

    #[test]
    fn interrupt_flag_round_trips() {
        let t = Term::new();
        assert!(!t.interrupted());
        t.interrupt_flag().store(true, Ordering::SeqCst);
        assert!(t.interrupted());
        t.clear_interrupt();
        assert!(!t.interrupted());
    }
}
