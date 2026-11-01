use std::{
    fs,
    io::{self, Write},
    os::unix::process::CommandExt,
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

pub fn ssh(args: &[String]) -> io::Result<()> {
    let root = std::env::current_exe()?
        .parent()
        .and_then(Path::parent)
        .ok_or_else(|| io::Error::other("fixture executable root"))?
        .to_path_buf();
    let root = std::env::args()
        .next()
        .map(std::path::PathBuf::from)
        .and_then(|path| path.parent().and_then(Path::parent).map(Path::to_path_buf))
        .filter(|path| path.join("cluster.json").is_file())
        .unwrap_or(root);
    let separator = args
        .iter()
        .position(|arg| arg == "--")
        .ok_or_else(|| io::Error::other("SSH option terminator required"))?;
    let alias = args
        .get(separator + 1)
        .ok_or_else(|| io::Error::other("SSH alias missing"))?;
    let remote = args
        .get(separator + 2)
        .ok_or_else(|| io::Error::other("SSH command missing"))?;
    writeln!(
        fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(root.join("ssh-attempts"))?,
        "{alias}"
    )?;
    let cluster: serde_json::Value = serde_json::from_slice(&fs::read(root.join("cluster.json"))?)?;
    let home = cluster[alias]
        .as_str()
        .ok_or_else(|| io::Error::other("unknown synthetic SSH alias"))?;
    if root.join(format!("down-{alias}")).exists() {
        return Err(io::Error::other("synthetic peer unavailable"));
    }
    let home_prefix = format!("AIRSHIP_HOME='{}' ", home.replace('\'', "'\\''"));
    let remote = remote
        .strip_prefix(&home_prefix)
        .ok_or_else(|| io::Error::other("SSH peer home binding missing"))?;
    let binary = remote
        .strip_suffix(" _service-bridge")
        .and_then(|text| text.strip_prefix('\''))
        .and_then(|text| text.strip_suffix('\''))
        .ok_or_else(|| io::Error::other("unexpected SSH command"))?
        .replace("'\\''", "'");
    if Path::new(&binary) != Path::new(home).join("bin/airship")
        || !Path::new(home).starts_with(&root)
    {
        return Err(io::Error::other("SSH command escaped fixture"));
    }
    fs::write(root.join("ssh-used"), b"authenticated stdio")?;
    let error = Command::new(fs::canonicalize(binary)?)
        .arg("_service-bridge")
        .env_clear()
        .env(
            "HOME",
            Path::new(home)
                .parent()
                .ok_or_else(|| io::Error::other("peer home parent"))?,
        )
        .env("AIRSHIP_HOME", home)
        .env("PATH", root.join("bin"))
        .env("LANG", "C")
        .env("USER", "fixture")
        .env("AIRSHIP_TEST_NO_SERVICES", "1")
        .current_dir(home)
        .exec();
    Err(error)
}

pub fn helper(args: &[String]) -> io::Result<()> {
    let gate = Path::new(
        args.first()
            .ok_or_else(|| io::Error::other("helper gate"))?,
    );
    let binary = args
        .get(1)
        .ok_or_else(|| io::Error::other("helper binary"))?;
    let deadline = Instant::now() + Duration::from_secs(10);
    while !gate.exists() {
        if Instant::now() >= deadline {
            return Err(io::Error::other("helper gate timeout"));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    Err(Command::new(binary)
        .args(&args[2..])
        .stdin(Stdio::null())
        .exec())
}
