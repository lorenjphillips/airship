use super::*;

const HEADROOM_ENTRIES: usize = 64;
const HEADROOM_ENTRY_BYTES: usize = 127;

const UTF8_LOCALE: &str = if cfg!(target_os = "macos") {
    "en_US.UTF-8"
} else {
    "C.UTF-8"
};

fn ensure_character_type(env: &mut BTreeMap<String, String>) {
    let configured = ["LC_ALL", "LC_CTYPE", "LANG"]
        .iter()
        .any(|key| env.get(*key).is_some_and(|value| !value.is_empty()));
    if !configured {
        env.insert("LC_CTYPE".into(), UTF8_LOCALE.into());
    }
}

pub(super) fn assignments(env: BTreeMap<String, String>) -> storage::Result<Vec<String>> {
    env.into_iter()
        .filter(|(key, _)| key != "TMUX" && key != "TMUX_PANE")
        .map(|(key, value)| {
            if key.is_empty()
                || !key
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
                || key.as_bytes()[0].is_ascii_digit()
            {
                return Err(storage::Error::InvalidRequest("launch_environment"));
            }
            Ok(format!("{key}={value}"))
        })
        .collect()
}

pub(super) fn complete(
    paths: &Paths,
    plan: &mut LaunchPlan,
) -> storage::Result<Option<crate::runtimes::providers::Binding>> {
    let base = plan
        .env
        .get("PATH")
        .map(std::ffi::OsString::from)
        .unwrap_or_else(|| std::env::var_os("PATH").unwrap_or_default());
    let path = crate::config::command_path(paths.home(), &base)
        .map_err(|failure| io::Error::other(failure.message))?;
    plan.env
        .insert("PATH".into(), path.to_string_lossy().into_owned());
    ensure_character_type(&mut plan.env);
    crate::runtimes::providers::wrap_launch(plan, None)
}

fn too_large(message: impl Into<String>) -> crate::runtimes::AdapterError {
    crate::runtimes::AdapterError {
        code: "content_too_large".into(),
        message: message.into(),
    }
}

pub(super) fn size_probe(
    paths: &Paths,
    mut plan: LaunchPlan,
) -> Result<std::process::Command, crate::runtimes::AdapterError> {
    let assignments = match complete(paths, &mut plan).and_then(|_| assignments(plan.env)) {
        Ok(assignments) => assignments,
        Err(storage::Error::InvalidRequest("provider_argv")) => {
            use crate::runtimes::providers::{ARGV_COUNT_LIMIT, ARGV_JSON_LIMIT};
            return Err(too_large(format!(
                "the runtime command exceeds the provider launch limit of {} KiB of encoded JSON or {ARGV_COUNT_LIMIT} arguments",
                ARGV_JSON_LIMIT / 1024
            )));
        }
        Err(failure) => {
            return Err(crate::runtimes::AdapterError {
                code: "internal".into(),
                message: failure.to_string(),
            });
        }
    };
    let filler = assignments
        .into_iter()
        .chain(plan.argv)
        .map(|value| "x".repeat(value.len()));
    let mut probe = std::process::Command::new("/bin/bash");
    probe
        .args(["-c", ":", "/usr/bin/env", "-i"])
        .args([
            format!("TMUX={}", "x".repeat(128)),
            format!("TMUX_PANE=%{}", u32::MAX),
            format!("TERM={}", "x".repeat(64)),
        ])
        .args(std::iter::repeat_n(
            "x".repeat(HEADROOM_ENTRY_BYTES),
            HEADROOM_ENTRIES,
        ))
        .args(filler)
        .env_clear()
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    Ok(probe)
}

fn admit_arguments(paths: &Paths, plan: LaunchPlan) -> Result<(), crate::runtimes::AdapterError> {
    match size_probe(paths, plan)?.status() {
        Err(failure) if failure.kind() == io::ErrorKind::ArgumentListTooLong => Err(too_large(
            "the prompt and launch options exceed the size this host accepts for a command's arguments",
        )),
        _ => Ok(()),
    }
}

