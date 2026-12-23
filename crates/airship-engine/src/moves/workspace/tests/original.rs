use super::super::original::{Arriving, Left, land, land_with, landed, undo};
use super::*;
use std::{
    collections::BTreeMap,
    panic::{AssertUnwindSafe, catch_unwind, resume_unwind},
};

type State = BTreeMap<PathBuf, (u32, Vec<u8>)>;

struct Trip {
    f: Fixture,
    folder: PathBuf,
    digest: String,
    returning: PathBuf,
    prepared: PathBuf,
}

fn write(folder: &Path, files: &[(&str, &str)]) -> Result<()> {
    for (name, text) in files {
        let path = folder.join(name);
        fs::create_dir_all(path.parent().ok_or_else(|| error("parent"))?).map_err(error)?;
        fs::write(path, text).map_err(error)?;
    }
    Ok(())
}

fn send(folder: &Path, bundle: &Path, landing: &Path) -> Result<()> {
    let manifest = snapshot(folder, bundle)?;
    let session = br#"{"runtime":"fixture","id":null,"files":[],"index_line":null}"#;
    session::put(bundle, Path::new("session.json"), session)?;
    prepare(bundle, landing, &digest(&manifest)?).map(|_| ())
}

fn trip() -> Result<Trip> {
    let f = Fixture::new()?;
    let folder = f.source.clone();
    let files = [
        ("kept", "kept"),
        ("changed", "old"),
        ("deep/down/removed", "gone"),
        ("deep/stays", "here"),
        ("was-file", "file"),
        ("was-folder/inner", "inner"),
    ];
    write(&folder, &files)?;
    let private = fs::Permissions::from_mode(0o710);
    fs::set_permissions(folder.join("deep/down"), private).map_err(error)?;
    let mode = fs::Permissions::from_mode(0o640);
    fs::set_permissions(folder.join("changed"), mode).map_err(error)?;
    send(&folder, &f.bundle, &f.destination)?;
    worked(&f.destination)?;
    let returning = session::directory(&f.root, Path::new("returning"))?;
    let prepared = session::directory(&f.root, Path::new("prepared"))?;
    send(&f.destination, &returning, &prepared)?;
    Ok(Trip {
        digest: bundle_digest(&f.bundle)?,
        folder,
        returning,
        prepared,
        f,
    })
}

fn worked(folder: &Path) -> Result<()> {
    fs::remove_dir_all(folder.join("deep/down")).map_err(error)?;
    fs::remove_dir_all(folder.join("was-folder")).map_err(error)?;
    fs::remove_file(folder.join("was-file")).map_err(error)?;
    let files = [
        ("changed", "new"),
        ("was-file/now", "a folder"),
        ("was-folder", "now a file"),
        ("fresh/run", "#!/bin/sh"),
    ];
    write(folder, &files)?;
    let run_it = fs::Permissions::from_mode(0o755);
    fs::set_permissions(folder.join("fresh/run"), run_it).map_err(error)?;
    symlink("kept", folder.join("link")).map_err(error)
}

fn state(folder: &Path) -> Result<State> {
    let mut state = State::new();
    let mut pending = vec![folder.to_path_buf()];
    while let Some(next) = pending.pop() {
        for entry in fs::read_dir(next).map_err(error)? {
            let path = entry.map_err(error)?.path();
            let found = fs::symlink_metadata(&path).map_err(error)?;
            let bytes = if found.is_dir() {
                pending.push(path.clone());
                Vec::new()
            } else {
                let link = fs::read_link(&path).map(|it| it.into_os_string().into_encoded_bytes());
                link.or_else(|_| fs::read(&path)).map_err(error)?
            };
            let name = path.strip_prefix(folder).map_err(error)?;
            state.insert(name.into(), (found.mode(), bytes));
        }
    }
    Ok(state)
}

impl Trip {
    fn vault(&self, name: &str) -> Result<PathBuf> {
        session::directory(&self.f.root, Path::new(&format!("vault-{name}")))
    }

    fn left<'a>(&'a self, folder: &'a Path) -> Left<'a> {
        Left {
            folder,
            bundle: &self.f.bundle,
            digest: &self.digest,
        }
    }

    fn arriving(&self) -> Arriving<'_> {
        Arriving {
            prepared: &self.prepared,
            bundle: &self.returning,
        }
    }

    fn refused(&self, folder: &Path, name: &str) -> Result<String> {
        let vault = self.vault(name)?;
        let outcome = land(&vault, &self.left(folder), &self.arriving())?;
        assert_eq!(landed(&vault)?.is_some(), outcome.is_ok());
        Ok(outcome.err().unwrap_or_default())
    }

    fn stopped(&self, vault: &Path, fail: usize, crash: usize) -> Result<usize> {
        let mut steps = 0;
        let mut step = || {
            steps += 1;
            if steps == crash {
                resume_unwind(Box::new(()));
            }
            (steps != fail)
                .then_some(())
                .ok_or_else(|| error("stopped"))
        };
        let (left, arriving) = (self.left(&self.folder), self.arriving());
        let attempt = AssertUnwindSafe(|| land_with(vault, &left, &arriving, &mut step));
        let outcome = catch_unwind(attempt).ok().transpose()?;
        let failed = outcome.map(|outcome| outcome.is_err());
        assert_eq!(failed, (steps != crash).then_some(fail > 0));
        Ok(steps)
    }
}

