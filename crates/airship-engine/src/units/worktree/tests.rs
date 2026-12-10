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
    fn private_refs(&self) -> Result<String> {
        self.run(&self.source, &["for-each-ref", "refs/airship"])
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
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
    for _ in 0..2 {
        let spec = fixture.spec(fixture.plan("review-27", &fixture.request(true))?)?;
        prepare(&fixture.paths, &spec)?;
        assert_eq!(cleanup(&fixture.paths, &spec)?, None);
        assert!(!Path::new(&spec.cwd).exists());
    }
    let spec = fixture.spec(fixture.plan("review-27", &fixture.request(true))?)?;
    prepare(&fixture.paths, &spec)?;
    fs::write(Path::new(&spec.cwd).join("notes.txt"), b"draft")?;
    assert!(cleanup(&fixture.paths, &spec)?.is_some());
    assert!(Path::new(&spec.cwd).join("notes.txt").exists());
    assert!(refused(
        fixture.plan("review-27", &fixture.request(true)),
        "worktree_exists"
    ));
    Ok(())
}

#[test]
fn closed_resolve_keeps_only_branches_with_unpushed_commits() -> Result {
    let fixture = Fixture::new()?;
    let spec = fixture.spec(fixture.plan("resolve-27", &fixture.request(false))?)?;
    prepare(&fixture.paths, &spec)?;
    assert_eq!(cleanup(&fixture.paths, &spec)?, None);
    assert!(
        fixture
            .run(&fixture.source, &["branch", "--list", "topic"])?
            .is_empty()
    );
    let spec = fixture.spec(fixture.plan("resolve-27", &fixture.request(false))?)?;
    prepare(&fixture.paths, &spec)?;
    let local = fixture.commit_in(Path::new(&spec.cwd), "local work")?;
    fs::remove_dir_all(&spec.cwd)?;
    prepare(&fixture.paths, &spec)?;
    assert_eq!(
        fixture.run(Path::new(&spec.cwd), &["rev-parse", "HEAD"])?,
        local
    );
    assert!(cleanup(&fixture.paths, &spec)?.is_some());
    assert!(!Path::new(&spec.cwd).exists());
    assert_eq!(
        fixture.run(&fixture.source, &["rev-parse", "topic"])?,
        local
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
    assert_eq!(cleanup(&fixture.paths, &spec)?, None);
    fixture.run(&fixture.source, &["checkout", "-b", "topic"])?;
    assert!(refused(
        fixture.plan("resolve-27", &fixture.request(false)),
        "worktree_branch_checked_out"
    ));
    fixture.run(&fixture.source, &["checkout", "main"])?;
    let spec = fixture.spec(fixture.plan("resolve-27", &fixture.request(false))?)?;
    prepare(&fixture.paths, &spec)?;
    assert_eq!(cleanup(&fixture.paths, &spec)?, None);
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
