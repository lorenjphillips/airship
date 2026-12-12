use crate::{inside, relative};
use std::{
    fs,
    io::{self, BufRead, Write},
    path::Path,
};

pub fn run(
    args: &[String],
    directory: &Path,
    input: &mut dyn BufRead,
    output: &mut dyn Write,
    error: &mut dyn Write,
) -> io::Result<u8> {
    if args.iter().any(|arg| arg == "--help") {
        writeln!(
            output,
            "--model SLUG --effort low medium high max --mode accept-edits --prompt-interactive PROMPT"
        )?;
        return Ok(0);
    }
    let root = directory.canonicalize()?;
    let home = args
        .iter()
        .find_map(|arg| arg.strip_prefix("--gemini_dir="))
        .ok_or_else(|| io::Error::other("--gemini_dir= is required"))?;
    let home = inside(&root, Path::new(home))?;
    let value = |flag| {
        args.windows(2)
            .find(|pair| pair[0] == flag)
            .map(|pair| pair[1].as_str())
    };
    let id = value("--conversation").unwrap_or("synthetic-conversation");
    relative(Path::new(id))?;
    if id.contains('/') {
        return Err(io::Error::other("invalid conversation"));
    }
    let database = inside(
        &root,
        &home
            .join("antigravity-cli/conversations")
            .join(format!("{id}.db")),
    )?;
    fs::create_dir_all(
        database
            .parent()
            .ok_or_else(|| io::Error::other("no database parent"))?,
    )?;
    if value("--conversation").is_some() && !database.is_file() {
        return Err(io::Error::other("conversation missing"));
    }
    let _database = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(database)?;
    if let Some(prompt) = value("-p").or_else(|| value("--prompt-interactive")) {
        if prompt == "synthetic-denied"
            && !args
                .iter()
                .any(|arg| arg == "--dangerously-skip-permissions")
        {
            writeln!(error, "Action denied: approval required")?;
        } else {
            writeln!(output, "Synthetic reply: {prompt}")?;
        }
    }
    if value("-p").is_none() {
        writeln!(output, "Antigravity synthetic session")?;
        for line in input.lines() {
            writeln!(output, "Synthetic reply: {}", line?)?;
        }
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use airship_engine::runtimes::{ReadAdapter, ReadBudget, antigravity::session};
    #[test]
    fn opaque_sessions_resume_and_soft_denials() -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!(
            "airship-agy-{}",
            airship_engine::operations::random_hex(8)?
        ));
        fs::create_dir(&root)?;
        let root = root.canonicalize()?;
        let home = root.join("gemini");
        let mut args = vec![
            format!("--gemini_dir={}", home.display()),
            "-p".into(),
            "synthetic-denied".into(),
        ];
        let mut output = Vec::new();
        let mut error = Vec::new();
        run(&args, &root, &mut io::empty(), &mut output, &mut error)?;
        assert!(output.is_empty());
        assert!(String::from_utf8(error)?.contains("denied"));
        let database = session::path(&home, "synthetic-conversation").ok_or("database missing")?;
        fs::write(&database, b"opaque bytes, not JSON or readable SQLite")?;
        use airship_engine::{
            host::process::{NativeStartIdentity, ProcessIdentity},
            runtimes::{OpenFile, ReadInput},
        };
        use std::os::unix::fs::MetadataExt;
        let processes = [ProcessIdentity {
            boot_id: "fixture".into(),
            pid: 123,
            start: NativeStartIdentity::LinuxTicks(1),
            uid: 501,
        }];
        let metadata = database.metadata()?;
        let opened = [OpenFile {
            process: processes[0].clone(),
            path: database.clone(),
            device: metadata.dev(),
            inode: metadata.ino(),
        }];
        let state = serde_json::json!({});
        let mut input = ReadInput {
            config: &home,
            cwd: &root,
            launch: "fixture",
            pane: "%1",
            pane_pid: 123,
            processes: &processes,
            opened: &opened,
            expected_session: None,
            frame: "",
            running: true,
            recent: false,
            now: 1,
            state: &state,
        };
        let mut reader = ReadAdapter::Antigravity.reader(None);
        let turn = reader.poll(&input);
        assert_eq!(
            turn.observation.session_id.as_deref(),
            Some("synthetic-conversation")
        );
        assert!(turn.complete && turn.source_present);
        assert!(!turn.first_input_ready);
        assert!(turn.events.is_empty());
        let second = home.join("antigravity-cli/conversations/other.db");
        fs::write(&second, b"opaque")?;
        fs::File::open(&database)?.set_modified(std::time::UNIX_EPOCH)?;
        assert_eq!(
            session::discover(&home, &mut ReadBudget::default())[0].0,
            "other"
        );
        let metadata = second.metadata()?;
        let ambiguous = [
            opened[0].clone(),
            OpenFile {
                process: processes[0].clone(),
                path: second.clone(),
                device: metadata.dev(),
                inode: metadata.ino(),
            },
        ];
        input.opened = &ambiguous;
        assert!(reader.poll(&input).observation.session_id.is_none());
        input.opened = &opened;
        input.processes = &[];
        assert!(reader.poll(&input).observation.session_id.is_none());
        fs::remove_file(second)?;

        assert_eq!(
            session::discover(&home, &mut ReadBudget::default())[0].0,
            "synthetic-conversation"
        );
        std::os::unix::fs::symlink(
            &database,
            home.join("antigravity-cli/conversations/linked.db"),
        )?;
        assert!(session::path(&home, "linked").is_none());
        assert_eq!(
            session::discover(&home, &mut ReadBudget::default()).len(),
            1
        );
        args.extend([
            "--conversation".into(),
            "synthetic-conversation".into(),
            "--dangerously-skip-permissions".into(),
        ]);
        run(&args, &root, &mut io::empty(), &mut output, &mut Vec::new())?;
        assert!(!output.is_empty());
        fs::remove_dir_all(root)?;
        Ok(())
    }
}
