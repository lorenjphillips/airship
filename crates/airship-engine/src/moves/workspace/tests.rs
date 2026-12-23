use super::*;
use std::os::unix::fs::{PermissionsExt, symlink};
mod tracking;

#[test]
fn directory_round_trip_detects_corruption_and_preserves_source() -> Result<()> {
    let root = std::env::temp_dir()
        .canonicalize()
        .map_err(error)?
        .join(format!(
            "airship-workspace-{}",
            crate::operations::random_hex(8).map_err(error)?
        ));
    fs::create_dir(&root).map_err(error)?;
    let source = session::directory(&root, Path::new("source"))?;
    let bundle = session::directory(&root, Path::new("bundle"))?;
    let dest = session::directory(&root, Path::new("destination"))?;
    session::put(&source, Path::new("file name"), b"exact bytes\n")?;
    symlink("file name", source.join("link")).map_err(error)?;
    let manifest = snapshot(&source, &bundle)?;
    prepare(&bundle, &dest, &digest(&manifest)?)?;
    verify(&source, &manifest)?;
    verify(&dest, &manifest)?;
    assert!(prepare(&bundle, &dest, &digest(&manifest)?).is_err());
    fs::write(bundle.join("files/file name"), b"corrupt").map_err(error)?;
    assert!(load(&bundle).is_err());
    assert_eq!(
        fs::read(source.join("file name")).map_err(error)?,
        b"exact bytes\n"
    );
    fs::remove_dir_all(root).map_err(error)?;
    Ok(())
}

struct Fixture {
    root: PathBuf,
    source: PathBuf,
    bundle: PathBuf,
    destination: PathBuf,
}

impl Fixture {
    fn new() -> Result<Self> {
        let root = std::env::temp_dir()
            .canonicalize()
            .map_err(error)?
            .join(format!(
                "airship-portable-{}",
                crate::operations::random_hex(8).map_err(error)?
            ));
        fs::create_dir(&root).map_err(error)?;
        Ok(Self {
            source: session::directory(&root, Path::new("source"))?,
            bundle: session::directory(&root, Path::new("bundle"))?,
            destination: session::directory(&root, Path::new("destination"))?,
            root,
        })
    }

    fn init(&self) -> Result<()> {
        git(&self.source, &words(&["init", "--quiet", "-b", "work"]))?;
        git(&self.source, &words(&["config", "user.name", "Fixture"]))?;
        git(
            &self.source,
            &words(&["config", "user.email", "fixture@example.invalid"]),
        )?;
        Ok(())
    }

    fn put(&self, path: &str, bytes: &[u8]) -> Result<()> {
        if let Some(parent) = Path::new(path)
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
        {
            session::directory(&self.source, parent)?;
        }
        fs::write(self.source.join(path), bytes).map_err(error)
    }

    fn commit(&self) -> Result<()> {
        git(&self.source, &words(&["add", "--all"]))?;
        git(
            &self.source,
            &words(&["commit", "--quiet", "-m", "Fixture work"]),
        )?;
        Ok(())
    }

