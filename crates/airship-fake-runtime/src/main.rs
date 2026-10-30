use airship_fake_runtime::{Outcome, SignalWindow};
use std::io;
use std::process::ExitCode;
use std::time::Duration;

fn run() -> io::Result<u8> {
    let prepared = airship_fake_runtime::prepare(std::env::args_os().collect())?;
    let window = SignalWindow::default();
    let signal_window = window.clone();
    let mut signals = signal_hook::iterator::Signals::new([signal_hook::consts::SIGTERM])?;
    std::thread::spawn(move || {
        for _ in signals.forever() {
            if !signal_window.is_ignored() {
                std::process::exit(143);
            }
        }
    });
    let deadline = prepared.deadline_ms();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(deadline));
        std::process::exit(124);
    });
    match prepared.run(&mut io::stdin().lock(), &mut io::stdout().lock(), &window)? {
        Outcome::Exit(code) => Ok(code),
        Outcome::Hang => loop {
            std::thread::park();
        },
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            eprintln!("airship-fake-runtime: {error}");
            ExitCode::from(2)
        }
    }
}
