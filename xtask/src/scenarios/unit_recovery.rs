use super::*;

pub(super) fn wrapper(root: &Path, tmux: &Path) -> String {
    format!(
        r#"
if [ -f {mode_file} ]; then
 mode=$(/bin/cat {mode_file})
 birth=0
 mirror=0
 name=''
 socket=''
 prior=''
 for argument do
  [ "$prior" = '-s' ] && name=$argument
  [ "$prior" = '-S' ] && socket=$argument
  [ "$argument" = new-session ] && birth=1
  [ "$argument" = '@airship_launch' ] && mirror=1
  prior=$argument
 done
 pause() {{
  printf '%s\n' "$$" > {paused}
  n=0
  while [ ! -f {release} ]; do
   n=$((n+1)); [ "$n" -lt 1000 ] || exit 125
   /bin/sleep 0.02
  done
 }}
 if [ "$birth" = 1 ] && [ "$mode" = dead-client ]; then
  /bin/sleep 0.2
  exit 42
 fi
 if [ "$birth" = 1 ] && {{ [ "$mode" = birth ] || [ "$mode" = missing-stamp ]; }}; then
  {tmux} -N "$@" || exit $?
  if [ "$mode" = missing-stamp ]; then {tmux} -N -S "$socket" set-environment -u -t "=$name" AIRSHIP_LAUNCH || exit $?; fi
  pause
  exit 0
 fi
 if [ "$mirror" = 1 ] && [ "$mode" = before-mirror ]; then pause; fi
 if [ "$mirror" = 1 ] && [ "$mode" = after-proof ]; then
  {tmux} -N "$@" || exit $?
  pause
  exit 0
 fi
fi
"#,
        mode_file = quote(&root.join("cut-mode")),
        paused = quote(&root.join("cut-paused")),
        release = quote(&root.join("cut-release")),
        tmux = quote(tmux)
    )
}

pub(super) fn run(
    root: &Path,
    airship: &Path,
    server: &airship_engine::host::tmux::ManagedServer,
    mut daemon: OwnedChild,
    tmux: &str,
    session: &str,
) -> io::Result<OwnedChild> {
    for mode in ["birth", "before-mirror", "after-proof", "missing-stamp"] {
        let name = format!("cut-{mode}");
        fs::write(root.join("cut-mode"), mode)?;
        let mut rpc = request(
            CommandId::Start,
            json!({"name":name,"runtime":"claude","resume":session,"idle":true}),
            &key()?,
        )?;
        accepted(&mut rpc)?;
        wait(|| Ok(root.join("cut-paused").exists().then_some(())))?;
        let shown = cli(airship, &["show", &name])?;
        let launch = shown["unit"]["launch_id"]
            .as_str()
            .ok_or_else(|| error("cutpoint launch"))?
            .to_owned();
        let pane = server
            .read()
            .panes()
            .map_err(error)?
            .into_iter()
            .find(|pane| pane.session == name)
            .ok_or_else(|| error("cutpoint pane"))?;
        let identity = NativeProcessInspector.inspect(pane.pid)?.identity;
        drop(daemon);
        drop(rpc);
        fs::remove_file(root.join("cut-mode"))?;
        fs::write(root.join("cut-release"), "release")?;
        daemon = service(airship, root)?;
        if mode == "missing-stamp" {
            wait(|| {
                Ok(
                    (cli(airship, &["show", &name])?["unit"]["activity"] == "unknown")
                        .then_some(()),
                )
            })?;
            let refused = cli_envelope(airship, &["restart", &name])?;
            require(
                refused["ok"] == false,
                "missing stamp authorized another launch",
            )?;
            require(
                NativeProcessInspector.inspect(pane.pid)?.identity == identity,
                "missing stamp killed live process",
            )?;
            set_stamp(tmux, &name, &launch)?;
        }
        wait(|| {
            let shown = cli(airship, &["show", &name])?;
            Ok(
                (shown["unit"]["pane_id"] == pane.id && shown["unit"]["activity"] != "unknown")
                    .then_some(()),
            )
        })?;
        require(
            NativeProcessInspector.inspect(pane.pid)?.identity == identity
                && server.launch_receipt(&name).map_err(error)? == launch,
            "cutpoint recovery changed native identity",
        )?;
        require(
            server
                .read()
                .sessions()
                .map_err(error)?
                .iter()
                .filter(|row| row.name == name)
                .count()
                == 1,
            "cutpoint recovery duplicated session",
        )?;
        cli(airship, &["close", &name])?;
        for file in ["cut-paused", "cut-release"] {
            fs::remove_file(root.join(file))?;
        }
    }
    fs::write(root.join("cut-mode"), "dead-client")?;
    let mut rpc = request(
        CommandId::Start,
        json!({"name":"dead-client","runtime":"claude","resume":session,"idle":true}),
        &key()?,
    )?;
    let operation = accepted(&mut rpc)?;
    drop(rpc);
    let shown = wait(|| {
        let shown = cli(airship, &["show", "dead-client"])?;
        Ok((shown["unit"]["activity"] == "stopped").then_some(shown))
    })?;
    let launch = shown["unit"]["launch_id"].clone();
    require(
        cli(airship, &["operation", "show", &operation])?["operation"]["outcome"]
            == "not_attempted",
        "dead client lacked durable absence proof",
    )?;
    fs::remove_file(root.join("cut-mode"))?;
    cli(airship, &["restart", "dead-client"])?;
    require(
        cli(airship, &["show", "dead-client"])?["unit"]["launch_id"] != launch,
        "proven absent launch could not get a new ID",
    )?;
    require(
        cli(airship, &["operation", "show", &operation])?["operation"]["outcome"]
            == "not_attempted",
        "restart changed the proven absent launch outcome",
    )?;
    cli(airship, &["close", "dead-client"])?;
    Ok(daemon)
}

