use super::super::history::{agree, agreed, discard, known, offer};
use super::tracking::followed;
use super::*;

type Spoil = (&'static [&'static str], fn(&Fixture, &Path) -> Result<()>);

fn copy(f: &Fixture, options: &[&str]) -> Result<PathBuf> {
    let home = session::directory(&f.root, Path::new("home"))?;
    let copy = home.join("copy");
    let mut args = words(&["clone", "--quiet"]);
    args.extend(words(options));
    args.push(f.source.clone().into());
    args.push(copy.clone().into());
    git(&f.root, &args)?;
    Ok(copy)
}

fn exchange(f: &Fixture) -> Result<Vec<String>> {
    let wanted = known(&f.source, &f.root)?.ok_or_else(|| error("missing commits"))?;
    let home = f.root.join("home");
    let base = offer(&f.root, &wanted, &home, &[home.join("copy")])?;
    assert_eq!(offer(&f.root, &wanted, &home, &[])?, base);
    agree(&f.root, &wanted, &base)?;
    agreed(&f.root)
}

fn text(folder: &Path, args: &[&str]) -> Result<String> {
    String::from_utf8(git(folder, &words(args))?).map_err(error)
}

#[test]
fn only_commits_the_destination_lacks_are_sent() -> Result<()> {
    for behind in [true, false] {
        let f = followed()?;
        if !behind {
            f.put("file", b"last\n")?;
            f.commit()?;
        }
        let copy = copy(&f, &[])?;
        let shared = text(&f.source, &["rev-parse", "HEAD"])?;
        if behind {
            f.put("file", b"last\n")?;
            f.commit()?;
        }
        let base = exchange(&f)?;
        assert_eq!(base, [shared.trim()]);
        fs::remove_dir_all(copy).map_err(error)?;

        let manifest = snapshot_without(&f.source, &f.bundle, &BTreeSet::new(), &base)?;
        assert_eq!(manifest.bundle_sha256.is_some(), behind);
        if behind {
            let archive = fs::read(f.bundle.join("history.bundle")).map_err(error)?;
            let needs = format!("\n-{}", shared.trim());
            assert!(String::from_utf8_lossy(&archive).contains(&needs));
        }
        prepare(&f.bundle, &f.destination, &digest(&manifest)?)?;
        discard(&f.root)?;
        assert!(!f.root.join("history").exists());
        git(&f.destination, &words(&["fsck", "--full", "--strict"]))?;
        for args in [
            &["log", "--format=%H %P %T"] as &[&str],
            &["rev-list", "--count", "work@{upstream}..work"],
            &["rev-parse", "refs/remotes/origin/HEAD"],
            &["for-each-ref", "refs/heads"],
        ] {
            assert_eq!(text(&f.destination, args)?, text(&f.source, args)?);
        }
        assert_eq!(text(&f.destination, &["for-each-ref", "refs/airship"])?, "");
    }
    Ok(())
}

#[test]
fn incomplete_copies_are_never_used() -> Result<()> {
    let spoil: [Spoil; 4] = [
        (&["--no-local", "--depth", "1"], |_, _| Ok(())),
        (&["--shared"], |_, _| Ok(())),
        (&[], |_, copy| {
            fs::write(copy.join(".git/objects/pack/pack-1.promisor"), b"").map_err(error)
        }),
        (&[], |f, copy| {
            let old = text(&f.source, &["rev-parse", "HEAD~1:file"])?;
            let (folder, name) = old.trim().split_at(2);
            fs::remove_file(copy.join(".git/objects").join(folder).join(name)).map_err(error)
        }),
    ];
    for (options, spoil) in spoil {
        let f = followed()?;
        let copy = copy(&f, options)?;
        spoil(&f, &copy)?;
        let wanted = known(&f.source, &f.root)?.ok_or_else(|| error("missing commits"))?;
        let home = f.root.join("home");
        let base = offer(&f.root, &wanted, &home, &[copy]).unwrap_or_default();
        assert!(base.is_empty(), "{options:?}");
        assert!(!f.root.join("history").exists());
    }
    Ok(())
}

#[test]
fn a_folder_the_source_names_must_lie_inside_the_home() -> Result<()> {
    let f = followed()?;
    copy(&f, &[])?;
    let home = f.root.join("home");
    std::os::unix::fs::symlink(&f.source, home.join("link")).map_err(error)?;
    let mut args = words(&["worktree", "add", "--quiet", "--detach"]);
    args.push(home.join("worktree").into());
    git(&f.source, &args)?;
    let mut wanted = known(&f.source, &f.root)?.ok_or_else(|| error("missing commits"))?;
    for (name, used) in [("link", false), ("worktree", false), ("copy", true)] {
        wanted.folders = vec![name.into()];
        let base = offer(&f.root, &wanted, &home, &[])?;
        assert_eq!(!base.is_empty(), used, "{name}");
    }
    Ok(())
}

#[test]
fn a_move_without_its_agreed_history_never_populates_the_destination() -> Result<()> {
    let alter: [fn(&Fixture, &mut Manifest) -> Result<()>; 3] = [
        |f, _| discard(&f.root),
        |_, manifest| {
            let delta = manifest.delta.as_mut();
            delta.ok_or_else(|| error("missing delta"))?.base = vec!["1".repeat(40)];
            Ok(())
        },
        |_, manifest| {
            let delta = manifest.delta.as_mut();
            delta.ok_or_else(|| error("missing delta"))?.base = Vec::new();
            Ok(())
        },
    ];
    for change in alter {
        let f = followed()?;
        copy(&f, &[])?;
        let base = exchange(&f)?;
        let mut manifest = snapshot_without(&f.source, &f.bundle, &BTreeSet::new(), &base)?;
        change(&f, &mut manifest)?;
        fs::write(
            f.bundle.join("workspace.json"),
            serde_json::to_vec(&manifest).map_err(error)?,
        )
        .map_err(error)?;
        assert!(prepare(&f.bundle, &f.destination, &digest(&manifest)?).is_err());
        assert_eq!(fs::read_dir(&f.destination).map_err(error)?.count(), 0);
    }
    let f = followed()?;
    let wanted = known(&f.source, &f.root)?.ok_or_else(|| error("missing commits"))?;
    assert!(agree(&f.root, &wanted, &["1".repeat(40)]).is_err());
    Ok(())
}
