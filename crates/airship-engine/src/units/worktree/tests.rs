use super::*;
use serde_json::json;
use std::os::unix::fs::PermissionsExt;

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

struct Fixture {
    root: PathBuf,
    source: PathBuf,
    remote: PathBuf,
    paths: Paths,
    git: PathBuf,
    commit: String,
}
impl Fixture {
    fn new() -> Result<Self> {
        let root = std::env::temp_dir().join(format!(
            "airship-workspace-{}",
            crate::units::new_launch_id()?
        ));
        fs::create_dir(&root)?;
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700))?;
        let root = root.canonicalize()?;
        let paths = Paths::resolve(&root.join("home"), fs::metadata(&root)?.uid())?;
        let source = root.join("source");
        let remote = root.join("remote");
        fs::create_dir(&source)?;
        fs::create_dir(&remote)?;
        let git_path = std::env::split_paths(&std::env::var_os("PATH").ok_or("missing PATH")?)
            .map(|path| path.join("git"))
            .find(|path| path.is_file())
            .ok_or("missing git")?;
        let mut fixture = Self {
            root,
            source,
            remote,
            paths,
            git: git_path,
            commit: String::new(),
        };
        fixture.run(&fixture.remote, &["init", "-b", "main"])?;
        fixture.commit = fixture.commit_in(&fixture.remote, "initial")?;
        fixture.pull(&fixture.commit)?;
        fixture.run(&fixture.source, &["init", "-b", "main"])?;
        let remote = fixture.remote.to_str().ok_or("remote path")?.to_owned();
        fixture.run(&fixture.source, &["remote", "add", "origin", &remote])?;
        fixture.run(&fixture.source, &["fetch", "origin", "main"])?;
        fixture.run(&fixture.source, &["checkout", "-B", "main", "FETCH_HEAD"])?;
        Ok(fixture)
    }
    fn run(&self, cwd: &Path, args: &[&str]) -> Result<String> {
        Ok(git(&self.git, cwd, args)?)
    }
    fn commit_in(&self, cwd: &Path, message: &str) -> Result<String> {
        self.run(
            cwd,
            &[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "commit",
                "--allow-empty",
                "-m",
                message,
            ],
        )?;
        self.run(cwd, &["rev-parse", "HEAD"])
    }
    fn pull(&self, commit: &str) -> Result {
        self.run(&self.remote, &["update-ref", "refs/pull/27/head", commit])?;
        Ok(())
    }
    fn request(&self, detach: bool) -> Request {
        Request {
            base: Some("FETCH_HEAD".into()),
            branch: (!detach).then(|| "topic".into()),
            detach,
            fetch: vec!["refs/pull/27/head".into()],
            compare: Some("main".into()),
            reuse: false,
            pinned: None,
        }
    }
    fn plan(&self, name: &str, request: &Request) -> storage::Result<Intent> {
        let mut request = request.clone();
        fetch(&self.paths, name, &self.source, &mut request, &self.git)?;
        resolve_request(&self.paths, name, &self.source, &request, &self.git)
    }
    fn spec(&self, mut intent: Intent) -> Result<Spec> {
        intent.disposable = true;
        Ok(serde_json::from_value(json!({
            "cwd":intent.path,"worktree":intent,"role":"lane","runtime":"synthetic",
            "permissions":"ask","framework":"default","tags":{},"capabilities":[],"oneshot":true,
            "launch":{"unit":"fixture","cwd":intent.path,"unit_dir":"","mode":"tui",
                "permission":"ask","allow":[],"extra_dirs":[],"env":{}}
        }))?)
    }
    fn unit(&self, spec: &Spec) -> Result<Unit> {
        Ok(serde_json::from_value(json!({
            "id":"u-fixture","name":spec.launch.unit,"host":"local","spec":spec,
            "launch_id":"launch","phase":"stopped","revision":1,"started":1,"operation_id":"close"
        }))?)
    }
    fn cleanup(&self, spec: &Spec) -> Result<Option<String>> {
        Ok(cleanup(&self.paths, &self.unit(spec)?, &[])?)
    }
    fn private_refs(&self) -> Result<String> {
        self.run(&self.source, &["for-each-ref", "refs/airship"])
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn fetch_clears_private_refs_left_by_an_interrupted_service() -> Result {
    let fixture = Fixture::new()?;
    fixture.pull(&fixture.commit)?;
    let now = storage::Clock::now(&storage::SystemClock);
    let hash = "a".repeat(64);
    let recent = format!("refs/airship/workspaces/{now}-{hash}");
    for name in [
        recent.clone(),
        format!("refs/airship/workspaces/{}-{hash}-base", now - 7200),
        format!("refs/airship/workspaces/{hash}"),
    ] {
        fixture.run(&fixture.source, &["update-ref", &name, &fixture.commit])?;
    }
    fixture.plan("review-27", &fixture.request(true))?;
    let left = fixture.private_refs()?;
    assert_eq!(left.lines().count(), 1, "{left}");
    assert!(left.ends_with(&recent), "{left}");
    Ok(())
}

fn refused(result: storage::Result<Intent>, reason: &str) -> bool {
    matches!(result, Err(storage::Error::InvalidRequest(code)) if code == reason)
}

#[test]
fn review_is_pinned_detached_compared_to_pr_base_and_restartable() -> Result {
    let fixture = Fixture::new()?;
    let fetch_head = fs::read(fixture.source.join(".git/FETCH_HEAD"))?;
    let head = fixture.commit_in(&fixture.remote, "review")?;
    fixture.pull(&head)?;
    fixture.run(
        &fixture.remote,
        &["update-ref", "refs/heads/main", &fixture.commit],
    )?;
    let intent = fixture.plan("review-27", &fixture.request(true))?;
    assert_eq!(intent.default_fetch_started, None);
    assert_eq!(intent.base, head);
    assert_eq!(intent.compare.as_deref(), Some(fixture.commit.as_str()));
    assert!(!intent.path.exists());
    assert!(fixture.private_refs()?.is_empty());
    assert_eq!(
        fs::read(fixture.source.join(".git/FETCH_HEAD"))?,
        fetch_head
    );
    let spec = fixture.spec(intent)?;
    let cwd = Path::new(&spec.cwd);
    prepare(&fixture.paths, &spec)?;
    assert_eq!(fixture.run(cwd, &["rev-parse", "HEAD"])?, head);
    assert_eq!(
        fixture.run(cwd, &["rev-parse", "--symbolic-full-name", "HEAD"])?,
        "HEAD"
    );
    prepare(&fixture.paths, &spec)?;
    fs::remove_dir_all(cwd)?;
    prepare(&fixture.paths, &spec)?;
    assert_eq!(fixture.run(cwd, &["rev-parse", "HEAD"])?, head);
    assert_eq!(
        fixture.run(&fixture.source, &["rev-parse", "HEAD"])?,
        fixture.commit
    );
    Ok(())
}

#[test]
fn closed_review_is_removed_so_the_same_lane_can_run_again() -> Result {
    let fixture = Fixture::new()?;
    fs::write(fixture.source.join(".git/info/exclude"), "/ignored/\n")?;
    for _ in 0..2 {
        let spec = fixture.spec(fixture.plan("review-27", &fixture.request(true))?)?;
        prepare(&fixture.paths, &spec)?;
        fixture.run(Path::new(&spec.cwd), &["init", "ignored/dependency"])?;
        assert_eq!(unsaved(fixture.paths.home(), &fixture.unit(&spec)?)?, None);
        assert_eq!(fixture.cleanup(&spec)?, None);
        assert!(!Path::new(&spec.cwd).exists());
    }
    let spec = fixture.spec(fixture.plan("review-27", &fixture.request(true))?)?;
    prepare(&fixture.paths, &spec)?;
    fs::write(Path::new(&spec.cwd).join("notes.txt"), b"draft")?;
    assert!(fixture.cleanup(&spec)?.is_some());
    assert!(Path::new(&spec.cwd).join("notes.txt").exists());
    assert!(refused(
        fixture.plan("review-27", &fixture.request(true)),
        "worktree_exists"
    ));
    Ok(())
}

#[test]
fn framework_lane_keeps_nested_work_on_head_or_another_branch() -> Result {
    let fixture = Fixture::new()?;
    fs::write(fixture.source.join(".git/info/exclude"), "/ignored/\n")?;
    let spec = fixture.spec(fixture.plan("review-27", &fixture.request(true))?)?;
    prepare(&fixture.paths, &spec)?;
    let root = Path::new(&spec.cwd);
    fixture.run(
        root,
        &[
            "clone",
            fixture.remote.to_str().ok_or("remote")?,
            "ignored/local",
        ],
    )?;
    let nested = root.join("ignored/local");
    fixture.run(&nested, &["checkout", "--detach"])?;
    let local = fixture.commit_in(&nested, "local")?;
    let reason = fixture.cleanup(&spec)?.ok_or("lost detached work")?;
    assert!(reason.contains("unpushed commits"), "{reason}");
    assert_eq!(fixture.run(&nested, &["rev-parse", "HEAD"])?, local);
    fixture.run(&nested, &["branch", "draft"])?;
    fixture.run(&nested, &["checkout", "main"])?;
    assert!(fixture.cleanup(&spec)?.is_some());
    assert_eq!(fixture.run(&nested, &["rev-parse", "draft"])?, local);
    fixture.run(&nested, &["tag", "saved", "draft"])?;
    let draft = nested.join("draft.txt");
    fs::write(&draft, "unsaved")?;
    assert!(fixture.cleanup(&spec)?.is_some());
    assert_eq!(fs::read_to_string(&draft)?, "unsaved");
    fs::remove_file(draft)?;
    assert_eq!(fixture.cleanup(&spec)?, None);
    assert!(!root.exists());
    Ok(())
}

#[test]
fn nested_inspection_cannot_run_repository_helpers() -> Result {
    let fixture = Fixture::new()?;
    let path = &fixture.source;
    fs::write(path.join(".gitattributes"), "file filter=local\n")?;
    fs::write(path.join("file"), "original")?;
    fixture.run(path, &["add", "."])?;
    fixture.commit_in(path, "tracked")?;
    fixture.run(path, &["tag", "saved"])?;
    let helper = path.join("helper");
    fs::write(&helper, "#!/bin/sh\ntouch helper-ran\ncat\n")?;
    fs::set_permissions(&helper, fs::Permissions::from_mode(0o700))?;
    fs::write(path.join(".git/info/exclude"), "/helper\n")?;
    for key in ["core.fsmonitor", "filter.local.clean"] {
        fixture.run(path, &["config", key, "./helper"])?;
    }
    let check = || {
        nested::check(
            &fixture.git,
            path,
            std::time::Instant::now() + std::time::Duration::from_secs(2),
        )
    };
    check()?;
    fs::write(path.join("file"), "modified")?;
    assert!(check().is_err());
    assert!(!path.join("helper-ran").exists());
    Ok(())
}

#[test]
fn closed_resolve_keeps_only_branches_with_unpushed_commits() -> Result {
    let fixture = Fixture::new()?;
    let spec = fixture.spec(fixture.plan("resolve-27", &fixture.request(false))?)?;
    prepare(&fixture.paths, &spec)?;
    assert_eq!(fixture.cleanup(&spec)?, None);
    assert!(
        fixture
            .run(&fixture.source, &["branch", "--list", "topic"])?
            .is_empty()
    );
    let spec = fixture.spec(fixture.plan("resolve-27", &fixture.request(false))?)?;
    prepare(&fixture.paths, &spec)?;
    let mut lane = fixture.unit(&spec)?;
    lane.spec.runner = Some(serde_json::from_value(json!({
        "argv":["runner"],"directory":"","specification":{"branch":"topic"}
    }))?);
    let cwd = Path::new(&spec.cwd);
    let file = cwd.join("work");
    fs::write(&file, "local")?;
    fixture.run(cwd, &["add", "work"])?;
    let local = fixture.commit_in(cwd, "local work")?;
    let dir = fixture.paths.home().join("units").join(&lane.name);
    fs::create_dir_all(&dir)?;
    let checkpoint = dir.join("runner.json");
    let mut state = json!({"unit_id":lane.id,"steps":{},
        "push_intent":{"remote":"origin","ref":"refs/heads/topic","oid":local}});
    fs::write(&checkpoint, state.to_string())?;
    assert!(cleanup(&fixture.paths, &lane, &[])?.is_some());
    assert_eq!(fs::read_to_string(&file)?, "local");
    assert_eq!(
        fixture.run(&fixture.source, &["rev-parse", "topic"])?,
        local
    );

    fixture.run(cwd, &["push", "origin", "topic"])?;
    fixture.run(&fixture.remote, &["merge", "--squash", "topic"])?;
    fixture.commit_in(&fixture.remote, "squashed")?;
    fixture.run(&fixture.remote, &["branch", "-D", "topic"])?;
    fixture.run(&fixture.source, &["fetch", "--prune", "origin"])?;
    let check = || unsaved(fixture.paths.home(), &lane);
    state["steps"]["push"] = json!({"branch":"topic"});
    state["unit_id"] = json!("previous");
    fs::write(&checkpoint, state.to_string())?;
    assert!(check()?.is_some());
    state["unit_id"] = json!(lane.id);
    fs::write(&checkpoint, state.to_string())?;
    fs::write(&file, "modified")?;
    assert!(cleanup(&fixture.paths, &lane, &[])?.is_some());
    assert_eq!(fs::read_to_string(&file)?, "modified");
    fixture.run(cwd, &["add", "work"])?;
    let later = fixture.commit_in(cwd, "later")?;
    assert!(check()?.is_some());
    assert!(cleanup(&fixture.paths, &lane, &[])?.is_some());
    assert!(cwd.exists());
    fs::remove_dir_all(cwd)?;
    assert!(cleanup(&fixture.paths, &lane, &[])?.is_some());
    prepare(&fixture.paths, &lane.spec)?;
    assert_eq!(fixture.run(cwd, &["rev-parse", "HEAD"])?, later);
    fixture.run(cwd, &["reset", "--hard", &local])?;
    assert_eq!(check()?, None);
    assert_eq!(cleanup(&fixture.paths, &lane, &[])?, None);
    assert!(!cwd.exists());
    assert!(
        fixture
            .run(&fixture.source, &["branch", "--list", "topic"])?
            .is_empty()
    );
    Ok(())
}

#[test]
fn resolve_refuses_checked_out_and_diverged_branches_during_planning() -> Result {
    let fixture = Fixture::new()?;
    let spec = fixture.spec(fixture.plan("resolve-27", &fixture.request(false))?)?;
    prepare(&fixture.paths, &spec)?;
    assert_eq!(
        fixture.run(Path::new(&spec.cwd), &["branch", "--show-current"])?,
        "topic"
    );
    prepare(&fixture.paths, &spec)?;
    assert!(refused(
        fixture.plan("resolve-other", &fixture.request(false)),
        "worktree_branch_checked_out"
    ));
    assert_eq!(fixture.cleanup(&spec)?, None);
    fixture.run(&fixture.source, &["checkout", "-b", "topic"])?;
    assert!(refused(
        fixture.plan("resolve-27", &fixture.request(false)),
        "worktree_branch_checked_out"
    ));
    fixture.run(&fixture.source, &["checkout", "main"])?;
    let spec = fixture.spec(fixture.plan("resolve-27", &fixture.request(false))?)?;
    prepare(&fixture.paths, &spec)?;
    assert_eq!(fixture.cleanup(&spec)?, None);
    assert!(
        !fixture
            .run(&fixture.source, &["branch", "--list", "topic"])?
            .is_empty()
    );
    let pushed = fixture.commit_in(&fixture.remote, "pushed")?;
    fixture.pull(&pushed)?;
    assert!(refused(
        fixture.plan("resolve-27", &fixture.request(false)),
        "worktree_branch_diverged"
    ));
    assert_eq!(
        fixture.run(&fixture.source, &["rev-parse", "topic"])?,
        fixture.commit
    );
    Ok(())
}

#[test]
fn invalid_or_failed_fetch_never_creates_workspace_or_leaks_refs() -> Result {
    let fixture = Fixture::new()?;
    let tree = fixture.run(&fixture.remote, &["rev-parse", "HEAD^{tree}"])?;
    fixture.run(&fixture.remote, &["update-ref", "refs/pull/28/head", &tree])?;
    for reference in [
        "--upload-pack=bad",
        "refs/pull/27/head:refs/heads/main",
        "refs/pull/*/head",
        "refs/pull/999/head",
        "refs/pull/28/head",
    ] {
        let mut request = fixture.request(true);
        request.fetch = vec![reference.into()];
        assert!(fixture.plan("review-failed", &request).is_err());
    }
    let mut request = fixture.request(true);
    request.compare = Some("missing".into());
    assert!(fixture.plan("review-failed", &request).is_err());
    assert!(fixture.private_refs()?.is_empty());
    let mut request = fixture.request(true);
    request.branch = Some("topic".into());
    assert!(fixture.plan("review-failed", &request).is_err());
    let mut request = fixture.request(true);
    request.fetch.clear();
    request.compare = None;
    assert!(refused(
        fixture.plan("review-failed", &request),
        "worktree_fetch"
    ));
    assert!(refused(
        resolve_request(
            &fixture.paths,
            "review-failed",
            &fixture.source,
            &fixture.request(true),
            &fixture.git
        ),
        "worktree_fetch"
    ));
    assert!(!fixture.paths.worktrees().exists());
    assert_eq!(
        fixture.run(&fixture.source, &["rev-parse", "HEAD"])?,
        fixture.commit
    );
    Ok(())
}

#[test]
fn default_fetch_records_the_cutoff_with_the_pin_before_resolution() -> Result {
    let fixture = Fixture::new()?;
    let mut request = Request::role(None, None, true, false);
    let clock = || storage::Clock::now(&storage::SystemClock);
    let before = clock();
    fetch(
        &fixture.paths,
        "gate",
        &fixture.source,
        &mut request,
        &fixture.git,
    )?;
    let pinned = clock();
    let later = fixture.commit_in(&fixture.remote, "merge before registration")?;
    let intent = resolve_request(
        &fixture.paths,
        "gate",
        &fixture.source,
        &request,
        &fixture.git,
    )?;
    assert_eq!(intent.base, fixture.commit);
    assert_ne!(intent.base, later);
    let spec = fixture.spec(intent)?;
    let saved = spec.worktree.as_ref().ok_or("missing intent")?;
    let started = saved.default_fetch_started.ok_or("missing fetch time")?;
    assert!((before..=pinned).contains(&started));
    prepare(&fixture.paths, &spec)?;
    assert_eq!(
        fixture.run(&saved.path, &["rev-parse", "HEAD"])?,
        fixture.commit
    );
    assert_eq!(
        common_identity(&fixture.git, &saved.path)?,
        saved.common_identity
    );
    Ok(())
}

#[test]
fn role_workspaces_start_on_fresh_default_and_reuse_only_free_branches() -> Result {
    let fixture = Fixture::new()?;
    let fresh = fixture.commit_in(&fixture.remote, "fresh default")?;
    let build = |branch: &str, reuse| Request::role(None, Some(branch.into()), false, reuse);
    let first = fixture.spec(fixture.plan("build-a", &build("airship/build-a", true))?)?;
    let second = fixture.spec(fixture.plan("build-b", &build("airship/build-b", true))?)?;
    for (spec, branch) in [(&first, "airship/build-a"), (&second, "airship/build-b")] {
        let intent = spec.worktree.as_ref().ok_or("intent")?;
        assert_eq!(intent.base, fresh);
        assert_eq!(intent.runner_base(), Some(fresh.as_str()));
        prepare(&fixture.paths, spec)?;
        let cwd = Path::new(&spec.cwd);
        assert_eq!(fixture.run(cwd, &["rev-parse", "HEAD"])?, fresh);
        assert_eq!(fixture.run(cwd, &["branch", "--show-current"])?, branch);
    }
    assert_ne!(first.cwd, second.cwd);
    assert_eq!(
        fixture.run(&fixture.source, &["rev-parse", "HEAD"])?,
        fixture.commit
    );
    assert_eq!(
        fixture.run(&fixture.source, &["branch", "--show-current"])?,
        "main"
    );
    assert!(
        fixture
            .run(&fixture.source, &["status", "--porcelain"])?
            .is_empty()
    );
    assert!(fixture.private_refs()?.is_empty());
    assert!(refused(
        fixture.plan("build-c", &build("airship/build-a", true)),
        "worktree_branch_checked_out"
    ));
    let local = fixture.commit_in(Path::new(&first.cwd), "local work")?;
    assert!(fixture.cleanup(&first)?.is_some());
    assert_eq!(fixture.cleanup(&second)?, None);
    assert!(Path::new(&first.cwd).exists() && !Path::new(&second.cwd).exists());
    fixture.run(&fixture.source, &["worktree", "remove", &first.cwd])?;
    assert!(
        fixture
            .run(&fixture.source, &["branch", "--list", "airship/build-b"])?
            .is_empty()
    );
    assert!(refused(
        fixture.plan("build-a", &build("airship/build-a", false)),
        "worktree_branch_diverged"
    ));
    let reused = fixture.spec(fixture.plan("build-a", &build("airship/build-a", true))?)?;
    let intent = reused.worktree.as_ref().ok_or("intent")?;
    assert_eq!(intent.base, local);
    assert_eq!(intent.runner_base(), Some(fresh.as_str()));
    prepare(&fixture.paths, &reused)?;
    assert_eq!(
        fixture.run(Path::new(&reused.cwd), &["rev-parse", "HEAD"])?,
        local
    );
    assert_eq!(fixture.cleanup(&reused)?, None);
    assert_eq!(
        fixture.run(&fixture.source, &["rev-parse", "airship/build-a"])?,
        local
    );
    let detached = fixture.plan(
        "gate-1",
        &Request::role(None, Some("ignored".into()), true, false),
    )?;
    assert_eq!(detached.branch, "");
    assert_eq!(detached.runner_base(), Some(fresh.as_str()));
    Ok(())
}

#[test]
fn explicit_role_base_is_preserved_for_detached_and_reused_workspaces() -> Result {
    let fixture = Fixture::new()?;
    fixture.run(&fixture.source, &["checkout", "-b", "release"])?;
    let release = fixture.commit_in(&fixture.source, "release base")?;
    fixture.run(
        &fixture.source,
        &["checkout", "-b", "airship/build-release"],
    )?;
    let local = fixture.commit_in(&fixture.source, "unpushed build work")?;
    fixture.run(&fixture.source, &["checkout", "main"])?;
    fixture.run(
        &fixture.source,
        &[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/main",
        ],
    )?;
    assert_ne!(release, fixture.commit);
    assert_ne!(release, local);
    for (name, detach, expected_head) in [
        ("gate-release", true, &release),
        ("build-release", false, &local),
    ] {
        let request = Request::role(
            Some("release".into()),
            Some("airship/build-release".into()),
            detach,
            true,
        );
        let spec = fixture.spec(fixture.plan(name, &request)?)?;
        let intent = spec.worktree.as_ref().ok_or("intent")?;
        assert_eq!(intent.default_fetch_started, None);
        assert_eq!(intent.runner_base(), Some(release.as_str()));
        assert_eq!(&intent.base, expected_head);
        prepare(&fixture.paths, &spec)?;
        let cwd = Path::new(&spec.cwd);
        assert_eq!(&fixture.run(cwd, &["rev-parse", "HEAD"])?, expected_head);
        assert_eq!(
            fixture.run(cwd, &["branch", "--show-current"])?,
            if detach { "" } else { "airship/build-release" }
        );
        assert_eq!(
            fixture.run(cwd, &["rev-list", "--count", &format!("{release}..HEAD")])?,
            if detach { "0" } else { "1" }
        );
    }
    assert_eq!(
        fixture.run(&fixture.source, &["rev-parse", "HEAD"])?,
        fixture.commit
    );
    Ok(())
}

const SIGNATURE: &str = "Signature: 8a477f597d28d172789f06886806bc55";

#[test]
fn finished_plain_lane_removes_worktree_with_only_ignored_output() -> Result {
    use crate::units::plain;
    let fixture = Fixture::new()?;
    let workspace = plain::workspace(
        &fixture.paths,
        "probe",
        &"a".repeat(32),
        &fixture.source,
        "HEAD",
        &fixture.git,
    )?;
    let path = Path::new(workspace["path"].as_str().ok_or("missing path")?);
    let spec: Spec = serde_json::from_value(json!({
        "cwd":path,"role":"lane","runtime":"none","permissions":"ask","framework":"none",
        "tags":{},"capabilities":[],"oneshot":true,"runner":plain::runner(vec!["/bin/true".into()],workspace.clone()),
        "launch":{"unit":"probe","cwd":path,"unit_dir":"","mode":"command",
            "permission":"ask","allow":[],"extra_dirs":[],"env":{}}
    }))?;
    plain::prepare(&fixture.paths, &spec)?;
    fs::write(fixture.source.join(".git/info/exclude"), "/output/\n")?;
    fs::create_dir(path.join("output"))?;
    fs::write(path.join("output/artifact"), "ignored")?;
    assert_eq!(unsaved(fixture.paths.home(), &fixture.unit(&spec)?)?, None);
    let deep = path.join("output").join("d/".repeat(65));
    fs::create_dir_all(&deep)?;
    assert!(fixture.cleanup(&spec)?.is_some());
    assert!(deep.is_dir());
    fs::rename(path.join("output/d"), fixture.root.join("deep"))?;
    let nested = path.join("output/local");
    fixture.run(path, &["init", "-b", "main", "output/local"])?;
    let commit = fixture.commit_in(&nested, "unpublished")?;
    let tag = path.join("output/CACHEDIR.TAG");
    fs::write(&tag, SIGNATURE)?;
    let reason = unsaved(fixture.paths.home(), &fixture.unit(&spec)?)?.ok_or("missing reason")?;
    assert!(reason.contains("nested repository"));
    let note = fixture.cleanup(&spec)?.ok_or("missing close reason")?;
    assert!(note.starts_with(&reason));
    assert_eq!(fixture.run(&nested, &["rev-parse", "HEAD"])?, commit);
    fs::rename(&nested, fixture.root.join("saved"))?;
    fs::remove_file(tag)?;
    fs::write(path.join("draft"), "local")?;
    assert!(fixture.cleanup(&spec)?.is_some());
    assert_eq!(fs::read_to_string(path.join("draft"))?, "local");
    fs::remove_file(path.join("draft"))?;
    fixture.run(
        path,
        &[
            "clone",
            fixture.remote.to_str().ok_or("remote")?,
            "output/dependency",
        ],
    )?;
    assert_eq!(unsaved(fixture.paths.home(), &fixture.unit(&spec)?)?, None);
    assert_eq!(fixture.cleanup(&spec)?, None);
    assert!(!path.try_exists()?);
    assert!(
        fixture
            .run(&fixture.source, &["branch", "--list", "airship/*"])?
            .is_empty()
    );
    Ok(())
}

#[test]
fn shared_worktree_and_caches_survive_until_the_sharer_closes() -> Result {
    let fixture = Fixture::new()?;
    let spec = fixture.spec(fixture.plan("review-27", &fixture.request(true))?)?;
    prepare(&fixture.paths, &spec)?;
    let mut owner = fixture.unit(&spec)?;
    let mut sharer = owner.clone();
    sharer.id = "u-sharer".into();
    sharer.name = "sharer".into();
    sharer.spec.worktree = None;
    let dir = Path::new(&spec.cwd).join("out");
    fs::create_dir(&dir)?;
    fs::write(fixture.source.join(".git/info/exclude"), "/out/\n")?;
    let tag = dir.join("CACHEDIR.TAG");
    fs::write(&tag, SIGNATURE)?;
    sharer.spec.cwd = dir.to_str().ok_or("path")?.into();
    sharer.spec.launch.cwd.clone_from(&sharer.spec.cwd);
    for (phase, disposable) in [("live", false), ("live", true), ("stopped", true)] {
        sharer.phase = phase.into();
        owner.spec.worktree.as_mut().ok_or("intent")?.disposable = disposable;
        assert!(cleanup(&fixture.paths, &owner, std::slice::from_ref(&sharer))?.is_some());
        assert!(tag.is_file());
    }
    sharer.closed = Some(2);
    assert_eq!(
        cleanup(&fixture.paths, &owner, &[owner.clone(), sharer])?,
        None
    );
    assert!(!Path::new(&spec.cwd).exists());
    Ok(())
}

#[test]
fn resumable_close_only_reclaims_shallow_ignored_tagged_directories() -> Result {
    use std::os::unix::fs::symlink;
    let fixture = Fixture::new()?;
    let mut spec = fixture.spec(fixture.plan("planner", &fixture.request(false))?)?;
    spec.worktree.as_mut().ok_or("missing intent")?.disposable = false;
    prepare(&fixture.paths, &spec)?;
    let root = Path::new(&spec.cwd);
    let signature = "Signature: 8a477f597d28d172789f06886806bc55\n# disposable\n";
    fs::write(
        root.join(".gitignore"),
        "out/\n.hidden/\nprivate/\ntracked/\nbroken/\nlinked/\nuntagged/\n",
    )?;
    let kept = [
        "a/b/out",
        "published",
        "tracked",
        "broken",
        "linked",
        "untagged",
    ];
    let removed = ["out", "app/.hidden"];
    for name in removed.into_iter().chain(kept) {
        let dir = root.join(name);
        fs::create_dir_all(&dir)?;
        fs::write(dir.join("file"), name)?;
        let tag = dir.join("CACHEDIR.TAG");
        match name {
            "broken" => fs::write(tag, format!("{SIGNATURE}x"))?,
            "linked" => symlink(root.join("out/CACHEDIR.TAG"), tag)?,
            "untagged" => {}
            _ => fs::write(tag, signature)?,
        }
    }
    fixture.run(root, &["add", "-f", "tracked/file"])?;
    let outside = fixture.root.join("outside");
    fs::create_dir(&outside)?;
    fs::write(outside.join("CACHEDIR.TAG"), signature)?;
    symlink(&outside, root.join("private"))?;
    symlink(&outside, root.join("out/external"))?;
    let report = fixture.cleanup(&spec)?.ok_or("missing close report")?;
    assert!(report.contains("uncommitted changes"), "{report}");
    for name in removed {
        assert!(!root.join(name).try_exists()?, "{report}");
        assert!(report.contains(name));
    }
    for name in kept {
        assert_eq!(fs::read_to_string(root.join(name).join("file"))?, name);
    }
    assert_eq!(
        fs::read_to_string(root.join("private/CACHEDIR.TAG"))?,
        signature
    );
    prepare(&fixture.paths, &spec)?;
    assert_eq!(fixture.run(root, &["branch", "--show-current"])?, "topic");
    Ok(())
}

#[test]
fn removal_budget_spans_caches_and_reports_bytes_before_timeout() -> Result {
    use std::time::{Duration, Instant};

    let fixture = Fixture::new()?;
    let spec = fixture.spec(fixture.plan("review-27", &fixture.request(true))?)?;
    prepare(&fixture.paths, &spec)?;
    let root = Path::new(&spec.cwd);
    fs::write(fixture.source.join(".git/info/exclude"), "/out*/\n")?;
    let dirs = ["out1", "out2", "out3"].map(|name| root.join(name));
    for dir in &dirs {
        fs::create_dir_all(dir.join("data"))?;
        fs::write(dir.join("CACHEDIR.TAG"), SIGNATURE)?;
        fs::write(dir.join("data/file"), [1; 8192])?;
    }
    let bytes = fs::metadata(dirs[0].join("data/file"))?.blocks() * 512;
    let start = Instant::now();
    let clock = || {
        let removed = dirs
            .iter()
            .filter(|dir| !dir.join("data/file").exists())
            .count();
        start + Duration::from_millis(7500 * removed as u64)
    };
    let report = cache::clean_with(root, &fixture.git, &fs::metadata(root)?, 100, &clock)?;
    assert_eq!(
        dirs.iter().filter(|dir| dir.exists()).count(),
        2,
        "{report}"
    );
    let partial = dirs
        .iter()
        .find(|dir| dir.exists() && !dir.join("data/file").exists())
        .ok_or("no partial cache")?;
    assert!(partial.join("CACHEDIR.TAG").exists());
    let name = partial.file_name().ok_or("cache name")?.to_string_lossy();
    assert!(
        report.contains(&format!("Partly removed {name} ({bytes} allocated bytes")),
        "{report}"
    );
    assert!(report.contains("time limit"), "{report}");
    Ok(())
}

#[test]
fn cache_discovery_checks_direct_children_before_large_subdirectories() -> Result {
    let fixture = Fixture::new()?;
    let spec = fixture.spec(fixture.plan("review-27", &fixture.request(true))?)?;
    prepare(&fixture.paths, &spec)?;
    let root = Path::new(&spec.cwd);
    fs::write(fixture.source.join(".git/info/exclude"), "/dir*/\n")?;
    for i in 0..3 {
        fs::create_dir(root.join(format!("dir{i}")))?;
    }
    let dirs = fs::read_dir(root)?
        .collect::<io::Result<Vec<_>>>()?
        .into_iter()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect::<Vec<_>>();
    let (cache, others) = dirs.split_last().ok_or("missing directories")?;
    fs::write(cache.join("CACHEDIR.TAG"), SIGNATURE)?;
    for dir in others {
        for i in 0..20 {
            fs::write(dir.join(format!("file{i}")), "untagged")?;
        }
    }
    let report = cache::clean_with(
        root,
        &fixture.git,
        &fs::metadata(root)?,
        12,
        &std::time::Instant::now,
    )?;
    assert!(!cache.exists(), "{report}");
    assert_eq!(report.matches("limit").count(), 1, "{report}");
    Ok(())
}