pub(super) fn managers(
    root: &Path,
    airship: &Path,
    server: &airship_engine::host::tmux::ManagedServer,
    mut daemon: OwnedChild,
    session: &str,
) -> io::Result<OwnedChild> {
    use airship_engine::install::manager::{Backend, definition};
    cli(
        airship,
        &[
            "start",
            "manager-matrix",
            "--runtime",
            "claude",
            "--resume",
            session,
            "--idle",
        ],
    )?;
    cli(
        airship,
        &[
            "set",
            "manager-matrix",
            "--model",
            "fixture-next",
            "--apply",
            "next-restart",
        ],
    )?;
    let shown = cli(airship, &["show", "manager-matrix"])?;
    let launch = shown["unit"]["launch_id"].clone();
    let pane = server
        .read()
        .panes()
        .map_err(error)?
        .into_iter()
        .find(|pane| pane.session == "manager-matrix")
        .ok_or_else(|| error("manager pane"))?;
    let identity = NativeProcessInspector.inspect(pane.pid)?.identity;
    let tmux_session = server
        .read()
        .sessions()
        .map_err(error)?
        .into_iter()
        .find(|session| session.name == "manager-matrix")
        .ok_or_else(|| error("manager session"))?
        .id;
    let home =
        PathBuf::from(std::env::var_os("AIRSHIP_HOME").ok_or_else(|| error("manager home"))?);
    for backend in [Backend::Launchd, Backend::Systemd] {
        let label = if backend == Backend::Launchd {
            "party.airship.service"
        } else {
            "airship.service"
        };
        let body = definition(
            backend,
            label,
            &[
                airship.display().to_string(),
                "service".into(),
                "run".into(),
            ],
            &home,
        )?;
        require(
            if backend == Backend::Launchd {
                body.contains("<key>AbandonProcessGroup</key><true/>")
            } else {
                body.contains("KillMode=process")
            },
            "manager definition would terminate independent units",
        )?;
        for action in ["stop", "restart", "upgrade", "bootstrap"] {
            fs::write(
                root.join("injected-manager-action"),
                format!("{backend:?}:{action}"),
            )?;
            if action == "stop" || action == "restart" {
                cli(airship, &["service", "stop", "--operator"])?;
                require(
                    daemon.wait(Duration::from_secs(10))?.success(),
                    "injected service stop failed",
                )?;
            } else {
                drop(daemon);
            }
            require(
                NativeProcessInspector.inspect(pane.pid)?.identity == identity,
                "manager action terminated independent runtime",
            )?;
            daemon = service(airship, root)?;
            let after = cli(airship, &["show", "manager-matrix"])?;
            require(
                after["unit"]["launch_id"] == launch
                    && after["unit"]["session_id"] == session
                    && after["unit"]["pending"]["model"] == "fixture-next",
                "manager action lost launch/session/pending work",
            )?;
            require(
                server
                    .read()
                    .sessions()
                    .map_err(error)?
                    .iter()
                    .any(|session| session.name == "manager-matrix" && session.id == tmux_session)
                    && NativeProcessInspector.inspect(pane.pid)?.identity == identity,
                "manager action changed bootstrap process/session",
            )?;
        }
    }
    cli(airship, &["close", "manager-matrix"])?;
    Ok(daemon)
}
