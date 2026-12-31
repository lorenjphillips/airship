use std::{
    io::{self, Read},
    os::unix::process::CommandExt,
    path::PathBuf,
    process::{Child, Command, Output, Stdio},
};

pub struct Tmux {
    pub root: PathBuf,
    cleanup: Child,
}

impl Tmux {
    pub fn new(label: &str) -> io::Result<Self> {
        let template = std::env::temp_dir().join(format!("as-{label}XXXXXX"));
        let mut cleanup = Command::new("/bin/sh")
            .args([
                "-c",
                r#"
trap '' PIPE USR1
root=$(mktemp -d "$1") || exit 1
cd "$root" || exit 1
export HOME="$root"
printf %s "$root"
exec >/dev/null
read -r _
kill -USR1 -$$
[ "$root" -ef . ] || exit 1
tmux -S "$root/tmux.sock" -f /dev/null kill-server 2>/dev/null
/bin/rm -rf -- "$root"
"#,
                "sh",
            ])
            .arg(std::path::absolute(template)?)
            .process_group(0)
            .env_remove("TMUX")
            .env_remove("TMUX_PANE")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let mut root = String::new();
        cleanup
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("missing fixture pipe"))?
            .read_to_string(&mut root)?;
        if root.is_empty() {
            return Err(io::Error::other(format!(
                "fixture setup failed: {}",
                cleanup.wait()?
            )));
        }
        Ok(Self {
            root: root.into(),
            cleanup,
        })
    }

    pub fn group(&self) -> i32 {
        self.cleanup.id() as i32
    }

    pub fn socket(&self) -> PathBuf {
        self.root.join("tmux.sock")
    }

    pub fn output(&self, args: &[&str]) -> io::Result<Output> {
        Command::new("tmux")
            .arg("-S")
            .arg(self.socket())
            .args(["-f", "/dev/null"])
            .process_group(self.group())
            .env("HOME", &self.root)
            .env_remove("TMUX")
            .env_remove("TMUX_PANE")
            .stdin(Stdio::null())
            .args(args)
            .output()
    }
}

impl Drop for Tmux {
    fn drop(&mut self) {
        let _ = self.cleanup.wait();
    }
}
