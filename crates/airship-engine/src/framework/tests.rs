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
    assert_eq!(
        render(
            "{{#each items}}{{this.name}}[{{this.weight}}]{{/each}} [{{settings.labels.light}}]",
            &context
        )?,
        "a[]b[] []"
    );
    for source in [
        "{{missing}}",
        "{{settings.labels.other}}",
        "{{#if yes}}x",
        "{{#each items}}{{this.unknown}}{{/each}}",
        "{{#if yes}}{{/each}}",
    ] {
        assert!(render(source, &context).is_err());
    }
    Ok(())
}
#[test]
fn display_formats_optional_maps_and_lists() -> std::result::Result<(), Box<dyn std::error::Error>>
{
    for (value, expected) in [
        (json!({"one":"low","two":"low"}), "low"),
        (json!({"one":"low","two":"high"}), "one low, two high"),
        (json!({"one":null,"two":""}), ""),
        (json!({}), ""),
        (
            json!([{"runtime":"one","model":"fixture"}]),
            "model fixture, runtime one",
        ),
    ] {
        assert_eq!(
            render("{{display value}}", &json!({"value":value}))?,
            expected
        );
    }
    assert!(render("{{display unknown}}", &json!({})).is_err());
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
    loader.setting_overrides = json!({"choice":"b","removed.setting":"saved"});
    let retired = loader.load("child", &Value::Null)?;
    assert_eq!(retired.identity, changed.identity);
    assert_eq!(retired.values, changed.values);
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
    for flags in [
        json!([{"name":"title","type":"string","default":"x"}]),
        json!([{"name":"title","default":"x"}]),
        json!([{"name":"model","type":"text","default":"x"}]),
        json!([{"name":"dry-run","type":"bool"}]),
        json!([{"name":"help","type":"bool"}]),
        json!([{"name":"--title","type":"text"}]),
        json!([{"type":"text"}]),
        json!([{"name":"title","type":"text"},{"name":"title","type":"bool"}]),
        json!([{"name":"title","type":"text","default":false}]),
        json!([{"name":"strict","type":"bool","default":"true"}]),
        json!([{"name":"items","type":"list","default":"a,b"}]),
        json!([{"name":"items","type":"list","default":["a"," "]}]),
    ] {
        fixture.layer("sample", json!({"roles":{"inspect":{"flags":flags}}}))?;
        let failure = loader
            .load("sample", &Value::Null)
            .err()
            .ok_or("invalid flags accepted")?;
        assert_eq!(failure.code, "framework_invalid", "{flags}");
        assert!(failure.message.contains("inspect"), "{failure}");
        if let Some(name) = flags[0]["name"].as_str() {
            assert!(failure.message.contains(name), "{failure}");
        }
    }
    fixture.layer(
        "sample",
        json!({"roles":{"inspect":{"flags":[
            {"name":"title","type":"text","default":null}
        ]}}}),
    )?;
    loader.load("sample", &Value::Null)?.validate(&json!({}))?;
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
fn tick_interval_is_positive_and_the_completion_gap_has_a_floor()
-> std::result::Result<(), Box<dyn std::error::Error>> {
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
    for gap in [json!(59), json!(0), json!(60.0), json!("60")] {
        fixture.layer("ticks", json!({"ticks":{"completion_gap_seconds":gap}}))?;
        let refused = loader.load("ticks", &Value::Null).err();
        assert_eq!(
            refused.ok_or("accepted invalid gap")?.code,
            "framework_invalid"
        );
    }
    fixture.layer("ticks", json!({"ticks":{"completion_gap_seconds":60}}))?;
    loader.load("ticks", &Value::Null)?;
    Ok(())
}
