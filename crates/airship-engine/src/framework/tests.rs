use super::*;
use std::fs;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT: AtomicU64 = AtomicU64::new(0);
struct Fixture(PathBuf);
impl Fixture {
    fn new() -> std::result::Result<Self, Box<dyn std::error::Error>> {
        let path = std::env::temp_dir().join(format!(
            "airship-test-framework-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path)?;
        Ok(Self(path.canonicalize()?))
    }
    fn layer(
        &self,
        name: &str,
        extra: Value,
    ) -> std::result::Result<PathBuf, Box<dyn std::error::Error>> {
        let path = self.0.join("frameworks").join(name);
        fs::create_dir_all(&path)?;
        let mut value = json!({"api":1,"name":name,"version":"1.0.0","summary":"fixture","requires_core":">=1.0,<2"});
        for (key, value_extra) in extra.as_object().into_iter().flatten() {
            value[key] = value_extra.clone();
        }
        fs::write(path.join("framework.json"), value.to_string())?;
        Ok(path)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn inheritance_and_field_provenance() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let fixture = Fixture::new()?;
    let parent = fixture.layer("parent", json!({"roles":{"work":{"kind":"lane","run":"bin/worker","tier":"normal"},"other":{"kind":"lane"}},"tiers":{"default":"normal","levels":{"normal":{"effort":{"*":"low"}}}},"settings":{"limit":{"type":"int","default":4}},"brief":{"sections":[{"id":"a","file":"a.md"},{"id":"b","file":"b.md"}]},"ticks":{"checks":[{"id":"one","exec":"bin/tick","every_minutes":10},{"id":"two","exec":"bin/tick","every_minutes":10}]},"move":{"carry":["a"]}}))?;
    fixture.layer("child", json!({"extends":"parent","roles":{"work":{"$merge":true,"tier":"hard"},"other":null},"tiers":{"levels":{"hard":{"effort":{"*":"high"}}}},"settings":{"limit":{"default":5}},"brief":{"sections":[{"id":"a","remove":true},{"id":"c","file":"c.md","before":"b"}]},"ticks":{"checks":[{"id":"one","enabled":false},{"id":"two","every_minutes":20}]},"move":{"carry":["b"]}}))?;
    let framework = Loader::new(&fixture.0).load("child", &Value::Null)?;
    assert_eq!(framework.role_order, ["work"]);
    assert_eq!(framework.roles["work"].tier.as_deref(), Some("hard"));
    let entry = framework
        .entry_point("/roles/work/run")?
        .ok_or("missing entry")?;
    assert_eq!(entry.path, parent.join("bin/worker"));
    assert_eq!(entry.directory, parent);
    assert_eq!(
        framework.provenance["/roles/work/tier"].identity,
        "child@1.0.0"
    );
    assert_eq!(framework.document["brief"]["sections"][0]["id"], "c");
    assert_eq!(framework.ticks.len(), 1);
    assert_eq!(framework.ticks[0].every_minutes, 20.0);
    assert_eq!(
        framework
            .entry_point("/ticks/checks/0/exec")?
            .ok_or("missing tick")?
            .directory,
        parent
    );
    assert_eq!(framework.document["move"]["carry"], json!(["a", "b"]));
    assert_eq!(framework.settings["limit"].default, 5);
    Ok(())
}
#[test]
fn replacement_cycles_incompatibility_and_degradation()
-> std::result::Result<(), Box<dyn std::error::Error>> {
    let fixture = Fixture::new()?;
    fixture.layer("parent", json!({"roles":{"one":{"kind":"lane"}}}))?;
    fixture.layer(
        "child",
        json!({"extends":"parent","roles":{"$replace":true,"two":{"kind":"lane"}}}),
    )?;
    let loader = Loader::new(&fixture.0);
    assert_eq!(loader.load("child", &Value::Null)?.role_order, ["two"]);
    fixture.layer("cycle", json!({"extends":"cycle"}))?;
    assert_eq!(
        loader
            .load("cycle", &Value::Null)
            .err()
            .ok_or("accepted cycle")?
            .code,
        "framework_invalid"
    );
    fixture.layer("future", json!({"requires_core":">=2"}))?;
    assert_eq!(
        loader.active("future", &Value::Null).warnings[0].code,
        "framework_incompatible"
    );
    let missing = loader.active("deleted", &Value::Null);
    assert!(missing.roles.is_empty());
    assert_eq!(
        missing
            .require_role("work")
            .err()
            .ok_or("missing role accepted")?
            .code,
        "framework_missing"
    );
    fixture.layer(
        "typed",
        json!({"settings":{"x":{"type":"int","default":"bad"}}}),
    )?;
    assert!(loader.load("typed", &Value::Null).is_err());
    fixture.layer(
        "privileged",
        json!({"roles":{"worker":{"kind":"lane","caps":{"may_ask":true}}}}),
    )?;
    assert!(loader.load("privileged", &Value::Null).is_err());
    Ok(())
}
#[test]
fn block_files_order_digest_and_setting_type() -> std::result::Result<(), Box<dyn std::error::Error>>
{
    let fixture = Fixture::new()?;
    let parent = fixture.layer(
        "parent",
        json!({"roles":"roles.json","tiers":"tiers.json","settings":{"x":{"type":"bool","default":true}}}),
    )?;
    fs::write(
        parent.join("roles.json"),
        r#"{"z":{"kind":"lane"},"a":{"kind":"lane"}}"#,
    )?;
    fs::write(parent.join("tiers.json"), r#"{"levels":{"z":{},"a":{}}}"#)?;
    let loader = Loader::new(&fixture.0);
    let first = loader.load("parent", &Value::Null)?;
    assert_eq!(first.role_order, ["z", "a"]);
    assert_eq!(first.tier_order, ["z", "a"]);
    fs::write(parent.join("text.md"), "different bytes")?;
    assert_ne!(
        first.identity,
        loader.load("parent", &Value::Null)?.identity
    );
    fixture.layer(
        "child",
        json!({"extends":"parent","settings":{"x":{"type":"string","default":"x"}}}),
    )?;
    assert!(loader.load("child", &Value::Null).is_err());
    assert!(
        loader
            .load("parent", &json!({"status":{"exec":"relative"}}))
            .is_err()
    );
    Ok(())
}
#[test]
fn strict_templates_nested_and_unknown() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let context =
        json!({"yes":true,"items":[{"name":"a"},{"name":"b"}],"settings":{"merge.mode":"ask"}});
    assert_eq!(
        render(
            "{{#if yes}}{{#each items}}{{this.name}}{{/each}}{{else}}no{{/if}} {{settings.merge.mode}}",
            &context
        )?,
        "ab ask"
    );
    assert_eq!(render("{{#unless yes}}no{{/unless}}", &context)?, "");
    for source in [
        "{{missing}}",
        "{{#if yes}}x",
        "{{#each items}}{{this.unknown}}{{/each}}",
        "{{#if yes}}{{/each}}",
    ] {
        assert!(render(source, &context).is_err());
    }
    Ok(())
}
#[test]
fn interpreter_resolution_and_isolation() -> std::result::Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::new()?;
    let path = fixture.0.join("hook.py");
    fs::write(&path, "not an executable")?;
    let entry = EntryPoint {
        builtin: None,
        path,
        directory: fixture.0.clone(),
        framework: "fixture@1.0.0".into(),
    };
    assert_eq!(
        hooks::invocation(&entry, None, std::ffi::OsStr::new(""))
            .err()
            .ok_or("missing interpreter accepted")?
            .code,
        "hook_interpreter_missing"
    );
    let shim = fixture.0.join("shim");
    fs::write(&shim, "#!/bin/sh\nexit 0\n")?;
    fs::set_permissions(&shim, fs::Permissions::from_mode(0o700))?;
    assert_eq!(
        hooks::invocation(&entry, Some(&shim), std::ffi::OsStr::new(""))?.program,
        shim
    );
    assert!(
        hooks::invocation(
            &entry,
            Some(Path::new("relative")),
            std::ffi::OsStr::new("/usr/bin")
        )
        .is_err()
    );
    assert_eq!(hooks::isolation("refresh.busy")?, hooks::Isolation::Busy);
    assert_eq!(
        hooks::isolation("status.collect")?,
        hooks::Isolation::KeepStaleCache
    );
    Ok(())
}

#[cfg(target_os = "macos")]
#[test]
fn hook_dispatch_contained() -> std::result::Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::PermissionsExt;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};
    if std::env::var_os("AIRSHIP_FRAMEWORK_HOOK_FIXTURE").is_some() {
        return hook_cases();
    }
    let fixture = Fixture::new()?;
    let binary = std::env::current_exe()?.canonicalize()?;
    let profile = fixture.0.join("profile.sb");
    let quote = |path: &Path| -> std::result::Result<String, Box<dyn std::error::Error>> {
        let text = path.to_str().ok_or("non UTF-8 fixture path")?;
        if text.contains(['\n', '\r', '"', '\\']) {
            return Err("invalid profile path".into());
        }
        Ok(format!("\"{text}\""))
    };
    fs::write(
        &profile,
        format!(
            "(version 1)\n(deny default)\n(allow file-read* sysctl-read process-info* process-fork)\n(allow signal)\n(allow file-write* (subpath {}))\n(allow process-exec (literal {}) (literal \"/bin/sh\") (literal \"/bin/bash\") (literal \"/bin/sleep\") (subpath {}))\n",
            quote(&fixture.0)?,
            quote(&binary)?,
            quote(&fixture.0)?
        ),
    )?;
    let home = fixture.0.join("home");
    fs::create_dir(&home)?;
    fs::set_permissions(&home, fs::Permissions::from_mode(0o700))?;
    let mut child = Command::new("/usr/bin/sandbox-exec")
        .args(["-f"])
        .arg(&profile)
        .arg(binary)
        .args([
            "--exact",
            "framework::tests::hook_dispatch_contained",
            "--nocapture",
        ])
        .env_clear()
        .env("PATH", "/bin:/usr/bin")
        .env("HOME", &home)
        .env("AIRSHIP_HOME", home.join(".airship"))
        .env("TMPDIR", &fixture.0)
        .env("AIRSHIP_FRAMEWORK_HOOK_FIXTURE", "1")
        .env("AIRSHIP_TEST_NO_SERVICES", "1")
        .stdin(Stdio::null())
        .spawn()?;
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(status) = child.try_wait()? {
            if !status.success() {
                return Err("contained hook tests failed".into());
            }
            break;
        }
        if Instant::now() >= deadline {
            child.kill()?;
            child.wait()?;
            return Err("contained hook test deadline".into());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Ok(())
}
#[cfg(target_os = "macos")]
fn hook_cases() -> std::result::Result<(), Box<dyn std::error::Error>> {
    use hooks::{Context, dispatch};
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, Instant};
    let fixture = Fixture::new()?;
    let context = Context {
        home: fixture.0.clone(),
        airship_bin: std::env::current_exe()?,
        host: "fixture-host".into(),
        path: "/bin:/usr/bin".into(),
        python: None,
        environment: BTreeMap::from([
            ("AIRSHIP_UNIT".into(), "forged".into()),
            ("TMUX_PANE".into(), "forged".into()),
        ]),
    };
    let entry = EntryPoint {
        builtin: None,
        path: fixture.0.join("hook"),
        directory: fixture.0.clone(),
        framework: "fixture@1.0.0".into(),
    };
    let write = |script: &str| -> std::io::Result<()> {
        fs::write(&entry.path, format!("#!/bin/sh\n{script}\n"))?;
        fs::set_permissions(&entry.path, fs::Permissions::from_mode(0o700))
    };
    let request = json!({"api":1,"input":{},"dry_run":true});
    write(
        "read -r input\n[ -z \"${AIRSHIP_UNIT:-}\" ] && [ -z \"${TMUX_PANE:-}\" ] || exit 3\n[ \"$AIRSHIP_TEST_NO_SERVICES\" = 1 ] || exit 4\nprintf '%s' '{\"api\":1,\"ok\":true,\"result\":{}}'",
    )?;
    dispatch(
        &entry,
        "describe",
        &request,
        &context,
        Duration::from_secs(1),
    )
    .map_err(|failure| format!("{:?}", failure))?;
    for script in [
        "printf 'crashed\\n' >&2; exit 1",
        "printf 'garbage'",
        "printf '%s' '{\"api\":1,\"ok\":false}'",
        "i=0; while [ $i -lt 18000 ]; do printf '%080d' 0; i=$((i+1)); done",
    ] {
        write(script)?;
        assert!(
            dispatch(
                &entry,
                "tick.check",
                &request,
                &context,
                Duration::from_secs(2)
            )
            .is_err()
        );
    }
    write("printf 'crashed\\n' >&2; exit 1")?;
    assert_eq!(
        dispatch(
            &entry,
            "describe",
            &request,
            &context,
            Duration::from_secs(1)
        )
        .err()
        .ok_or("crash accepted")?
        .stderr_tail,
        "crashed"
    );
    write("/bin/sleep 10 &\nprintf '%s' \"$!\" > descendant.pid\nwait")?;
    let start = Instant::now();
    assert!(
        dispatch(
            &entry,
            "refresh.busy",
            &request,
            &context,
            Duration::from_millis(100)
        )
        .is_err()
    );
    assert!(start.elapsed() < Duration::from_secs(2));
    let descendant: i32 = fs::read_to_string(fixture.0.join("descendant.pid"))?.parse()?;
    let ended = || {
        libproc::libproc::proc_pid::pidinfo::<libproc::libproc::bsd_info::BSDInfo>(descendant, 0)
            .map_or(true, |info| info.pbi_status == 5)
    };
    for _ in 0..100 {
        if ended() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(ended());
    write("\"$AIRSHIP_BIN\" --exact framework::tests::detached_stdout --nocapture &\nwait")?;
    let start = Instant::now();
    assert!(
        dispatch(
            &entry,
            "tick.check",
            &request,
            &context,
            Duration::from_millis(100)
        )
        .is_err()
    );
    assert!(start.elapsed() < Duration::from_millis(500));
    std::thread::sleep(Duration::from_millis(1100));
    let py = fixture.0.join("custom.py");
    fs::write(&py, "fixture input without shebang")?;
    let shim = fixture.0.join("interpreter");
    fs::write(
        &shim,
        "#!/bin/sh\n[ -f \"$1\" ] || exit 3\nprintf '%s' '{\"api\":1,\"ok\":true,\"result\":{\"shim\":true}}'\n",
    )?;
    fs::set_permissions(&shim, fs::Permissions::from_mode(0o700))?;
    let context = Context {
        python: Some(shim),
        path: "".into(),
        ..context
    };
    let py_entry = EntryPoint { path: py, ..entry };
    assert_eq!(
        dispatch(
            &py_entry,
            "describe",
            &request,
            &context,
            Duration::from_secs(1)
        )
        .map_err(|failure| failure.failure)?
        .response["result"]["shim"],
        true
    );
    Ok(())
}

#[cfg(target_os = "macos")]
#[test]
fn detached_stdout() -> std::result::Result<(), Box<dyn std::error::Error>> {
    if std::env::var_os("AIRSHIP_HOOK").is_some() {
        nix::unistd::setsid()?;
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
    Ok(())
}

#[test]
fn base_paths_templates_and_setting_values() -> std::result::Result<(), Box<dyn std::error::Error>>
{
    let fixture = Fixture::new()?;
    let parent = fixture.layer("parent", json!({"roles":{"worker":{"kind":"lane","prompt":"prompt.md","name":"work-{{slug}}"}},"settings":{"choice":{"type":"enum","enum":["a","b"],"default":"a"}}}))?;
    fs::write(parent.join("prompt.md"), "Hello {{host.label}}")?;
    fixture.layer(
        "child",
        json!({"extends":"parent","roles":{"worker":{"$merge":true,"prompt":"$base/prompt.md"}}}),
    )?;
    let mut loader = Loader::new(&fixture.0);
    let framework = loader.load("child", &Value::Null)?;
    assert_eq!(
        framework.read_text("/roles/worker/prompt")?.as_deref(),
        Some("Hello {{host.label}}")
    );
    framework.validate(&json!({"slug":"fixture","host":{"label":"fixture-host"}}))?;
    assert!(
        framework
            .validate(&json!({"slug":"fixture","host":{}}))
            .is_err()
    );
    loader.setting_overrides = json!({"choice":"b"});
    let changed = loader.load("child", &Value::Null)?;
    assert_ne!(framework.identity, changed.identity);
    assert_eq!(changed.values["choice"], "b");
    loader.setting_overrides = json!({"choice":"bad"});
    assert!(loader.load("child", &Value::Null).is_err());
    fixture.layer(
        "escape",
        json!({"roles":{"worker":{"kind":"lane","run":"../escape.sh"}}}),
    )?;
    assert!(loader.load("escape", &Value::Null).is_err());
    Ok(())
}

#[test]
fn semver_and_strict_manifest_validation() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let fixture = Fixture::new()?;
    fixture.layer(
        "release",
        json!({"version":"1.0.0-rc.1+fixture","requires_core":">=1.0.0-rc.1,<2"}),
    )?;
    let mut loader = Loader::new(&fixture.0);
    loader.load("release", &Value::Null)?;
    loader.core_version = "1.0.0-rc.0";
    assert_eq!(
        loader
            .load("release", &Value::Null)
            .err()
            .ok_or("incompatible prerelease accepted")?
            .code,
        "framework_incompatible"
    );
    fixture.layer("unknown", json!({"extra":"future"}))?;
    loader.core_version = "1.0.0";
    assert_eq!(loader.load("unknown", &Value::Null)?.warnings.len(), 1);
    loader.strict = true;
    assert!(loader.load("unknown", &Value::Null).is_err());
    Ok(())
}

#[test]
fn repository_data_layer_cannot_add_roles_or_executables()
-> std::result::Result<(), Box<dyn std::error::Error>> {
    let fixture = Fixture::new()?;
    fixture.layer(
        "parent",
        json!({"roles":{"worker":{"kind":"lane","run":"bin/work"}}}),
    )?;
    let mut loader = Loader::new(&fixture.0);
    loader.repo_overlay = Some((
        fixture.0.clone(),
        json!({"roles":{"worker":{"vars":{"title":"overlay"}}}}),
    ));
    let framework = loader.load("parent", &Value::Null)?;
    assert_eq!(framework.roles["worker"].fields["vars"]["title"], "overlay");
    assert!(framework.roles["worker"].run.is_some());
    loader.repo_overlay = Some((fixture.0.clone(), json!({"roles":{"new":{"vars":{}}}})));
    assert!(loader.load("parent", &Value::Null).is_err());
    let ignored = loader.active("parent", &Value::Null);
    assert!(ignored.failure.is_none());
    assert_eq!(ignored.role_order, ["worker"]);
    assert_eq!(ignored.warnings.len(), 1);
    loader.repo_overlay = Some((fixture.0.clone(), json!({"status":{"exec":"bin/status"}})));
    assert!(loader.load("parent", &Value::Null).is_err());
    Ok(())
}
