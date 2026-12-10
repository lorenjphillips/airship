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
        git(&git_path, &remote, &["init", "-b", "main"])?;
        git(
            &git_path,
            &remote,
            &[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "commit",
                "--allow-empty",
                "-m",
                "initial",
            ],
        )?;
        let commit = git(&git_path, &remote, &["rev-parse", "HEAD"])?;
        git(
            &git_path,
            &remote,
            &["update-ref", "refs/pull/27/head", &commit],
        )?;
        git(&git_path, &source, &["init", "-b", "main"])?;
        git(
            &git_path,
            &source,
            &[
                "remote",
                "add",
                "origin",
                remote.to_str().ok_or("remote path")?,
            ],
        )?;
        git(&git_path, &source, &["fetch", "origin", "main"])?;
        git(
            &git_path,
            &source,
            &["checkout", "-B", "main", "FETCH_HEAD"],
        )?;
        Ok(Self {
            root,
            source,
            remote,
            paths,
            git: git_path,
            commit,
        })
    }
    fn request(&self, detach: bool) -> Request {
        Request {
            base: Some("FETCH_HEAD".into()),
            branch: (!detach).then(|| "topic".into()),
            detach,
            fetch: vec!["refs/pull/27/head".into()],
        }
    }
    fn plan(&self, name: &str, request: &Request) -> Result<Intent> {
        Ok(resolve_request(
            &self.paths,
            name,
            &self.source,
            request,
            &self.git,
        )?)
    }
    fn spec(&self, intent: Intent) -> Result<Spec> {
        Ok(serde_json::from_value(json!({
            "cwd":intent.path,"worktree":intent,"role":"lane","runtime":"synthetic",
            "permissions":"ask","framework":"default","tags":{},"capabilities":[],"oneshot":true,
            "launch":{"unit":"fixture","cwd":intent.path,"unit_dir":"","mode":"tui",
                "permission":"ask","allow":[],"extra_dirs":[],"env":{}}
        }))?)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn review_fetch_is_pinned_detached_and_restartable() -> Result {
    let fixture = Fixture::new()?;
    let fetch_head = fs::read(fixture.source.join(".git/FETCH_HEAD"))?;
    git(
        &fixture.git,
        &fixture.remote,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "--allow-empty",
            "-m",
            "review",
        ],
    )?;
    let head = git(&fixture.git, &fixture.remote, &["rev-parse", "HEAD"])?;
    git(
        &fixture.git,
        &fixture.remote,
        &["update-ref", "refs/pull/27/head", &head],
    )?;
    let intent = fixture.plan("review-27", &fixture.request(true))?;
    assert_eq!(intent.base, head);
    assert!(!intent.path.exists());
    assert_eq!(
        fs::read(fixture.source.join(".git/FETCH_HEAD"))?,
        fetch_head
    );
    let spec = fixture.spec(intent)?;
    prepare(&fixture.paths, &spec)?;
    assert_eq!(
        git(&fixture.git, Path::new(&spec.cwd), &["rev-parse", "HEAD"])?,
        head
    );
    assert_eq!(
        git(
            &fixture.git,
            Path::new(&spec.cwd),
            &["rev-parse", "--symbolic-full-name", "HEAD"]
        )?,
        "HEAD"
    );
    prepare(&fixture.paths, &spec)?;
    assert_eq!(
        git(&fixture.git, &fixture.source, &["rev-parse", "HEAD"])?,
        fixture.commit
    );
    Ok(())
}

#[test]
fn resolve_creates_branch_and_refuses_concurrent_checkout() -> Result {
    let fixture = Fixture::new()?;
    let spec = fixture.spec(fixture.plan("resolve-27", &fixture.request(false))?)?;
    prepare(&fixture.paths, &spec)?;
    assert_eq!(
        git(
            &fixture.git,
            Path::new(&spec.cwd),
            &["branch", "--show-current"]
        )?,
        "topic"
    );
    prepare(&fixture.paths, &spec)?;
    let second = fixture.spec(fixture.plan("resolve-other", &fixture.request(false))?)?;
    assert!(prepare(&fixture.paths, &second).is_err());
    Ok(())
}

#[test]
fn resolve_reuses_matching_branch_but_never_resets_diverged_branch() -> Result {
    let fixture = Fixture::new()?;
    git(&fixture.git, &fixture.source, &["branch", "topic"])?;
    let spec = fixture.spec(fixture.plan("resolve-27", &fixture.request(false))?)?;
    prepare(&fixture.paths, &spec)?;
    git(
        &fixture.git,
        Path::new(&spec.cwd),
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "--allow-empty",
            "-m",
            "local work",
        ],
    )?;
    let local = git(&fixture.git, Path::new(&spec.cwd), &["rev-parse", "HEAD"])?;
    assert!(
        fixture
            .plan("resolve-other", &fixture.request(false))
            .is_err()
    );
    assert_eq!(
        git(&fixture.git, &fixture.source, &["rev-parse", "topic"])?,
        local
    );
    prepare(&fixture.paths, &spec)?;
    Ok(())
}

#[test]
fn invalid_or_failed_fetch_never_creates_workspace() -> Result {
    let fixture = Fixture::new()?;
    for reference in [
        "--upload-pack=bad",
        "refs/pull/27/head:refs/heads/main",
        "refs/pull/*/head",
        "refs/pull/999/head",
    ] {
        let mut request = fixture.request(true);
        request.fetch = vec![reference.into()];
        assert!(fixture.plan("review-failed", &request).is_err());
    }
    let mut request = fixture.request(true);
    request.branch = Some("topic".into());
    assert!(fixture.plan("review-failed", &request).is_err());
    assert!(!fixture.paths.worktrees().exists());
    assert_eq!(
        git(&fixture.git, &fixture.source, &["rev-parse", "HEAD"])?,
        fixture.commit
    );
    Ok(())
}
