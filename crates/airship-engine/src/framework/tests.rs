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
fn native_entrypoints_keep_inherited_trust_through_home_aliases()
-> std::result::Result<(), Box<dyn std::error::Error>> {
    let fixture = Fixture::new()?;
    let alias = fixture.0.join("alias");
    std::os::unix::fs::symlink(&fixture.0, &alias)?;
    let manifest = br#"{"api":1,"name":"builtin","version":"1.0.0","summary":"fixture","requires_core":">=1.0,<2","roles":{"work":{"kind":"lane","run":{"builtin":"fixture.runner"}}}}"#;
    fixture.layer(
        "child",
        json!({"extends":"builtin","roles":{"work":{"$merge":true,"summary":"Inherited runner"}}}),
    )?;
    let mut loader = Loader::new(&alias);
    loader.native_modes.insert("fixture.runner");
    loader.bundled.insert("builtin/framework.json", manifest);
    let inherited = loader.load("child", &Value::Null)?;
    assert_eq!(
        inherited
            .entry_point("/roles/work/run")?
            .ok_or("runner")?
            .builtin
            .as_deref(),
        Some("fixture.runner")
    );
    assert!(inherited.warnings.is_empty());
    let builtin = fixture.0.join("lib/frameworks/builtin");
    fs::create_dir_all(&builtin)?;
    fs::write(builtin.join("framework.json"), manifest)?;
    let inherited = loader.load("child", &Value::Null)?;
    assert_eq!(
        inherited
            .entry_point("/roles/work/run")?
            .ok_or("runner")?
            .directory,
        builtin
    );
    let chain = publish::chain(&loader, &inherited)?;
    assert!(chain[0].builtin);
    assert!(!chain[1].builtin);
    let destination = fixture.0.join("destination");
    fs::create_dir(&destination)?;
    fs::write(destination.join("host.json"), b"{}")?;
    use std::os::unix::fs::MetadataExt;
    let paths = crate::paths::Paths::resolve(&destination, fs::metadata(&destination)?.uid())?;
    let owner = paths.acquire_owner()?;
    publish::publish_sync(
        &paths,
        &owner,
        "synthetic-native-sync",
        &publish::Sync {
            active: "child".into(),
            entries: chain,
        },
    )?;
    let mut destination_loader = Loader::new(paths.home());
    destination_loader.native_modes.insert("fixture.runner");
    let synchronized = destination_loader.load("child", &Value::Null)?;
    assert!(synchronized.warnings.is_empty());
    assert_eq!(
        synchronized
            .entry_point("/roles/work/run")?
            .ok_or("synchronized runner")?
            .directory,
        destination.join("lib/frameworks/builtin")
    );
    fixture.layer("forged", json!({"extends":"builtin","roles":{"work":{"$merge":true,"run":{"builtin":"fixture.runner"}}}}))?;
    assert_eq!(
        loader
            .load("forged", &Value::Null)
            .err()
            .ok_or("forged mode accepted")?
            .code,
        "framework_invalid"
    );
    loader.native_modes.clear();
    assert_eq!(
        loader
            .load("child", &Value::Null)
            .err()
            .ok_or("unknown mode accepted")?
            .code,
        "framework_invalid"
    );
    Ok(())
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
    if std::env::var_os("AIRSHIP_FRAMEWORK_REVIEW_FIXTURE").is_some() {
        return hook_review_cases();
    }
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
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn hook_cases() -> std::result::Result<(), Box<dyn std::error::Error>> {
    use hooks::{Context, dispatch};
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, Instant};
    hook_review_cases()?;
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
    write("exec 0<&-\nprintf '%s' '{\"api\":1,\"ok\":true,\"result\":{\"unread\":true}}'")?;
    let unread = json!({"api":1,"input":{"large":"x".repeat(768 * 1024)}});
    let reply = dispatch(
        &entry,
        "describe",
        &unread,
        &context,
        Duration::from_secs(2),
    )
    .map_err(|failure| failure.failure)?;
    assert_eq!(reply.response["result"]["unread"], true);
    write("exec 0<&-\nexit 7")?;
    assert!(
        dispatch(
            &entry,
            "describe",
            &unread,
            &context,
            Duration::from_secs(2)
        )
        .is_err()
    );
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
    #[cfg(target_os = "macos")]
    let ended = || {
        libproc::libproc::proc_pid::pidinfo::<libproc::libproc::bsd_info::BSDInfo>(descendant, 0)
            .map_or(true, |info| info.pbi_status == 5)
    };
    #[cfg(target_os = "linux")]
    let ended = || {
        fs::read_to_string(format!("/proc/{descendant}/stat")).map_or(true, |stat| {
            stat.rsplit_once(") ")
                .is_some_and(|(_, fields)| fields.starts_with('Z'))
        })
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

#[cfg(any(target_os = "macos", target_os = "linux"))]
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

#[test]
fn repository_brief_confinement() -> std::result::Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::symlink;
    let fixture = Fixture::new()?;
    fixture.layer("parent", json!({"roles":{"worker":{}}}))?;
    let overlay = fixture.0.join(".airship");
    fs::create_dir(&overlay)?;
    let outside = fixture.0.join("outside.txt");
    fs::write(&outside, "outside")?;
    fs::write(overlay.join("inside.md"), "inside")?;
    symlink(&outside, overlay.join("escape.md"))?;
    let mut loader = Loader::new(&fixture.0);
    for section in [
        json!({"id":"outside","file":outside,"for":["lane"]}),
        json!({"id":"outside","file":"../outside.txt"}),
        json!({"id":"outside","file":"escape.md"}),
        json!({"id":"outside","file":{"builtin":"fixture"}}),
        json!({"id":"outside","file":"inside.md","exec":"bin/untrusted"}),
        json!({"id":"outside","run":"bin/untrusted"}),
        json!({"id":"outside","resolve":"bin/untrusted"}),
        json!({"id":"outside","for":"lane"}),
        json!({"id":5,"file":"inside.md"}),
        json!({"id":"outside","when":false}),
    ] {
        loader.repo_overlay = Some((overlay.clone(), json!({"brief":{"sections":[section]}})));
        assert_eq!(
            loader
                .load("parent", &Value::Null)
                .err()
                .ok_or("accepted invalid overlay")?
                .code,
            "framework_invalid"
        );
        let active = loader.active("parent", &Value::Null);
        assert!(active.failure.is_none());
        assert_eq!(active.role_order, ["worker"]);
        assert!(active.document["brief"].is_null());
        assert_eq!(active.warnings[0].code, "framework_invalid");
    }
    loader.repo_overlay = Some((
        overlay.clone(),
        json!({"brief":{"sections":[{"id":"inside","file":"inside.md","for":["lane"]}]}}),
    ));
    let loaded = loader.load("parent", &Value::Null)?;
    fs::remove_file(overlay.join("inside.md"))?;
    symlink(outside, overlay.join("inside.md"))?;
    assert_eq!(
        loaded.read_text("/brief/sections/0/file")?.as_deref(),
        Some("inside")
    );
    Ok(())
}

#[test]
fn tick_interval_is_a_positive_integer() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let fixture = Fixture::new()?;
    let loader = Loader::new(&fixture.0);
    for minutes in [
        json!(0),
        json!(-1),
        json!(0.5),
        json!(1.0),
        json!(true),
        json!("1"),
    ] {
        fixture.layer("ticks", json!({"ticks":{"checks":[{"id":"fixture","exec":"bin/check","every_minutes":minutes}]}}))?;
        assert_eq!(
            loader
                .load("ticks", &Value::Null)
                .err()
                .ok_or("accepted invalid interval")?
                .code,
            "framework_invalid"
        );
        let active = loader.active("ticks", &Value::Null);
        assert!(active.identity.starts_with("none@"));
        assert!(active.ticks.is_empty());
        assert_eq!(active.warnings[0].code, "framework_invalid");
    }
    fixture.layer(
        "ticks",
        json!({"ticks":{"checks":[{"id":"fixture","exec":"bin/check","every_minutes":1}]}}),
    )?;
    assert_eq!(
        loader.load("ticks", &Value::Null)?.ticks[0].every_minutes,
        1.0
    );
    Ok(())
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn hook_review_cases() -> std::result::Result<(), Box<dyn std::error::Error>> {
    use hooks::{Context, dispatch};
    use std::time::{Duration, Instant};
    let fixture = Fixture::new()?;
    let declaring = fixture.0.join("declaring");
    let workspace = fixture.0.join("workspace");
    fs::create_dir(&declaring)?;
    fs::create_dir(&workspace)?;
    fs::write(workspace.join("workspace.marker"), "workspace")?;
    let context = Context {
        home: fixture.0.clone(),
        airship_bin: std::env::current_exe()?,
        host: "fixture-host".into(),
        path: "relative-bin".into(),
        python: None,
        environment: BTreeMap::new(),
    };
    fs::create_dir(declaring.join("relative-bin"))?;
    std::os::unix::fs::symlink("/bin/sh", declaring.join("relative-bin/python3"))?;
    let entry = EntryPoint {
        builtin: None,
        path: declaring.join("hook.py"),
        directory: declaring.clone(),
        framework: "fixture@1.0.0".into(),
    };
    fs::write(
        &entry.path,
        "[ -f workspace.marker ] && marker=true || marker=false\nprintf '{\"api\":1,\"ok\":true,\"cwd\":\"%s\",\"declaring\":\"%s\",\"marker\":%s}' \"$PWD\" \"$AIRSHIP_FRAMEWORK_DIR\" \"$marker\"\n",
    )?;
    let request = json!({"api":1,"input":{"root":workspace}});
    for hook in ["move.rehydrate", "status.collect"] {
        let reply = dispatch(&entry, hook, &request, &context, Duration::from_secs(1))
            .map_err(|failure| failure.failure)?;
        assert_eq!(
            reply.response["cwd"],
            if hook == "move.rehydrate" {
                workspace.to_string_lossy()
            } else {
                declaring.to_string_lossy()
            }
            .as_ref()
        );
        assert_eq!(
            reply.response["declaring"],
            declaring.to_string_lossy().as_ref()
        );
        assert_eq!(reply.response["marker"], hook == "move.rehydrate");
    }
    assert!(
        dispatch(
            &entry,
            "move.rehydrate",
            &json!({"input":{}}),
            &context,
            Duration::from_secs(1)
        )
        .is_err()
    );
    fs::write(
        &entry.path,
        "printf started > expired.marker\nprintf '%s' '{\"api\":1,\"ok\":true}'\n",
    )?;
    assert_eq!(
        dispatch(&entry, "refresh.busy", &request, &context, Duration::ZERO)
            .err()
            .ok_or("expired hook accepted")?
            .failure
            .code,
        "framework_hook_failed"
    );
    assert!(!declaring.join("expired.marker").exists());
    fs::write(
        &entry.path,
        "printf started > \"$1.marker\"\n/bin/sleep 2\nprintf '%s' '{\"api\":1,\"ok\":true}'\n",
    )?;
    std::thread::scope(
        |scope| -> std::result::Result<(), Box<dyn std::error::Error>> {
            let mut workers = Vec::new();
            for index in 0..4 {
                let entry = &entry;
                let context = &context;
                let request = &request;
                workers.push(scope.spawn(move || {
                    dispatch(
                        entry,
                        &format!("collector-{index}"),
                        request,
                        context,
                        Duration::from_secs(2),
                    )
                }));
            }
            let deadline = Instant::now() + Duration::from_secs(1);
            while !(0..4).all(|index| {
                declaring
                    .join(format!("collector-{index}.marker"))
                    .is_file()
            }) {
                if Instant::now() >= deadline {
                    return Err("collector admission deadline".into());
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            let start = Instant::now();
            for hook in ["refresh.busy", "role.resolve"] {
                let failure = dispatch(&entry, hook, &request, &context, Duration::from_millis(50))
                    .err()
                    .ok_or("saturated hook admitted")?;
                assert_eq!(failure.failure.code, "framework_hook_failed");
                assert!(!declaring.join(format!("{hook}.marker")).exists());
            }
            assert!(start.elapsed() < Duration::from_millis(250));
            let pool = tokio::runtime::Builder::new_current_thread()
                .max_blocking_threads(1)
                .build()?;
            let pooled_entry = entry.clone();
            let pooled_request = request.clone();
            let pooled_context = Context {
                home: context.home.clone(),
                airship_bin: context.airship_bin.clone(),
                host: context.host.clone(),
                path: context.path.clone(),
                python: context.python.clone(),
                environment: context.environment.clone(),
            };
            let callback_start = Instant::now();
            let rejected = pool.spawn_blocking(move || {
                dispatch(
                    &pooled_entry,
                    "refresh.busy",
                    &pooled_request,
                    &pooled_context,
                    Duration::from_millis(50),
                )
            });
            let callback = pool.spawn_blocking(|| 42);
            pool.block_on(async {
                assert!(rejected.await?.is_err());
                assert_eq!(callback.await?, 42);
                Ok::<(), tokio::task::JoinError>(())
            })?;
            assert!(callback_start.elapsed() < Duration::from_millis(250));
            for worker in workers {
                let _ = worker.join().map_err(|_| "collector panicked")?;
            }
            assert!(!declaring.join("refresh.busy.marker").exists());
            Ok(())
        },
    )?;
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires the offline Linux hook container leg"]
fn hook_dispatch_contained() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let root = PathBuf::from(
        std::env::var_os("AIRSHIP_FRAMEWORK_HOOK_FIXTURE").ok_or("missing hook fixture")?,
    );
    assert_eq!(
        std::env::var("AIRSHIP_TEST_NO_SERVICES").as_deref(),
        Ok("1")
    );
    assert!(root.is_dir());
    hook_cases()?;
    fs::write(root.join("hooks-passed"), "framework hook cases passed")?;
    Ok(())
}