impl Prepared {
    pub fn restore(paths: &Paths, name: &str, launch: &str) -> storage::Result<Self> {
        paths.validate()?;
        if !valid_name(name)
            || launch.len() != 32
            || !launch.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(storage::Error::InvalidRequest("launch"));
        }
        let root = paths.home().join("units").join(name).join(launch);
        for path in [
            paths.home().join("units"),
            paths.home().join("units").join(name),
            root.clone(),
        ] {
            let metadata = fs::symlink_metadata(path)?;
            if !metadata.is_dir()
                || metadata.file_type().is_symlink()
                || metadata.mode() & 0o077 != 0
            {
                return Err(storage::Error::InvalidRequest("launch_directory"));
            }
        }
        let provider =
            match crate::runtimes::roster::read_native_file(&root.join("provider-launch.json")) {
                Ok(bytes) => Some(serde_json::from_slice(&bytes)?),
                Err(error) if error.kind() == io::ErrorKind::NotFound => None,
                Err(error) => return Err(error.into()),
            };
        Ok(Self {
            argv: vec![
                "/bin/bash".into(),
                root.join("launch.sh").display().to_string(),
            ],
            provider,
        })
    }
    pub fn validate(
        paths: &Paths,
        name: &str,
        launch: &str,
        spec: &Spec,
        runtime: &dyn Runtime,
        resume: bool,
    ) -> Result<Option<String>, crate::runtimes::AdapterError> {
        if spec.runner.is_some() {
            return Ok(spec.launch.session_id.clone());
        }
        if let Some(provider) = spec
            .launch
            .provider
            .as_ref()
            .and_then(|provider| provider.as_str().or_else(|| provider["id"].as_str()))
        {
            crate::runtimes::providers::ensure_key(paths, provider)?;
        }
        let mut input = spec.launch.clone();
        input.unit_dir = paths
            .home()
            .join("units")
            .join(name)
            .join(launch)
            .display()
            .to_string();
        input.env.insert("AIRSHIP_LAUNCH".into(), launch.into());
        input.resume_id = resume.then(|| spec.launch.session_id.clone()).flatten();
        let plan = if resume {
            runtime.resume(&input)
        } else {
            runtime.launch(&input)
        }?;
        let session = plan.session_id.clone();
        if input.prompt.is_some() {
            admit_arguments(paths, plan)?;
        }
        Ok(session)
    }
    pub fn build_plain(
        paths: &Paths,
        name: &str,
        launch: &str,
        spec: &Spec,
    ) -> storage::Result<Self> {
        if !valid_name(name)
            || launch.len() != 32
            || !launch.bytes().all(|byte| byte.is_ascii_hexdigit())
            || !super::super::plain::is_plain(spec)
        {
            return Err(storage::Error::InvalidRequest("launch"));
        }
        paths.validate()?;
        let uid = fs::metadata(paths.home())?.uid();
        let units = paths.home().join("units");
        directory(&units, uid)?;
        let unit = units.join(name);
        directory(&unit, uid)?;
        let root = unit.join(launch);
        directory(&root, uid)?;
        super::super::plain::prepare(paths, spec)?;
        Self::stage(
            paths,
            &root,
            &spec.cwd,
            launch,
            super::super::plain::plan(spec, &root, launch)?,
        )
    }

    pub fn build(
        paths: &Paths,
        name: &str,
        unit_id: &str,
        launch: &str,
        spec: &Spec,
        runtime: &dyn Runtime,
        resume: bool,
    ) -> storage::Result<Self> {
        if !valid_name(name)
            || launch.len() != 32
            || !launch.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(storage::Error::InvalidRequest("launch"));
        }
        paths.validate()?;
        let uid = fs::metadata(paths.home())?.uid();
        let units = paths.home().join("units");
        directory(&units, uid)?;
        let unit = units.join(name);
        directory(&unit, uid)?;
        let root = unit.join(launch);
        directory(&root, uid)?;
        if super::super::plain::is_plain(spec) {
            super::super::plain::prepare(paths, spec)?;
            return Self::stage(
                paths,
                &root,
                &spec.cwd,
                launch,
                super::super::plain::plan(spec, &root, launch)?,
            );
        }
        super::super::worktree::prepare(paths, spec)?;
        if let Some(runner) = &spec.runner {
            let mut specification = runner.specification.clone();
            let prompt = unit.join("prompt.md");
            if !resume || !prompt.exists() {
                durable(
                    &prompt,
                    spec.launch.prompt.as_deref().unwrap_or_default().as_bytes(),
                )?;
            }
            specification["unit"] = serde_json::json!(name);
            specification["prompt_file"] = serde_json::json!(prompt);
            specification["cwd"] = serde_json::json!(spec.cwd);
            specification["mode"] = serde_json::json!(spec.permissions);
            specification["parent"] = serde_json::json!(spec.parent);
            durable(
                &unit.join("spec.json"),
                &serde_json::to_vec(&specification)?,
            )?;
            if let Some(failure) = &runner.failure {
                durable(&unit.join("result.json"), &serde_json::to_vec(failure)?)?;
            }
            let mut env = spec.launch.env.clone();
            for (key, value) in [
                ("AIRSHIP_SPEC", unit.join("spec.json").display().to_string()),
                ("AIRSHIP_UNIT_DIR", unit.display().to_string()),
                ("AIRSHIP_UNIT_ID", unit_id.into()),
                ("AIRSHIP_FRAMEWORK_DIR", runner.directory.clone()),
                ("AIRSHIP_LAUNCH", launch.into()),
                ("AIRSHIP_PARENT", spec.parent.clone().unwrap_or_default()),
                ("AIRSHIP_MODE", spec.permissions.clone()),
                ("AIRSHIP_RESUME", if resume { "1" } else { "0" }.into()),
            ] {
                env.insert(key.into(), value);
            }
            let argv = if let Some(shell) = &runner.login_shell {
                vec![
                    shell.clone(),
                    "-l".into(),
                    "-c".into(),
                    format!(
                        "exec {}",
                        runner
                            .argv
                            .iter()
                            .map(|arg| quote(arg))
                            .collect::<Vec<_>>()
                            .join(" ")
                    ),
                ]
            } else {
                runner.argv.clone()
            };
            return Self::stage(
                paths,
                &root,
                &spec.cwd,
                launch,
                LaunchPlan {
                    argv,
                    env,
                    files: BTreeMap::new(),
                    stdin: Some("/dev/null".into()),
                    session_id: spec.launch.session_id.clone(),
                    notes: Vec::new(),
                    secret_env: BTreeMap::new(),
                },
            );
        }
        let mut launch_spec = spec.launch.clone();
        launch_spec.unit_dir = root.display().to_string();
        launch_spec
            .env
            .insert("AIRSHIP_LAUNCH".into(), launch.into());
        launch_spec.resume_id = resume.then(|| spec.launch.session_id.clone()).flatten();
        let plan = if resume {
            runtime.resume(&launch_spec)
        } else {
            runtime.launch(&launch_spec)
        }
        .map_err(failure)?;
        Self::stage(paths, &root, &spec.cwd, launch, plan)
    }
    fn stage(
        paths: &Paths,
        root: &Path,
        cwd: &str,
        launch: &str,
        mut plan: LaunchPlan,
    ) -> storage::Result<Self> {
        let provider = complete(paths, &mut plan)?;
        if let Some(binding) = &provider {
            durable(
                &root.join("provider-launch.json"),
                &serde_json::to_vec(binding)?,
            )?;
        }
        if plan.argv.is_empty()
            || !plan.secret_env.is_empty()
            || plan
                .stdin
                .as_ref()
                .is_some_and(|path| path != "/dev/null" && !plan.files.contains_key(path))
        {
            return Err(storage::Error::InvalidRequest("launch_plan"));
        }
        let mut total = 0;
        for (name, body) in &plan.files {
            total += body.len();
            let path = Path::new(name);
            let relative = path
                .strip_prefix(root)
                .map_err(|_| storage::Error::InvalidRequest("launch_file"))?;
            if total > 16 * 1024 * 1024
                || relative.as_os_str().is_empty()
                || relative
                    .components()
                    .any(|component| !matches!(component, std::path::Component::Normal(_)))
            {
                return Err(storage::Error::InvalidRequest("launch_file"));
            }
            let mut parent = root.to_owned();
            if let Some(ancestors) = relative.parent() {
                for component in ancestors.components() {
                    parent.push(component);
                    directory(&parent, fs::metadata(root)?.uid())?;
                }
            }
            durable(path, body.as_bytes())?;
        }
        let gate = root.join("release");
        match nix::unistd::mkfifo(
            &gate,
            nix::sys::stat::Mode::S_IRUSR | nix::sys::stat::Mode::S_IWUSR,
        ) {
            Ok(()) => {}
            Err(nix::errno::Errno::EEXIST) => {
                use std::os::unix::fs::FileTypeExt;
                let metadata = fs::symlink_metadata(&gate)?;
                if !metadata.file_type().is_fifo()
                    || metadata.uid() != fs::metadata(root)?.uid()
                    || metadata.mode() & 0o077 != 0
                {
                    return Err(storage::Error::InvalidRequest("launch_gate"));
                }
            }
            Err(error) => return Err(io::Error::from(error).into()),
        }
        fs::File::open(root)?.sync_all()?;
        let mut script = format!(
            "exec 3<> {} || exit 125\nIFS= read -r -t 30 token <&3 || exit 125\nexec 3>&-\n[ \"$token\" = {} ] || exit 125\ncd {} || exit 125\nif [ -n \"${{TMUX:-}}\" ]; then set -- \"TMUX=$TMUX\" \"TMUX_PANE=${{TMUX_PANE:-}}\"; else set --; fi\nexec -c /usr/bin/env -i \"$@\" TERM=\"${{TERM:-xterm-256color}}\"",
            quote(&gate.display().to_string()),
            quote(launch),
            quote(cwd)
        );
        for arg in assignments(plan.env)?.into_iter().chain(plan.argv) {
            script.push(' ');
            script.push_str(&quote(&arg));
        }
        if let Some(stdin) = plan.stdin {
            script.push_str(" < ");
            script.push_str(&quote(&stdin));
        }
        script.push('\n');
        durable(&root.join("launch.sh"), script.as_bytes())?;
        Ok(Self {
            provider,
            argv: vec![
                "/bin/bash".into(),
                root.join("launch.sh").display().to_string(),
            ],
        })
    }
}
