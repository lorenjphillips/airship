use super::Resource;
use crate::operations::random_hex;
use std::{
    fs,
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

const SOURCE: &str = "xterm-ghostty|Airship embedded terminal,\n am, bce, km, mir, msgr, xenl,\n colors#256, cols#80, it#8, lines#24, pairs#32767,\n bel=^G, clear=\\E[H\\E[2J, cr=^M, cub1=^H, cud1=^J, cuf1=\\E[C, cuu1=\\E[A,\n cup=\\E[%i%p1%d;%p2%dH, ed=\\E[J, el=\\E[K, home=\\E[H,\n bold=\\E[1m, rev=\\E[7m, sgr0=\\E[0m, smul=\\E[4m, rmul=\\E[24m,\n civis=\\E[?25l, cnorm=\\E[?25h, smcup=\\E[?1049h, rmcup=\\E[?1049l,\n setaf=\\E[38;5;%p1%dm, setab=\\E[48;5;%p1%dm, op=\\E[39;49m,\n kbs=^?, kcub1=\\EOD, kcud1=\\EOB, kcuf1=\\EOC, kcuu1=\\EOA,\n smkx=\\E[?1h\\E=, rmkx=\\E[?1l\\E>,\n";

pub fn compile(home: &Path) -> Vec<Resource> {
    compile_inner(home).unwrap_or_default()
}

fn compile_inner(home: &Path) -> std::io::Result<Vec<Resource>> {
    let Some(tic) = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .filter(|p| p.is_absolute())
        .map(|p| p.join("tic"))
        .find(|p| p.is_file())
    else {
        return Ok(Vec::new());
    };
    let stage = home.join("run").join(format!(
        "terminfo-{}",
        random_hex(16).map_err(std::io::Error::other)?
    ));
    fs::DirBuilder::new().mode(0o700).create(&stage)?;
    let result = (|| {
        use std::io::Write;
        let source = stage.join("terminal.src");
        let output = stage.join("compiled");
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&source)?;
        file.write_all(SOURCE.as_bytes())?;
        let mut child = Command::new(tic)
            .args(["-x", "-o"])
            .arg(&output)
            .arg(&source)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match child.try_wait() {
                Ok(Some(status)) if status.success() => break,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10))
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Ok(Vec::new());
                }
            }
        }
        let mut resources = Vec::new();
        for relative in ["x/xterm-ghostty", "78/xterm-ghostty"] {
            let path = output.join(relative);
            let metadata = match fs::symlink_metadata(&path) {
                Ok(m) => m,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
            };
            if metadata.is_file()
                && !metadata.file_type().is_symlink()
                && metadata.len() <= 65536
                && metadata.nlink() == 1
            {
                resources.push(Resource {
                    path: relative.into(),
                    bytes: fs::read(path)?,
                    executable: false,
                });
            }
        }
        Ok(resources)
    })();
    let _ = fs::remove_dir_all(stage);
    result
}
