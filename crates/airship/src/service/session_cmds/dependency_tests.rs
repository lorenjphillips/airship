use super::*;
#[test]
fn scan_skips_dependency_caches_and_symlinks() -> io::Result<()> {
    let root = std::env::temp_dir().join(format!(
        "airship-dependency-fixture-{}",
        engine_units::new_launch_id().map_err(io::Error::other)?
    ));
    std::fs::create_dir(&root)?;
    let result = (|| {
        std::fs::create_dir(root.join("node_modules"))?;
        std::fs::write(root.join("node_modules/package-lock.json"), b"{}")?;
        std::fs::create_dir(root.join("project"))?;
        std::fs::write(root.join("project/uv.lock"), b"")?;
        std::os::unix::fs::symlink(root.join("project"), root.join("linked"))?;
        let mut files = Vec::new();
        dependency_files(&root, &root, &mut files)?;
        assert_eq!(files, vec![PathBuf::from("project/uv.lock")]);
        Ok(())
    })();
    std::fs::remove_dir_all(&root)?;
    result
}
