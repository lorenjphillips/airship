use serde_json::Value;
use std::{
    path::PathBuf,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

pub struct Fixture {
    pub root: PathBuf,
    pub children: Vec<Child>,
    tick: &'static str,
    environment: Vec<(String, String)>,
}

impl Fixture {
    pub fn start(label: &str, tick: &'static str) -> Result<Self, Box<dyn std::error::Error>> {
        Self::start_with(label, tick, |_| Ok(Vec::new()))
    }

    pub fn start_with(
        label: &str,
        tick: &'static str,
        prepare: impl FnOnce(&std::path::Path) -> std::io::Result<Vec<(String, String)>>,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!("as-{label}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("work"))?;
        let environment = prepare(&root)?;
        let mut fixture = Self {
            root,
            children: Vec::new(),
            tick,
            environment,
        };
        fixture.serve()?;
        Ok(fixture)
    }

    pub fn serve(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        let report = self.root.join("service.json");
        let service = self.spawn(
            &["service", "run", "--json"],
            std::fs::File::create(&report)?.into(),
        )?;
        let started = Instant::now();
        while self.gauges().is_none() {
            if let Some(status) = self.children[service].try_wait()? {
                let report = std::fs::read_to_string(&report)?;
                return Err(format!("service exited with {status}: {report}").into());
            }
            if started.elapsed() > Duration::from_secs(10) {
                return Err("service did not become ready".into());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Ok(())
    }

    pub fn socket(&self) -> PathBuf {
        self.root.join("tmux.sock")
    }

    pub fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_airship"));
        command
            .env("AIRSHIP_HOME", self.root.join("home"))
            .env("AIRSHIP_TMUX_SOCKET", self.socket())
            .env("AIRSHIP_TEST_NO_SERVICES", "1")
            .env("AIRSHIP_TEST", "1")
            .env("AIRSHIP_TICK_MS", self.tick)
            .envs(self.environment.iter().map(|(key, value)| (key, value)))
            .stdin(Stdio::null())
            .stderr(Stdio::null());
        command
    }

    pub fn spawn(&mut self, arguments: &[&str], output: Stdio) -> std::io::Result<usize> {
        let child = self.command().args(arguments).stdout(output).spawn()?;
        self.children.push(child);
        Ok(self.children.len() - 1)
    }

    pub fn run(&self, arguments: &[&str]) -> Option<Value> {
        let output = self
            .command()
            .args(arguments)
            .arg("--json")
            .stdout(Stdio::piped())
            .output()
            .ok()?;
        serde_json::from_slice(&output.stdout).ok()
    }

    pub fn gauges(&self) -> Option<Value> {
        self.run(&["whoami"])?["data"].get("service").cloned()
    }

    pub fn tmux(&self, arguments: &[&str]) -> Option<std::process::Output> {
        Command::new("tmux")
            .arg("-S")
            .arg(self.socket())
            .args(arguments)
            .stdin(Stdio::null())
            .output()
            .ok()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.tmux(&["kill-server"]);
        for child in &mut self.children {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}
