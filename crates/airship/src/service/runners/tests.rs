use super::*;
#[test]
fn dependency_detection_keeps_frozen_precedence_and_workspace_scope()
-> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::temp_dir().join(format!(
        "airship-dependency-{}",
        engine_units::new_launch_id()?
    ));
    fs::create_dir(&root)?;
    let result = (|| {
        fs::create_dir(root.join("web"))?;
        fs::create_dir(root.join("api"))?;
        fs::write(
            root.join("api/pyproject.toml"),
            "[tool.uv.workspace]\nmembers=[]\n",
        )?;
        let files = [
            "web/package-lock.json",
            "web/pnpm-lock.yaml",
            "api/uv.lock",
            "Cargo.lock",
        ]
        .map(String::from);
        let jobs = detectors(&root, &files).map_err(|failure| io::Error::other(failure.message))?;
        assert_eq!(jobs.len(), 2);
        assert!(
            jobs.iter()
                .any(|job| job.argv == ["pnpm", "install", "--frozen-lockfile"])
        );
        assert!(
            jobs.iter()
                .any(|job| job.argv == ["uv", "sync", "--frozen", "--all-packages"])
        );
        assert!(detectors(&root, &["../outside/package-lock.json".into()]).is_err());
        std::os::unix::fs::symlink(std::env::temp_dir(), root.join("outside"))?;
        assert!(detectors(&root, &["outside/package-lock.json".into()]).is_err());
        Ok::<_, Box<dyn std::error::Error>>(())
    })();
    fs::remove_dir_all(root)?;
    result
}
#[test]
fn shell_arguments_keep_reserved_characters_literal() {
    assert_eq!(shell_quote("plain"), "'plain'");
    assert_eq!(shell_quote("a'$(command)"), "'a'\"'\"'$(command)'");
}
