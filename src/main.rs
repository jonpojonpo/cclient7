//! cclient7 — a terminal assistant for the Anthropic API.
//!
//! Blocking I/O, OS threads, three dependencies, one required credential.

mod agent;
mod api;
mod cli;
mod repl;
mod tools;
mod ui;

fn main() -> std::process::ExitCode {
    match cli::run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(cli::Fatal(message)) => {
            // The terminal guard has already restored cooked mode by the time
            // this runs, so a plain stderr write lands correctly formatted.
            eprintln!("cc7: {message}");
            std::process::ExitCode::FAILURE
        }
    }
}