    fn land(&self) -> Result<Manifest> {
        let manifest = snapshot(&self.source, &self.bundle)?;
        verify(&self.source, &manifest)?;
        prepare(&self.bundle, &self.destination, &digest(&manifest)?)?;
        Ok(manifest)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn portable_git_delta_round_trip_preserves_index_worktree_and_unpushed_history() -> Result<()> {
    let f = Fixture::new()?;
    f.init()?;
    for name in [
        "clean",
        "staged",
        "unstaged",
        "both",
        "deleted",
        "staged-delete",
        "rename\nold",
        "executable",
    ] {
        f.put(name, b"committed\n")?;
    }
    f.commit()?;
    git(&f.source, &words(&["branch", "unrelated"]))?;
    git(&f.source, &words(&["tag", "unrelated-tag"]))?;
    f.put("unpushed", b"local commit\n")?;
    f.commit()?;
    f.put("staged", b"staged\n")?;
    f.put("both", b"index\n")?;
    git(&f.source, &words(&["add", "staged", "both"]))?;
    f.put("both", b"working\n")?;
    f.put("unstaged", b"unstaged\n")?;
    f.put("new file\nname", b"untracked\n")?;
    fs::remove_file(f.source.join("deleted")).map_err(error)?;
    git(&f.source, &words(&["rm", "staged-delete"]))?;
    git(&f.source, &words(&["mv", "rename\nold", "rename\nnew"]))?;
    fs::set_permissions(
        f.source.join("executable"),
        fs::Permissions::from_mode(0o700),
    )
    .map_err(error)?;
    let manifest = f.land()?;
    assert!(!f.bundle.join("files/clean").exists());
    assert!(!f.bundle.join("files/unpushed").exists());
    assert_eq!(
        fs::read(f.destination.join("clean")).map_err(error)?,
        b"committed\n"
    );
    assert_eq!(
        fs::read(f.destination.join("unpushed")).map_err(error)?,
        b"local commit\n"
    );
    assert_eq!(
        git(
            &f.source,
            &words(&["status", "--porcelain=v1", "-z", "--untracked-files=all"])
        )?,
        git(
            &f.destination,
            &words(&["status", "--porcelain=v1", "-z", "--untracked-files=all"])
        )?
    );
    let refs = git(
        &f.source,
        &[
            "bundle".into(),
            "list-heads".into(),
            f.bundle.join("history.bundle").into_os_string(),
        ],
    )?;
    let refs = String::from_utf8(refs).map_err(error)?;
    assert!(refs.contains("refs/heads/work"));
    assert!(!refs.contains("unrelated"));
    assert!(git(&f.source, &words(&["remote"]))?.is_empty());
    fs::write(f.destination.join("clean"), b"changed after landing\n").map_err(error)?;
    assert!(verify(&f.destination, &manifest).is_err());
    Ok(())
}

#[test]
fn portable_tracked_tree_carries_only_changed_bytes() -> Result<()> {
    let f = Fixture::new()?;
    f.init()?;
    f.put("large", &vec![b'x'; 11 * 1024 * 1024])?;
    f.put("large-deleted", &vec![b'x'; 11 * 1024 * 1024])?;
    for index in 0..12 {
        f.put(&format!("tree/{index}"), b"unchanged\n")?;
    }
    f.put("edit", b"before\n")?;
    f.commit()?;
    f.put("edit", b"after\n")?;
    fs::remove_file(f.source.join("large-deleted")).map_err(error)?;
    let checks = super::super::options::workspace_checks(&f.source, &f.root);
    assert_eq!(
        checks
            .iter()
            .find(|check| check["id"] == "ws.carry_size")
            .map(|check| check["level"].as_str()),
        Some(Some("pass"))
    );
    let manifest = f.land()?;
    assert_eq!(manifest.entries.len(), 1);
    assert_eq!(manifest.bytes, 6);
    assert!(!f.bundle.join("files/large").exists());
    assert_eq!(
        fs::metadata(f.destination.join("large"))
            .map_err(error)?
            .len(),
        11 * 1024 * 1024
    );
    Ok(())
}

#[test]
fn portable_ignored_secrets_are_names_only_and_precopy_excludes_them() -> Result<()> {
    let f = Fixture::new()?;
    f.init()?;
    f.put(
        ".gitignore",
        b".env*\n*.pem\n*.key\n.npmrc\n.netrc\nignored/\noutput/\n",
    )?;
    f.commit()?;
    let names = [
        ".env",
        ".env.local",
        "private.pem",
        "private.key",
        ".npmrc",
        ".netrc",
        "ignored/nested/.env",
    ];
    for name in names {
        let path = f.source.join(name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(error)?;
        }
        symlink("/unreadable-secret-fixture", &path).map_err(error)?;
    }
    f.put("output/large", &vec![b'x'; 11 * 1024 * 1024])?;
    f.put("work", b"tiny\n")?;
    f.put("node_modules/dependency", b"rebuild dependency\n")?;
    f.put("build/generated", b"rebuild output\n")?;
    let cache = session::directory(&f.root, Path::new("cache"))?;
    assert_eq!(precopy(&f.source, &cache)?, 5);
    let checks = super::super::options::workspace_checks(&f.source, &f.root);
    let report = checks
        .iter()
        .find(|check| check["id"] == "ws.ignored")
        .ok_or_else(|| error("missing ignored check"))?
        .to_string();
    let manifest = f.land()?;
    let serialized = serde_json::to_value(&manifest).map_err(error)?;
    for name in names {
        assert!(report.contains(name));
        assert!(
            serialized["delta"]["ignored_secrets"]
                .as_array()
                .is_some_and(|paths| paths.contains(&serde_json::json!(name)))
        );
        assert!(f.destination.join(name).symlink_metadata().is_err());
    }
    assert!(
        !serde_json::to_string(&manifest)
            .map_err(error)?
            .contains("unreadable-secret-fixture")
    );
    assert_eq!(manifest.entries.len(), 1);
    assert_eq!(manifest.bytes, 5);
    assert!(!f.destination.join("node_modules").exists());
    assert!(!f.destination.join("build").exists());
    Ok(())
}

#[test]
fn portable_multiple_repositories_refuse_even_with_leave() -> Result<()> {
    let f = Fixture::new()?;
    for path in ["one/.git", "group/two/.git"] {
        fs::create_dir_all(f.source.join(path)).map_err(error)?;
    }
    let checks = super::super::options::workspace_checks(&f.source, &f.root);
    let check = checks
        .iter()
        .find(|check| check["id"] == "ws.multiple_repos")
        .ok_or_else(|| error("missing multi-repo check"))?;
    assert_eq!(check["level"], "fail");
    assert_eq!(check["leavable"], false);
    let failure = snapshot_with_leaves(
        &f.source,
        &f.bundle,
        &BTreeSet::from(["ws.nested_repo".into()]),
    )
    .err()
    .ok_or_else(|| error("multi repo must refuse"))?;
    assert_eq!(failure.code, "preflight_failed");
    assert_eq!(
        failure.message,
        "This folder holds 2 repositories. Start the unit in one of them, or move a single project."
    );
    Ok(())
}

#[test]
fn portable_file_directory_and_symlink_transitions_round_trip() -> Result<()> {
    let f = Fixture::new()?;
    f.init()?;
    f.put("to-dir", b"old\n")?;
    f.put("to-file/child", b"old\n")?;
    f.put("to-link", b"old\n")?;
    symlink("to-link", f.source.join("from-link")).map_err(error)?;
    f.commit()?;
    fs::remove_file(f.source.join("to-dir")).map_err(error)?;
    f.put("to-dir/child", b"new\n")?;
    fs::remove_dir_all(f.source.join("to-file")).map_err(error)?;
    f.put("to-file", b"new\n")?;
    fs::remove_file(f.source.join("to-link")).map_err(error)?;
    symlink("to-file", f.source.join("to-link")).map_err(error)?;
    fs::remove_file(f.source.join("from-link")).map_err(error)?;
    f.put("from-link", b"new\n")?;
    f.land()?;
    Ok(())
}
#[test]
fn portable_second_review_repository_subdirectory_never_uses_directory_carry() -> Result<()> {
    let f = Fixture::new()?;
    f.init()?;
    f.put("subdir/work", b"committed\n")?;
    f.put(".gitignore", b"subdir/.env\n")?;
    f.commit()?;
    f.put("subdir/.env", b"ignored secret\n")?;
    fs::set_permissions(
        f.source.join("subdir/.env"),
        fs::Permissions::from_mode(0o000),
    )
    .map_err(error)?;
    let cache = session::directory(&f.root, Path::new("cache"))?;
    for failure in [
        precopy(&f.source.join("subdir"), &cache)
            .err()
            .ok_or_else(|| error("subdirectory must refuse"))?,
        snapshot(&f.source.join("subdir"), &f.bundle)
            .err()
            .ok_or_else(|| error("subdirectory must refuse"))?,
    ] {
        assert!(
            failure.message.contains("repository workspace root"),
            "{failure:?}"
        );
    }
    assert!(fs::read_dir(cache).map_err(error)?.next().is_none());
    assert!(fs::read_dir(&f.bundle).map_err(error)?.next().is_none());
    Ok(())
}

#[test]
fn portable_second_review_nested_repositories_never_enter_precopy() -> Result<()> {
    for outer_git in [false, true] {
        for linked in [false, true] {
            let f = Fixture::new()?;
            f.put("work", b"outer work\n")?;
            if outer_git {
                f.init()?;
                f.commit()?;
                f.put("work", b"outer edit\n")?;
            }
            let project = f.source.join("project");
            if linked {
                let repo = session::directory(&f.root, Path::new("repository"))?;
                git(&repo, &words(&["init", "--quiet"]))?;
                git(
                    &repo,
                    &words(&[
                        "-c",
                        "user.name=Fixture",
                        "-c",
                        "user.email=fixture@example.invalid",
                        "commit",
                        "--allow-empty",
                        "--quiet",
                        "-m",
                        "Fixture work",
                    ]),
                )?;
                git(
                    &repo,
                    &[
                        "worktree".into(),
                        "add".into(),
                        "--detach".into(),
                        project.as_os_str().into(),
                    ],
                )?;
            } else {
                fs::create_dir(&project).map_err(error)?;
                git(&project, &words(&["init", "--quiet"]))?;
            }
            fs::write(project.join(".gitignore"), b".env\n").map_err(error)?;
            fs::write(project.join(".env"), b"nested secret\n").map_err(error)?;
            fs::set_permissions(project.join(".env"), fs::Permissions::from_mode(0o000))
                .map_err(error)?;
            let cache = session::directory(&f.root, Path::new("cache"))?;
            precopy(&f.source, &cache)?;
            let cached = fs::read_dir(&cache)
                .map_err(error)?
                .collect::<std::io::Result<Vec<_>>>()
                .map_err(error)?;
            assert_eq!(cached.len(), 1);
            let expected = if outer_git {
                b"outer edit\n"
            } else {
                b"outer work\n"
            };
            assert!(cache.join(crate::operations::hash(expected)).is_file());
            let manifest = snapshot_with_leaves(
                &f.source,
                &f.bundle,
                &BTreeSet::from(["ws.nested_repo".into()]),
            )?;
            assert_eq!(manifest.entries.len(), 1);
            assert_eq!(manifest.entries[0].path, Path::new("work"));
            assert!(!f.bundle.join("files/project").exists());
        }
    }
    Ok(())
}

#[test]
fn portable_second_review_composed_links_refuse_at_source() -> Result<()> {
    for tracked in [false, true] {
        for outside_exists in [false, true] {
            let f = Fixture::new()?;
            if tracked {
                f.init()?;
            }
            symlink(".", f.source.join("inward")).map_err(error)?;
            symlink("inward/../outside", f.source.join("escape")).map_err(error)?;
            if outside_exists {
                fs::write(f.root.join("outside"), b"outside secret\n").map_err(error)?;
                fs::set_permissions(f.root.join("outside"), fs::Permissions::from_mode(0o000))
                    .map_err(error)?;
            }
            if tracked {
                f.commit()?;
            }
            assert!(snapshot(&f.source, &f.bundle).is_err());
            assert!(!f.bundle.join("history.bundle").exists());
        }
    }
    Ok(())
}

fn historic_link_manifest(f: &Fixture, tracked: bool) -> Result<Manifest> {
    let mut manifest = Manifest {
        delta: None,
        entries: vec![],
        head: None,
        bundle_sha256: None,
        index_sha256: None,
        bytes: 0,
    };
    if tracked {
        let head = String::from_utf8(git(&f.source, &words(&["rev-parse", "HEAD"]))?)
            .map_err(error)?
            .trim()
            .to_owned();
        git(
            &f.source,
            &[
                "bundle".into(),
                "create".into(),
                f.bundle.join("history.bundle").into_os_string(),
                "HEAD".into(),
            ],
        )?;
        manifest.head = Some(head);
        manifest.bundle_sha256 = Some(crate::operations::hash(&session::read(
            &f.bundle,
            Path::new("history.bundle"),
        )?));
        session::put(&f.bundle, Path::new("index.patch"), b"")?;
        manifest.index_sha256 = Some(crate::operations::hash(b""));
        manifest.delta = Some(Delta {
            deleted: vec![],
            ignored_secrets: vec![],
            worktree_sha256: worktree_digest(&f.source)?,
            tracked_sha256: Some(tracked_digest(&f.source)?),
            branch: None,
            tracking: None,
        });
    } else {
        for name in ["inward", "escape"] {
            manifest.entries.push(Entry {
                path: name.into(),
                sha256: None,
                bytes: 0,
                executable: false,
                link: Some(fs::read_link(f.source.join(name)).map_err(error)?),
            });
        }
    }
    fs::write(
        f.bundle.join("workspace.json"),
        serde_json::to_vec(&manifest).map_err(error)?,
    )
    .map_err(error)?;
    Ok(manifest)
}

#[test]
fn portable_second_review_landing_resolves_clean_and_carried_link_graphs() -> Result<()> {
    for tracked in [false, true] {
        for outside_exists in [false, true] {
            let f = Fixture::new()?;
            if tracked {
                f.init()?;
            }
            symlink(".", f.source.join("inward")).map_err(error)?;
            symlink("inward/../outside", f.source.join("escape")).map_err(error)?;
            if outside_exists {
                fs::write(f.root.join("outside"), b"outside secret\n").map_err(error)?;
                fs::set_permissions(f.root.join("outside"), fs::Permissions::from_mode(0o000))
                    .map_err(error)?;
            }
            if tracked {
                f.commit()?;
            }
            let manifest = historic_link_manifest(&f, tracked)?;
            assert!(verify(&f.source, &manifest).is_err());
            assert!(prepare(&f.bundle, &f.destination, &digest(&manifest)?).is_err());
            assert!(
                fs::read_dir(&f.destination)
                    .map_err(error)?
                    .next()
                    .is_none()
            );
        }
    }
    Ok(())
}

#[test]
fn portable_second_review_old_delta_requires_new_source_snapshot() -> Result<()> {
    let f = Fixture::new()?;
    f.init()?;
    f.put("clean", b"committed\n")?;
    f.commit()?;
    let mut manifest = snapshot(&f.source, &f.bundle)?;
    git(&f.source, &words(&["config", "core.autocrlf", "true"]))?;
    fs::remove_file(f.source.join("clean")).map_err(error)?;
    git(&f.source, &words(&["checkout", "--", "clean"]))?;
    assert_eq!(
        fs::read(f.source.join("clean")).map_err(error)?,
        b"committed\r\n"
    );
    manifest
        .delta
        .as_mut()
        .ok_or_else(|| error("missing delta"))?
        .tracked_sha256 = None;
    let bytes = serde_json::to_vec(&manifest).map_err(error)?;
    assert!(!String::from_utf8_lossy(&bytes).contains("tracked_sha256"));
    fs::write(f.bundle.join("workspace.json"), &bytes).map_err(error)?;
    let failure = prepare(&f.bundle, &f.destination, &digest(&manifest)?)
        .err()
        .ok_or_else(|| error("legacy delta must refuse"))?;
    assert!(failure.message.contains("ws.tracked_fingerprint"));
    assert!(failure.message.contains("source"));
    assert!(verify(&f.source, &manifest).is_err());
    assert!(
        fs::read_dir(&f.destination)
            .map_err(error)?
            .next()
            .is_none()
    );
    Ok(())
}

#[test]
fn portable_second_review_legacy_crlf_refuses_before_artifacts() -> Result<()> {
    let f = Fixture::new()?;
    f.init()?;
    f.put(".gitattributes", b"clean crlf\n")?;
    f.put("clean", b"committed\n")?;
    f.commit()?;
    git(&f.source, &words(&["config", "core.eol", "crlf"]))?;
    git(&f.source, &words(&["config", "core.autocrlf", "false"]))?;
    fs::remove_file(f.source.join("clean")).map_err(error)?;
    git(&f.source, &words(&["checkout", "--", "clean"]))?;
    assert_eq!(
        fs::read(f.source.join("clean")).map_err(error)?,
        b"committed\r\n"
    );
    assert!(git(&f.source, &words(&["status", "--porcelain=v1", "-z"]))?.is_empty());
    let checks = super::super::options::workspace_checks(&f.source, &f.root);
    assert!(
        checks
            .iter()
            .any(|check| check["id"] == "ws.carry_size" && check["level"] == "fail")
    );
    assert!(snapshot(&f.source, &f.bundle).is_err());
    assert!(fs::read_dir(&f.bundle).map_err(error)?.next().is_none());
    Ok(())
}

#[test]
fn portable_second_review_failed_verification_never_populates_destination() -> Result<()> {
    let f = Fixture::new()?;
    f.init()?;
    f.put("clean", b"committed\n")?;
    f.commit()?;
    let original = snapshot(&f.source, &f.bundle)?;
    let mut manifest = original.clone();
    manifest
        .delta
        .as_mut()
        .ok_or_else(|| error("missing delta"))?
        .tracked_sha256 = Some("0".repeat(64));
    fs::write(
        f.bundle.join("workspace.json"),
        serde_json::to_vec(&manifest).map_err(error)?,
    )
    .map_err(error)?;
    assert!(prepare(&f.bundle, &f.destination, &digest(&manifest)?).is_err());
    assert!(
        fs::read_dir(&f.destination)
            .map_err(error)?
            .next()
            .is_none()
    );
    fs::write(
        f.bundle.join("workspace.json"),
        serde_json::to_vec(&original).map_err(error)?,
    )
    .map_err(error)?;
    prepare(&f.bundle, &f.destination, &digest(&original)?)?;
    verify(&f.destination, &original)?;
    Ok(())
}

#[test]
fn portable_second_review_full_legacy_snapshot_remains_verified() -> Result<()> {
    let f = Fixture::new()?;
    f.init()?;
    f.put("clean", b"committed\n")?;
    f.commit()?;
    let mut manifest = snapshot(&f.source, &f.bundle)?;
    manifest.delta = None;
    snapshot_entry(
        &f.source,
        Path::new("clean"),
        &mut manifest.entries,
        &mut manifest.bytes,
        &f.bundle,
    )?;
    fs::write(
        f.bundle.join("workspace.json"),
        serde_json::to_vec(&manifest).map_err(error)?,
    )
    .map_err(error)?;
    prepare(&f.bundle, &f.destination, &digest(&manifest)?)?;
    verify(&f.destination, &manifest)?;
    fs::write(f.destination.join("clean"), b"changed\n").map_err(error)?;
    assert!(verify(&f.destination, &manifest).is_err());
    Ok(())
}

#[test]
fn portable_review_ignored_index_removals_never_read_replacements() -> Result<()> {
    for rename in [false, true] {
        let f = Fixture::new()?;
        f.init()?;
        f.put(".env", b"placeholder\n")?;
        f.commit()?;
        if rename {
            git(&f.source, &words(&["mv", ".env", "placeholder"]))?;
        } else {
            git(&f.source, &words(&["rm", "--cached", ".env"]))?;
        }
        f.put(".gitignore", b".env\n")?;
        f.put(".env", b"private replacement\n")?;
        fs::set_permissions(f.source.join(".env"), fs::Permissions::from_mode(0o000))
            .map_err(error)?;
        let cache = session::directory(&f.root, Path::new("cache"))?;
        precopy(&f.source, &cache)?;
        assert!(
            !cache
                .join(crate::operations::hash(b"private replacement\n"))
                .exists()
        );
        let checks = super::super::options::workspace_checks(&f.source, &f.root);
        assert!(
            checks
                .iter()
                .any(|check| check["id"] == "ws.ignored" && check.to_string().contains(".env"))
        );
        let manifest = f.land()?;
        let delta = manifest.delta.ok_or_else(|| error("missing delta"))?;
        assert!(delta.deleted.contains(&PathBuf::from(".env")));
        assert!(delta.ignored_secrets.contains(&PathBuf::from(".env")));
        assert!(!f.bundle.join("files/.env").exists());
        assert!(!f.destination.join(".env").exists());
        assert!(
            manifest
                .entries
                .iter()
                .all(|entry| entry.path != Path::new(".env"))
        );
    }
    Ok(())
}

#[test]
fn portable_review_crlf_and_filters_refuse_before_freeze() -> Result<()> {
    for filter in [false, true] {
        let f = Fixture::new()?;
        f.init()?;
        f.put("clean", b"committed\n")?;
        if filter {
            f.put(".gitattributes", b"clean filter=fixture\n")?;
            git(
                &f.source,
                &words(&["config", "filter.fixture.clean", "cat"]),
            )?;
            git(
                &f.source,
                &words(&["config", "filter.fixture.smudge", "cat"]),
            )?;
        }
        f.commit()?;
        if !filter {
            git(&f.source, &words(&["config", "core.autocrlf", "true"]))?;
            fs::remove_file(f.source.join("clean")).map_err(error)?;
            git(&f.source, &words(&["checkout", "--", "clean"]))?;
            assert_eq!(
                fs::read(f.source.join("clean")).map_err(error)?,
                b"committed\r\n"
            );
        }
        assert!(git(&f.source, &words(&["status", "--porcelain=v1", "-z"]))?.is_empty());
        let checks = super::super::options::workspace_checks(&f.source, &f.root);
        assert!(
            checks
                .iter()
                .any(|check| check["id"] == "ws.carry_size" && check["level"] == "fail")
        );
        let failure = snapshot(&f.source, &f.bundle)
            .err()
            .ok_or_else(|| error("transformation must refuse early"))?;
        assert!(failure.message.contains("transformation"));
        assert!(!f.bundle.join("history.bundle").exists());
    }
    Ok(())
}

#[test]
fn portable_review_filemode_false_preserves_and_verifies_actual_tree() -> Result<()> {
    let f = Fixture::new()?;
    f.init()?;
    f.put("clean", b"committed\n")?;
    f.commit()?;
    git(&f.source, &words(&["config", "core.filemode", "false"]))?;
    fs::set_permissions(f.source.join("clean"), fs::Permissions::from_mode(0o700))
        .map_err(error)?;
    let manifest = f.land()?;
    assert_ne!(
        fs::metadata(f.destination.join("clean"))
            .map_err(error)?
            .mode()
            & 0o111,
        0
    );
    git(
        &f.destination,
        &words(&["config", "core.filemode", "false"]),
    )?;
    fs::set_permissions(
        f.destination.join("clean"),
        fs::Permissions::from_mode(0o600),
    )
    .map_err(error)?;
    assert!(verify(&f.destination, &manifest).is_err());
    Ok(())
}

#[test]
fn portable_review_clean_tree_verification_ignores_git_normalization() -> Result<()> {
    let f = Fixture::new()?;
    f.init()?;
    f.put("clean", b"committed\n")?;
    f.commit()?;
    let manifest = f.land()?;
    git(&f.destination, &words(&["config", "core.autocrlf", "true"]))?;
    fs::remove_file(f.destination.join("clean")).map_err(error)?;
    git(&f.destination, &words(&["checkout", "--", "clean"]))?;
    assert!(git(&f.destination, &words(&["status", "--porcelain=v1", "-z"]))?.is_empty());
    assert!(verify(&f.destination, &manifest).is_err());
    Ok(())
}

#[test]
fn portable_review_linked_worktree_groups_refuse_even_with_leave() -> Result<()> {
    for mixed in [false, true] {
        let f = Fixture::new()?;
        let repo = session::directory(&f.root, Path::new("repository"))?;
        git(&repo, &words(&["init", "--quiet"]))?;
        git(
            &repo,
            &words(&[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "commit",
                "--allow-empty",
                "--quiet",
                "-m",
                "Fixture work",
            ]),
        )?;
        for name in ["one", "two"] {
            let path = f.source.join(name);
            if mixed && name == "two" {
                fs::create_dir(&path).map_err(error)?;
                git(&path, &words(&["init", "--quiet"]))?;
            } else {
                git(
                    &repo,
                    &[
                        "worktree".into(),
                        "add".into(),
                        "--detach".into(),
                        path.into_os_string(),
                    ],
                )?;
            }
        }
        assert_eq!(repository_count(&f.source)?, 2);
        let checks = super::super::options::workspace_checks(&f.source, &f.root);
        assert!(checks.iter().any(|check| check["id"] == "ws.multiple_repos"
            && check["level"] == "fail"
            && check["leavable"] == false));
        for leave in [BTreeSet::new(), BTreeSet::from(["ws.nested_repo".into()])] {
            let failure = snapshot_with_leaves(&f.source, &f.bundle, &leave)
                .err()
                .ok_or_else(|| error("linked worktrees must refuse"))?;
            assert_eq!(failure.code, "preflight_failed");
            assert_eq!(failure.message, multiple_repositories(2));
        }
    }
    Ok(())
}

#[test]
fn portable_review_intent_to_add_refuses_before_freeze() -> Result<()> {
    let f = Fixture::new()?;
    f.init()?;
    f.put("clean", b"committed\n")?;
    f.commit()?;
    f.put("new", b"pending\n")?;
    git(&f.source, &words(&["add", "-N", "new"]))?;
    let checks = super::super::options::workspace_checks(&f.source, &f.root);
    assert!(
        checks
            .iter()
            .any(|check| check["id"] == "ws.carry_size" && check["level"] == "fail")
    );
    let failure = snapshot(&f.source, &f.bundle)
        .err()
        .ok_or_else(|| error("intent-to-add must refuse early"))?;
    assert!(failure.message.contains("intent-to-add"));
    assert!(!f.bundle.join("history.bundle").exists());
    Ok(())
}

#[test]
fn portable_hidden_index_changes_refuse_before_carry() -> Result<()> {
    for flag in ["--assume-unchanged", "--skip-worktree"] {
        let f = Fixture::new()?;
        f.init()?;
        f.put("work", b"committed\n")?;
        f.commit()?;
        git(&f.source, &words(&["update-index", flag, "work"]))?;
        f.put("work", b"hidden edit\n")?;
        assert!(git(&f.source, &words(&["status", "--porcelain=v1", "-z"]))?.is_empty());
        let checks = super::super::options::workspace_checks(&f.source, &f.root);
        assert_eq!(
            checks
                .iter()
                .find(|check| check["id"] == "ws.carry_size")
                .map(|check| check["level"].as_str()),
            Some(Some("fail"))
        );
        let failure = snapshot(&f.source, &f.bundle)
            .err()
            .ok_or_else(|| error("hidden changes must refuse"))?;
        assert!(failure.message.contains("index flags"));
        assert_eq!(
            fs::read(f.source.join("work")).map_err(error)?,
            b"hidden edit\n"
        );
    }
    Ok(())
}
