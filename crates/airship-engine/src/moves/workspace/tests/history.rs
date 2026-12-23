use super::super::{
    ahead::{self, Parcel, Stage, accept, gather, part, unpack},
    history::{agree, discard, held, known, missing, offer},
};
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
    let found = held(&wanted, &home, &[home.join("copy")])?;
    assert!(!f.root.join("history").exists());
    let base = offer(&f.root, &wanted, &home, &[home.join("copy")])?;
    assert_eq!(found, base);
    assert_eq!(offer(&f.root, &wanted, &home, &[])?, base);
    agree(&wanted, &base)?;
    Ok(base)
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
        assert_eq!(missing(&f.source, &base)? > 0, behind);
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
    assert!(agree(&wanted, &["1".repeat(40)]).is_err());
    Ok(())
}

fn on() -> bool {
    true
}

fn arrive(source: &Path, moved: &Path, parcel: &Parcel) -> Result<usize> {
    let mut parts = 0;
    let mut next = None;
    loop {
        match accept(moved, parcel, next.as_ref())? {
            Stage::Held(held) if held < parcel.content.bytes => {
                next = Some(part(source, parcel, held, 700)?);
                parts += 1;
            }
            _ => return Ok(parts),
        }
    }
}

#[test]
fn a_large_history_goes_ahead_in_parts_and_later_commits_follow() -> Result<()> {
    for shared in [false, true] {
        let f = followed()?;
        let moved = session::directory(&f.root, Path::new("arrived"))?;
        let bundle = session::directory(&moved, Path::new("bundle"))?;
        let home = f.root.join("home");
        let base = if shared {
            copy(&f, &[])?;
            let wanted = known(&f.source, &f.root)?.ok_or_else(|| error("missing commits"))?;
            offer(&moved, &wanted, &home, &[home.join("copy")])?
        } else {
            Vec::new()
        };
        for index in 0..4 {
            let lines: Vec<_> = (0..20)
                .map(|line| crate::operations::hash(&[index, line]))
                .collect();
            f.put("file", lines.join("\n").as_bytes())?;
            f.commit()?;
        }
        let parcel = gather(&f.root, &f.source, &base, &on)?;
        assert_eq!(gather(&f.root, &f.source, &base, &on)?, parcel);

        let first = part(&f.root, &parcel, 0, 700)?;
        assert_eq!(accept(&moved, &parcel, Some(&first))?, Stage::Held(700));
        for repeated in [Some(&first), None] {
            assert_eq!(accept(&moved, &parcel, repeated)?, Stage::Held(700));
        }
        assert!(arrive(&f.root, &moved, &parcel)? > 2);
        unpack(&moved, &parcel, &on)?;
        assert_eq!(accept(&moved, &parcel, None)?, Stage::Unpacked);

        assert_eq!(missing(&f.source, &parcel.tips)?, 0);
        f.put("file", b"after the copy\n")?;
        f.commit()?;
        let manifest = snapshot_without(&f.source, &bundle, &BTreeSet::new(), &parcel.tips)?;
        assert!(manifest.bundle_sha256.is_some());
        prepare(&bundle, &f.destination, &digest(&manifest)?)?;
        discard(&moved)?;
        git(&f.destination, &words(&["fsck", "--full", "--strict"]))?;
        let log = &["log", "--format=%H %P %T"];
        assert_eq!(text(&f.destination, log)?, text(&f.source, log)?);
    }
    Ok(())
}

#[test]
fn a_damaged_copy_is_refused_and_a_stopped_one_is_unpacked_later() -> Result<()> {
    let f = followed()?;
    let parcel = gather(&f.root, &f.source, &[], &on)?;
    for (name, damaged) in [("damaged", true), ("whole", false)] {
        let moved = session::directory(&f.root, Path::new(name))?;
        arrive(&f.root, &moved, &parcel)?;
        if damaged {
            let archive = moved.join("ahead/history.bundle");
            let mut bytes = fs::read(&archive).map_err(error)?;
            let last = bytes.len() - 1;
            bytes[last] ^= 1;
            fs::write(&archive, bytes).map_err(error)?;
        }
        if !damaged {
            unpack(&moved, &parcel, &|| false)?;
            let held = Stage::Held(parcel.content.bytes);
            assert_eq!(accept(&moved, &parcel, None)?, held);
        }
        unpack(&moved, &parcel, &on)?;
        let stage = accept(&moved, &parcel, None)?;
        assert_eq!(matches!(stage, Stage::Failed(_)), damaged, "{stage:?}");
        assert_eq!(moved.join("history").exists(), !damaged);
    }
    Ok(())
}

#[test]
fn too_much_history_and_too_little_space_are_refused() {
    let gib = 1024 * 1024 * 1024;
    assert!(ahead::fits(2 * gib, 6 * gib).is_ok());
    assert!(ahead::fits(2 * gib, 5 * gib - 1).is_err());
    assert!(ahead::fits(17 * gib, u64::MAX).is_err());
}