#[test]
fn a_returning_session_lands_in_its_folder_or_leaves_it_as_it_was() -> Result<()> {
    let trip = trip()?;
    let folder = &trip.folder;
    let before = state(folder)?;
    let vault = trip.vault("whole")?;
    let steps = trip.stopped(&vault, 0, usize::MAX)?;
    assert_eq!(landed(&vault)?.as_deref(), Some(folder.as_path()));
    let now = state(folder)?;
    for (name, mode, text) in [
        ("changed", 0o640, "new"),
        ("was-file/now", 0o600, "a folder"),
        ("was-folder", 0o600, "now a file"),
        ("fresh/run", 0o700, "#!/bin/sh"),
        ("fresh", 0o700, ""),
    ] {
        let (found, bytes) = &now[Path::new(name)];
        assert_eq!((found & 0o777, bytes.as_slice()), (mode, text.as_bytes()));
    }
    assert!(!now.contains_key(Path::new("deep/down")));
    undo(&vault)?;
    assert_eq!(state(folder)?, before);
    assert_eq!(landed(&vault)?, None);

    let vault = trip.vault("failed")?;
    let all = trip.stopped(&vault, steps, usize::MAX)?;
    assert_eq!(state(folder)?, before);
    assert!(all > steps + 10);
    for at in 1..=all {
        let vault = trip.vault(&at.to_string())?;
        trip.stopped(&vault, steps, at)?;
        let replayed = land(&vault, &trip.left(folder), &trip.arriving())?;
        assert!(replayed.is_err_and(|it| it.contains("stopped")), "{at}");
        assert_eq!(state(folder)?, before, "{at}");
    }
    Ok(())
}

#[test]
fn a_folder_that_is_not_as_the_session_left_it_stays_untouched() -> Result<()> {
    let trip = trip()?;
    let since = "has changed since";
    for (name, file, reason) in [
        ("edit", "kept", since),
        ("new", "new", since),
        ("project", ".git/HEAD", since),
        ("same", ".DS_Store", ""),
    ] {
        let folder = trip.f.root.join(name);
        let copied = std::process::Command::new("/bin/cp")
            .args(["-R", "-p"])
            .args([&trip.folder, &folder])
            .status();
        assert!(copied.is_ok_and(|status| status.success()));
        write(&folder, &[(file, "mine")])?;
        let before = state(&folder)?;
        let found = trip.refused(&folder, name)?;
        assert!(found.contains(reason), "{name}: {found}");
        assert_eq!(found.is_empty(), reason.is_empty(), "{name}: {found}");
        assert_eq!(state(&folder)? == before, !reason.is_empty(), "{name}");
    }
    let missing = trip.f.root.join("missing");
    assert_eq!(trip.refused(&missing, "missing")?, "no longer exists");
    symlink(&trip.folder, &missing).map_err(error)?;
    let link = trip.refused(&missing, "link")?;
    assert_eq!(link, "is reached through a link");
    write(&trip.f.bundle, &[("session.json", "{}")])?;
    let damaged = trip.refused(&trip.folder, "damaged")?;
    assert!(damaged.ends_with("is damaged"), "{damaged}");
    fs::remove_dir_all(&trip.f.bundle).map_err(error)?;
    let gone = trip.refused(&trip.folder, "gone")?;
    assert!(gone.ends_with("is gone"), "{gone}");
    Ok(())
}

#[test]
fn work_done_before_a_move_is_called_off_is_kept() -> Result<()> {
    let trip = trip()?;
    let folder = &trip.folder;
    let before = state(folder)?;
    let vault = trip.vault("later")?;
    assert_eq!(land(&vault, &trip.left(folder), &trip.arriving())?, Ok(()));
    fs::remove_file(folder.join("link")).map_err(error)?;
    let names = ["changed", "fresh/run", "was-file/more", "was-folder"];
    write(folder, &names.map(|name| (name, "worked on")))?;
    undo(&vault)?;
    assert_eq!(state(folder)?, before);
    let kept = state(&vault.join("after"))?;
    for name in names {
        let found = kept.iter().find(|(path, _)| path.ends_with(name));
        assert_eq!(
            found.map(|(_, found)| found.1.as_slice()),
            Some(&b"worked on"[..])
        );
    }
    let late = land(&vault, &trip.left(folder), &trip.arriving());
    assert!(late.is_err_and(|failure| failure.message.contains("called off")));
    Ok(())
}

#[test]
fn a_folder_swapped_for_a_link_meanwhile_leaves_the_files_behind_it_alone() -> Result<()> {
    let trip = trip()?;
    let (folder, outside) = (&trip.folder, trip.f.root.join("outside"));
    write(&outside, &[("down/removed", "gone")])?;
    let mut swapped = State::new();
    let mut step = || {
        if swapped.is_empty() {
            fs::rename(folder.join("deep"), trip.f.root.join("moved")).map_err(error)?;
            symlink(&outside, folder.join("deep")).map_err(error)?;
            swapped = state(folder)?;
        }
        Ok(())
    };
    let vault = trip.vault("link")?;
    let outcome = land_with(&vault, &trip.left(folder), &trip.arriving(), &mut step)?;
    assert_eq!(outcome, Err("cannot reach deep/down/removed".into()));
    assert_eq!(state(folder)?, swapped);
    assert_eq!(state(&outside)?.len(), 2);
    Ok(())
}
