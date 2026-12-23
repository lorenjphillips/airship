use super::*;
use crate::moves::arrival::Arriving;
use airship_protocol::ipc::bulk::Content;
use serde_json::{Value, json};
use std::os::unix::fs::{PermissionsExt, symlink};

type TestResult<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

const ID: &str = "mv-20300101T000000-sample-abcd";
const FINISHED: u64 = 1000;
const DUE: u64 = FINISHED + 7 * DAY;
const HERE: &str = "box-a";
const THERE: &str = "box-b";

struct Fixture {
    root: PathBuf,
    view: View,
}

fn record(role: &str, state: &str, source: &str, destination: &str) -> TestResult<Record> {
    Ok(serde_json::from_value(json!({
        "binding":{"id":ID,"unit":"u-sample","source":source,"destination":destination,
            "source_generation":"g","destination_generation":"g","source_launch":"l"},
        "role":role,"state":state,"phase":"finalize","name":"sample","revision":1,
        "driver":{"host":source,"operation":"op","service_generation":"g","epoch":1,"beat":0},
        "spec":{},"report":{},"created":1,"updated":FINISHED
    }))?)
}

impl Fixture {
    fn new([leaving, arriving]: [&str; 2], [from, to]: [&str; 2]) -> TestResult<Self> {
        let name = format!("airship-cleanup-{}", crate::operations::random_hex(8)?);
        let root = std::env::temp_dir().canonicalize()?.join(name);
        fs::create_dir_all(root.join("moves").join(ID))?;
        let view = View {
            source: Some(record("source", leaving, from, to)?),
            destination: Some(record("destination", arriving, from, to)?),
            attempts: vec![],
            events: vec![],
        };
        Ok(Self { root, view })
    }

    fn destination(state: &str) -> TestResult<Self> {
        Self::new(["leased", state], [THERE, HERE])
    }

    fn source(state: &str) -> TestResult<Self> {
        Self::new([state, "live"], [HERE, THERE])
    }

    fn report(mut self, report: Value) -> Self {
        let source = self.view.source.iter_mut();
        for record in source.chain(&mut self.view.destination) {
            record.report = report.clone();
        }
        self
    }

    fn landed(state: &str, repository: bool) -> TestResult<Self> {
        let mut fixture = Self::destination(state)?;
        let source = session::directory(&fixture.root, Path::new("project"))?;
        session::put(&source, Path::new("tracked"), b"first\n")?;
        if repository {
            run(&source, "init --quiet -b work")?;
            run(&source, "add --all")?;
            run(&source, "commit --quiet -m first")?;
        }
        session::put(&source, Path::new("notes"), b"carried\n")?;
        let folder = fixture.at("");
        let bundle = session::directory(&folder, Path::new("bundle"))?;
        let landing = session::directory(&folder, Path::new("workspace"))?;
        let manifest = workspace::snapshot(&source, &bundle)?;
        workspace::prepare(&bundle, &landing, &workspace::digest(&manifest)?)?;
        let blob = json!({"runtime":"sample","id":null,"files":[],"index_line":null}).to_string();
        session::put(&bundle, Path::new("session.json"), blob.as_bytes())?;
        if let Some(record) = &mut fixture.view.destination {
            record.manifest_sha256 = Some(workspace::bundle_digest(&bundle)?);
        }
        Ok(fixture)
    }

    fn copy(&self) -> TestResult<Self> {
        let mut copy = Self::destination("aborted")?;
        copy.view = self.view.clone();
        let status = std::process::Command::new("cp")
            .args(["-Rp"])
            .arg(self.at("."))
            .arg(copy.at(""))
            .status()?;
        assert!(status.success());
        Ok(copy)
    }

    fn at(&self, name: &str) -> PathBuf {
        self.root.join("moves").join(ID).join(name)
    }

    fn fill(&self, names: &[&str]) -> TestResult {
        for name in names {
            session::put(&self.at(""), &Path::new(name).join("deep/file"), b"copy")?;
        }
        Ok(())
    }

    fn cleanup(&self) -> Cleanup {
        let (home, host) = (self.root.clone(), HERE.into());
        Cleanup {
            home,
            host,
            days: 7,
        }
    }

    fn clean(&self, now: u64) -> TestResult<bool> {
        settled(self.cleanup().clean(&self.view, now, &|_, _| Ok(false)))
    }

    fn errors(&self, now: u64) -> Errors {
        let cleaned = self.cleanup().clean(&self.view, now, &|_, _| Ok(false));
        cleaned.errors
    }

    fn left(&self) -> TestResult<Vec<String>> {
        Ok(names(&self.at(""))?)
    }

