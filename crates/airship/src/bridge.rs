use std::{
    io::{self, Read, Write},
    path::Path,
};

pub fn relay(home: &Path) -> io::Result<()> {
    let socket = std::os::unix::net::UnixStream::connect(home.join("run/bridge.sock"))?;
    let mut input = socket.try_clone()?;
    let mut output = socket;
    let sender = std::thread::Builder::new()
        .name("bridge-input".into())
        .spawn(move || {
            let result = io::copy(&mut io::stdin().lock(), &mut input);
            let _ = input.shutdown(std::net::Shutdown::Write);
            result
        })?;
    let mut stdout = io::stdout().lock();
    let mut buffer = [0; 8192];
    loop {
        let count = output.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        stdout.write_all(&buffer[..count])?;
        stdout.flush()?;
    }
    let _ = output.shutdown(std::net::Shutdown::Both);
    if sender.is_finished() {
        sender
            .join()
            .map_err(|_| io::Error::other("bridge input ended"))??;
    }
    Ok(())
}
