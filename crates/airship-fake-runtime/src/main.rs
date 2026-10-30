use airship_fake_runtime::{Outcome, SignalWindow};
use std::io;
use std::process::ExitCode;
use std::time::Duration;

fn run() -> io::Result<u8> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("_stub-tui") {
        if std::env::var("AIRSHIP_TEST_NO_SERVICES").as_deref() != Ok("1") {
            return Err(io::Error::other("AIRSHIP_TEST_NO_SERVICES=1 is required"));
        }
        let directory = std::env::var_os("AIRSHIP_STUB_UNIT_DIR")
            .map(std::path::PathBuf::from)
            .ok_or_else(|| io::Error::other("AIRSHIP_STUB_UNIT_DIR is required"))?;
        return airship_fake_runtime::tui::execute(&args[1..], directory);
    }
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