    fn kept(&self, name: &str) -> Option<Reason> {
        let kept = self.cleanup().kept(&self.view, &Errors::new(), |_| false);
        let entry = kept.into_iter().find(|entry| entry.name == name)?;
        Some((entry.reason, entry.until))
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn settled(cleaned: Cleaned) -> TestResult<bool> {
    match cleaned.errors.into_values().next() {
        Some(message) => Err(message.into()),
        None => Ok(cleaned.changed),
    }
}

fn run(path: &Path, args: &str) -> TestResult {
    let user = "-c user.name=F -c user.email=f@example.invalid";
    git(path, &format!("{user} {args}"))?;
    Ok(())
}

fn mine(path: &Path, name: &str) -> TestResult {
    Ok(fs::write(path.join(name), b"mine\n")?)
}

const ALL: [&str; 7] = [
    "ahead",
    "bundle",
    "history",
    "history-unfinished",
    "precopy",
    "precopy-destination",
    "workspace",
];

#[test]
fn each_finished_record_removes_only_its_own_copies() -> TestResult {
    let destination = ["precopy", "workspace"];
    let source = [&ALL[2..4], &ALL[5..]].concat();
    let released = [&ALL[1..4], &ALL[5..]].concat();
    for (fixture, left) in [
        (Fixture::destination("committed")?, &destination[..]),
        (Fixture::destination("aborted")?, &destination),
        (Fixture::destination("expired")?, &destination),
        (Fixture::destination("live")?, &ALL),
        (Fixture::source("released")?, &released),
        (Fixture::source("rolled_back")?, &source),
        (Fixture::source("cancelled")?, &source),
        (Fixture::source("committing")?, &ALL),
    ] {
        fixture.fill(&ALL)?;
        mine(&fixture.at(""), VERDICT)?;
        assert_eq!(fixture.clean(FINISHED)?, left.len() < ALL.len());
        assert_eq!(fixture.left()?, left);
        assert!(!fixture.clean(FINISHED)?);
        assert_eq!(fixture.left()?, left);
        let kept = fixture
            .cleanup()
            .kept(&fixture.view, &Errors::new(), |_| false);
        assert_eq!(kept.len(), left.len());
    }
    Ok(())
}

fn stays_after(repository: bool, changes: &[fn(&Path) -> TestResult]) -> TestResult {
    let landed = Fixture::landed("aborted", repository)?;
    for (index, change) in changes.iter().enumerate() {
        let fixture = landed.copy()?;
        change(&fixture.at("workspace"))?;
        assert!(fixture.clean(FINISHED)?);
        assert_eq!(fixture.left()?, ["workspace"], "{index}");
        assert_eq!(fixture.kept("workspace"), Some((CHANGED, None)), "{index}");
        assert!(!fixture.clean(FINISHED)?);
    }
    Ok(())
}

#[test]
fn an_unchanged_called_off_workspace_goes_and_a_changed_plain_one_stays() -> TestResult {
    for (state, repository) in [("aborted", true), ("expired", false)] {
        let same = Fixture::landed(state, repository)?;
        assert!(same.clean(FINISHED)?);
        assert!(same.left()?.is_empty(), "{state}");
    }
    stays_after(
        false,
        &[|path| mine(path, "tracked"), |path| mine(path, "extra")],
    )
}

#[test]
fn a_repository_with_its_own_files_or_history_stays() -> TestResult {
    let ignored = |path: &Path| {
        fs::write(path.join(".git/info/exclude"), b"secret\n")?;
        mine(path, "secret")
    };
    let stash = |path: &Path| {
        mine(path, "tracked")?;
        run(path, "stash --quiet")
    };
    let detached = |path: &Path| {
        run(path, "checkout --quiet --detach")?;
        run(path, "commit --quiet --allow-empty -m mine")?;
        run(path, "checkout --quiet work")
    };
    let changes: [fn(&Path) -> TestResult; 9] = [
        |path| mine(path, "tracked"),
        |path| mine(path, "notes"),
        |path| Ok(fs::remove_file(path.join("notes"))?),
        ignored,
        stash,
        detached,
        |path| run(path, "init --quiet inner"),
        |path| run(path, "tag -a -m mine mine"),
        |path| run(path, "branch mine"),
    ];
    stays_after(true, &changes)
}

#[test]
fn a_workspace_in_use_or_without_a_trusted_copy_stays() -> TestResult {
    let used = Fixture::landed("aborted", false)?;
    let clean = |answer: Result<bool>| {
        let answer = |_: &Path, _: Option<&str>| answer.clone();
        settled(used.cleanup().clean(&used.view, FINISHED, &answer))
    };
    assert!(clean(Err(session::error("unit folders are unavailable"))).is_err());
    assert_eq!(used.left()?, ["bundle", "workspace"]);
    clean(Ok(true))?;
    assert_eq!(used.left()?, ["workspace"]);
    let kept = used.cleanup().kept(&used.view, &Errors::new(), |_| true);
    assert_eq!(kept[0].reason, "a session works here");

    let mut foreign = Fixture::landed("aborted", false)?;
    if let Some(record) = &mut foreign.view.destination {
        record.manifest_sha256 = Some("0".repeat(64));
    }
    assert!(foreign.clean(FINISHED).is_err());
    assert_eq!(foreign.left()?, ["bundle", "workspace"]);
    assert!(foreign.clean(DUE).is_err());
    assert_eq!(foreign.left()?, ["workspace"]);

    let locked = Fixture::landed("aborted", false)?;
    let notes = locked.at("workspace/notes");
    fs::set_permissions(&notes, fs::Permissions::from_mode(0o000))?;
    assert!(locked.clean(FINISHED).is_err());
    assert_ne!(locked.kept("workspace"), Some((CHANGED, None)));
    fs::set_permissions(&notes, fs::Permissions::from_mode(0o600))?;
    assert!(locked.clean(FINISHED)?);
    assert!(locked.left()?.is_empty());

    Ok(())
}

#[test]
fn an_empty_workspace_goes_only_when_called_off_and_unused() -> TestResult {
    for (state, goes) in [("aborted", true), ("expired", true), ("committed", false)] {
        let fixture = Fixture::destination(state)?;
        session::directory(&fixture.at(""), Path::new("workspace"))?;
        assert!(fixture.cleanup().waiting(ID));
        let used = |_: &Path, _: Option<&str>| Ok(true);
        let cleaned = fixture.cleanup().clean(&fixture.view, FINISHED, &used);
        assert!(!settled(cleaned)?);
        assert_eq!(fixture.left()?, ["workspace"]);
        assert_eq!(fixture.clean(FINISHED)?, goes);
        assert_eq!(fixture.left()?.is_empty(), goes);
    }
    let filled = Fixture::destination("aborted")?;
    filled.fill(&["workspace"])?;
    assert!(!filled.cleanup().waiting(ID));
    assert!(!filled.clean(u64::MAX)?);
    assert!(!remove_vacant(&filled.at("workspace"))?);
    assert!(filled.at("workspace/deep/file").exists());
    Ok(())
}

#[test]
fn a_unit_folder_is_found_inside_the_workspace_and_through_links() -> TestResult {
    let fixture = Fixture::destination("aborted")?;
    fixture.fill(&["workspace"])?;
    let workspace = fixture.at("workspace");
    let link = fixture.root.join("link");
    symlink(&workspace, &link)?;
    let unit = |cwd: &Path, closed: Value| -> TestResult<Unit> {
        Ok(serde_json::from_value(json!({
            "id":"u","name":"sample","host":HERE,"launch_id":"l","session_id":null,"pane":null,
            "phase":"stopped","diagnostic":null,"revision":1,"started":1,"closed":closed,
            "operation_id":"op",
            "spec":{"role":"agent","runtime":"sample","cwd":cwd,"permissions":"ask",
                "framework":"none","tags":{},"capabilities":[],"oneshot":false,
                "launch":{"unit":"sample","cwd":cwd,"unit_dir":"/fixture","mode":"tui",
                    "permission":"ask","allow":[],"extra_dirs":[],"env":{}}}
        }))?)
    };
    for (cwd, closed, expected) in [
        (workspace.clone(), Value::Null, true),
        (workspace.join("deep"), json!(5), true),
        (link.join("deep"), Value::Null, true),
        (fixture.root.clone(), Value::Null, false),
    ] {
        assert_eq!(occupied(&workspace, &[unit(&cwd, closed)?]), expected);
    }
    Ok(())
}

#[test]
fn links_in_place_of_folders_are_never_followed_or_removed() -> TestResult {
    let linked = ["arrival", "bundle", "precopy-destination", "workspace"];
    let fixture = Fixture::destination("aborted")?;
    let outside = session::directory(&fixture.root, Path::new("outside"))?;
    session::put(&outside, Path::new("unit/journal.json"), b"{}")?;
    for name in linked {
        symlink(&outside, fixture.at(name))?;
    }
    assert!(!fixture.clean(u64::MAX)?);
    assert_eq!(fixture.left()?, linked);
    assert_eq!(fs::read_dir(outside.join("unit"))?.count(), 1);

    let moved = Fixture::destination("aborted")?;
    moved.fill(&["bundle"])?;
    let real = moved.root.join("real");
    fs::rename(moved.at(""), &real)?;
    symlink(&real, moved.root.join("moves").join(ID))?;
    assert!(moved.clean(FINISHED).is_err());
    assert!(real.join("bundle/deep/file").exists());
    let kept = moved.cleanup().kept(&moved.view, &Errors::new(), |_| false);
    assert!(kept.len() == 1 && kept[0].error.is_some());
    Ok(())
}

#[test]
fn an_interrupted_removal_finishes_on_the_next_pass() -> TestResult {
    let fixture = Fixture::destination("aborted")?;
    fixture.fill(&[".removing-workspace", ".removing-bundle", "bundle"])?;
    assert!(fixture.cleanup().waiting(ID));
    assert!(fixture.clean(FINISHED)?);
    assert!(fixture.left()?.is_empty());
    assert!(!fixture.cleanup().waiting(ID));
    assert!(!fixture.clean(FINISHED)?);
    Ok(())
}

#[test]
fn a_failed_removal_is_shown_on_its_folder_until_it_succeeds() -> TestResult {
    let fixture = Fixture::destination("committed")?;
    fixture.fill(&["ahead", "bundle"])?;
    let deep = fixture.at("bundle/deep");
    fs::set_permissions(&deep, fs::Permissions::from_mode(0o500))?;
    let failed = fixture.errors(FINISHED);
    assert_eq!(fixture.left()?, [".removing-bundle"]);
    let kept = fixture.cleanup().kept(&fixture.view, &failed, |_| false);
    assert_eq!(kept.len(), 1);
    assert!(kept[0].error.as_ref().is_some_and(|it| !it.is_empty()));

    let deep = fixture.at(".removing-bundle/deep");
    fs::set_permissions(&deep, fs::Permissions::from_mode(0o700))?;
    assert!(fixture.errors(FINISHED).is_empty());
    assert!(fixture.left()?.is_empty());

    let released = Fixture::source("released")?;
    let retained = Path::new("moves/retained").join(ID);
    session::put(&released.root, &retained.join("receipt.json"), b"?")?;
    let failed = released.errors(DUE);
    let kept = released.cleanup().kept(&released.view, &failed, |_| false);
    assert!(kept.len() == 1 && kept[0].name == RETAINED && kept[0].error.is_some());
    fs::remove_dir_all(released.root.join(&retained))?;
    assert!(!released.cleanup().waiting(ID));
    let kept = released.cleanup().kept(&released.view, &failed, |_| false);
    assert!(kept.is_empty());
    Ok(())
}

#[test]
fn an_unsettled_move_keeps_everything_and_says_why() -> TestResult {
    let forced = json!({"forced_dest_down":THERE,"reconciliation":{"status":"pending"}});
    let rollback = "a rollback of this move is still pending";
    let fenced = json!({"quarantined":true});
    let undoing = Fixture::new(["rolling_back", "aborted"], [HERE, HERE])?;
    let mut unsettled = vec![
        (Fixture::source("rolled_back")?.report(forced), rollback),
        (Fixture::destination("aborted")?.report(fenced), rollback),
        (undoing, "the move is not finished"),
    ];
    for outcome in ["intended", "unknown"] {
        let mut fixture = Fixture::destination("committed")?;
        let record = record("destination", "live", THERE, HERE)?;
        let attempt = json!({"step":{
            "key":{"move_id":ID,"role":"destination","phase":"go","phase_epoch":1},
            "driver":record.driver,"expected_revision":1,"to":"live","launch_id":null,
            "evidence":{"kind":"none"}
        },"outcome":outcome,"record":record,"failure":null,"receipt":null});
        fixture.view.attempts.push(serde_json::from_value(attempt)?);
        unsettled.push((
            fixture,
            "an earlier step of this move has an unknown result",
        ));
    }
    for (fixture, reason) in unsettled {
        fixture.fill(&ALL)?;
        assert!(!fixture.clean(u64::MAX)?);
        assert_eq!(fixture.left()?, ALL);
        assert_eq!(fixture.kept("bundle"), Some((reason, None)));
    }
    Ok(())
}

#[test]
fn arrival_is_undone_first_and_outlives_the_move_by_the_retention_days() -> TestResult {
    let place = |fixture: &Fixture| -> TestResult<PathBuf> {
        let config = session::directory(&fixture.root, Path::new("config"))?;
        fs::write(config.join("log"), b"before")?;
        let vault = session::directory(&fixture.at(""), Path::new("arrival/session"))?;
        let arriving = Arriving {
            path: "log".into(),
            content: Some(Content::of(b"arrived")),
        };
        arrival::place(&vault, &config, &[arriving], |_| Ok(b"arrived".to_vec()))?;
        Ok(config.join("log"))
    };
    let until = |fixture: &Fixture| fixture.kept("arrival").and_then(|(_, until)| until);

    let aborted = Fixture::destination("aborted")?;
    let log = place(&aborted)?;
    assert!(aborted.clean(DUE - 1)?);
    assert_eq!(fs::read(&log)?, b"before");
    assert_eq!(until(&aborted), Some(DUE));
    assert!(!aborted.clean(DUE - 1)?);
    assert!(aborted.clean(DUE)?);
    assert!(aborted.left()?.is_empty());
    assert_eq!(fs::read(&log)?, b"before");

    let skipped = Fixture::destination("aborted")?;
    let log = place(&skipped)?;
    fs::write(&log, b"other")?;
    for now in [DUE - 1, DUE, u64::MAX] {
        skipped.clean(now)?;
        assert!(skipped.at("arrival/session/put-back").exists());
        assert_eq!(
            fs::read(skipped.at("arrival/session/before/log"))?,
            b"before"
        );
        assert_eq!(fs::read(&log)?, b"other");
        assert_eq!(skipped.kept("arrival"), Some((SET_ASIDE, None)));
    }

    let committed = Fixture::destination("committed")?;
    let log = place(&committed)?;
    assert!(!committed.clean(DUE)?);
    assert_eq!(fs::read(&log)?, b"arrived");
    assert_eq!(until(&committed), None);

    let broken = Fixture::destination("aborted")?;
    let journal = Path::new("arrival/session/journal.json");
    session::put(&broken.at(""), journal, b"?")?;
    assert!(broken.clean(DUE).is_err());
    assert_eq!(broken.left()?, ["arrival"]);

    let empty = Fixture::destination("committed")?;
    session::directory(&empty.at(""), Path::new("arrival/unit"))?;
    assert!(!empty.clean(DUE - 1)?);
    assert!(empty.clean(DUE)?);
    assert!(empty.left()?.is_empty());
    Ok(())
}

#[test]
fn replaced_project_files_go_after_the_retention_days_unless_they_hold_later_work() -> TestResult {
    for (state, later) in [
        ("committed", ""),
        ("aborted", ""),
        ("committed", "beside"),
        ("aborted", "beside"),
        ("committed", "through an open file"),
    ] {
        let fixture = Fixture::landed(state, false)?;
        let vault = session::directory(&fixture.at(""), Path::new(original::FOLDER))?;
        let (folder, bundle) = (fixture.root.join("project"), fixture.at("bundle"));
        let (away, returning) = (fixture.at("workspace"), fixture.root.join("returning"));
        fs::write(away.join("notes"), "from away")?;
        fs::create_dir(&returning)?;
        workspace::snapshot(&away, &returning)?;
        let mut open = fs::File::options()
            .append(true)
            .open(folder.join("notes"))?;
        let left = original::Left {
            folder: &folder,
            bundle: &bundle,
            digest: &workspace::bundle_digest(&bundle)?,
        };
        let arriving = original::Arriving {
            prepared: &away,
            bundle: &returning,
        };
        assert_eq!(original::land(&vault, &left, &arriving)?, Ok(()));
        match later {
            "" => {}
            "beside" => {
                session::directory(&vault, Path::new("after"))?;
                session::put(&vault, Path::new("after/notes"), b"later")?;
            }
            _ => std::io::Write::write_all(&mut open, b"later")?,
        }
        let used = |_: &Path, own: Option<&str>| Ok(own == Some("u-sample"));
        let cleaned = fixture.cleanup().clean(&fixture.view, FINISHED, &used);
        assert_eq!(cleaned.errors.len(), usize::from(state == "aborted"));
        assert_eq!(fs::read(folder.join("notes"))?, b"from away");
        fixture.clean(DUE - 1)?;
        let back = fs::read(folder.join("notes"))? == b"carried\n";
        assert_eq!(back, state == "aborted");
        assert_eq!(original::landed(&vault)?.is_some(), state == "committed");
        let until = fixture.kept(original::FOLDER).and_then(|(_, until)| until);
        assert_eq!(until, later.is_empty().then_some(DUE), "{state} {later}");
        fixture.clean(DUE)?;
        assert_eq!(vault.exists(), !later.is_empty(), "{state} {later}");
    }
    Ok(())
}
