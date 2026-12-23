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

fn run(folder: &Path, args: &str) -> Result<String> {
    let args: Vec<_> = args.split(' ').collect();
    String::from_utf8(git(folder, &words(&args))?).map_err(error)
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

fn trip(kind: &str, away: fn(&Path) -> Result<()>) -> Result<Trip> {
    let f = Fixture::new()?;
    let mut folder = f.source.clone();
    let files = [
        (".gitignore", "build/\n*.local\n"),
        ("kept", "kept"),
        ("changed", "old"),
        ("deep/down/removed", "gone"),
        ("deep/stays", "here"),
        ("was-file", "file"),
        ("was-folder/inner", "inner"),
    ];
    write(&folder, &files)?;
    if kind != "plain" {
        f.init()?;
        f.commit()?;
        for args in [
            "remote add origin https://example.invalid/team/project.git",
            "update-ref refs/remotes/origin/work HEAD",
            "config branch.work.remote origin",
            "config branch.work.merge refs/heads/work",
        ] {
            run(&folder, args)?;
        }
    }
    if kind == "worktree" {
        folder = f.root.join("linked");
        let linked = folder.to_str().ok_or_else(|| error("path"))?;
        run(&f.source, "checkout --quiet --detach")?;
        run(&f.source, &format!("worktree add --quiet {linked} work"))?;
    }
    write(&folder, &[("draft", "one"), ("kept", "edited")])?;
    write(&folder, &[("build/output", "built"), ("own.local", "mine")])?;
    send(&folder, &f.bundle, &f.destination)?;
    away(&f.destination)?;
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
        ("brought.local", "from away"),
    ];
    write(folder, &files)?;
    let run_it = fs::Permissions::from_mode(0o755);
    fs::set_permissions(folder.join("fresh/run"), run_it).map_err(error)?;
    symlink("kept", folder.join("link")).map_err(error)?;
    if folder.join(".git").exists() {
        run(folder, "add --all --force changed fresh brought.local link")?;
        run(folder, "commit --quiet -m Away")?;
        run(folder, "update-ref refs/remotes/origin/work HEAD")?;
        write(folder, &[("draft", "two"), ("changed", "newer")])?;
        run(folder, "add draft")?;
    }
    Ok(())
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
            if name.starts_with(".git/objects") || name.starts_with(".git/logs") {
                continue;
            }
            state.insert(name.into(), (found.mode(), bytes));
        }
    }
    if folder.join(".git").is_file() {
        let refs = run(folder, "for-each-ref")? + &run(folder, "status --porcelain --branch")?;
        state.insert("refs".into(), (0, refs.into_bytes()));
        let head = run(folder, "rev-parse HEAD")? + &run(folder, "ls-files --stage")?;
        state.insert("head".into(), (0, head.into_bytes()));
    }
    Ok(state)
}

impl Trip {
    fn vault(&self, name: &str) -> Result<PathBuf> {
        session::directory(&self.f.root, Path::new(name))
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
        let vault = self.vault(&format!("vault-{name}"))?;
        let outcome = land(&vault, &self.left(folder), &self.arriving())?;
        assert_eq!(landed(&vault)?, None);
        Ok(outcome.err().unwrap_or_default())
    }
}

fn lands_or_leaves_the_folder_as_it_was(kind: &str) -> Result<()> {
    let trip = trip(kind, worked)?;
    let folder = &trip.folder;
    let before = state(folder)?;
    let (left, arriving) = (trip.left(folder), trip.arriving());
    let vault = trip.vault("vault")?;
    let mut steps = 0_usize;
    let outcome = land_with(&vault, &left, &arriving, &mut || {
        steps += 1;
        Ok(())
    })?;
    assert_eq!(outcome, Ok(()));
    assert_eq!(landed(&vault)?.as_deref(), Some(folder.as_path()));
    let now = state(folder)?;
    let plain = kind == "plain";
    let changed = if plain { "new" } else { "newer" };
    for (name, text) in [
        ("changed", changed),
        ("was-file/now", "a folder"),
        ("was-folder", "now a file"),
        ("brought.local", "from away"),
    ] {
        assert_eq!(now[Path::new(name)].1, text.as_bytes(), "{name}");
    }
    assert!(!now.contains_key(Path::new("deep/down")));
    assert_eq!(now[Path::new("changed")].0, before[Path::new("changed")].0);
    let usual = fs::metadata(folder).map_err(error)?.mode();
    assert_eq!(now[Path::new("fresh/run")].0 & 0o777, usual & 0o777);
    for name in ["build/output", "own.local"] {
        assert_eq!(now[Path::new(name)], before[Path::new(name)]);
    }
    if !plain {
        for args in [
            "status --porcelain --branch",
            "log --format=%H",
            "for-each-ref refs/heads/work refs/remotes",
            "diff --cached",
        ] {
            assert_eq!(run(folder, args)?, run(&trip.prepared, args)?, "{args}");
        }
    }
    undo(&vault)?;
    assert_eq!(state(folder)?, before);
    assert_eq!(landed(&vault)?, None);

    let first = if plain { 0 } else { steps - 4 };
    for last in (first..steps).step_by(if plain { 1 } else { 3 }) {
        let crash = last % 2 == 0;
        let vault = trip.vault(&format!("vault-{last}"))?;
        let mut left_over = last;
        let mut step = || {
            if left_over == 0 && crash {
                resume_unwind(Box::new(()));
            }
            left_over = left_over.checked_sub(1).ok_or_else(|| error("stopped"))?;
            Ok(())
        };
        let attempt = AssertUnwindSafe(|| land_with(&vault, &left, &arriving, &mut step));
        let outcome = match catch_unwind(attempt) {
            Ok(outcome) => outcome?,
            Err(_) => land(&vault, &left, &arriving)?,
        };
        assert!(outcome.is_err_and(|it| it.contains("stopped")), "{last}");
        assert_eq!(state(folder)?, before, "{last}");
        assert_eq!(landed(&vault)?, None);
    }
    Ok(())
}

#[test]
fn a_returning_session_lands_in_its_folder_or_leaves_it_as_it_was() -> Result<()> {
    lands_or_leaves_the_folder_as_it_was("plain")
}

#[test]
fn a_returning_session_lands_in_its_linked_worktree_or_leaves_it_as_it_was() -> Result<()> {
    lands_or_leaves_the_folder_as_it_was("worktree")
}

#[test]
fn a_folder_that_is_not_as_the_session_left_it_stays_untouched() -> Result<()> {
    let trip = trip("repository", |folder| {
        run(folder, "checkout --quiet -b other")?;
        worked(folder)
    })?;
    let mine = "commit --quiet --allow-empty -m Mine";
    let (branch, back) = ("branch other", "reset --quiet --soft HEAD~");
    let open = "worktree add --quiet -b other ../linked";
    let since = "has changed since";
    let cases: [(&str, &str, &[&str], &str); 8] = [
        ("edit", "kept", &[], since),
        ("new", "new", &[], since),
        ("merge", ".git/MERGE_HEAD", &[], since),
        ("commit", "", &[mine], since),
        ("switch", "", &["checkout --quiet -b mine"], since),
        ("ignored", "brought.local", &[], "has its own brought.local"),
        ("ahead", "", &[mine, branch, back], "other commits on"),
        ("open", "", &[open], "has other open in another worktree"),
    ];
    for (name, file, commands, reason) in cases {
        let folder = trip.f.root.join(name);
        let copied = std::process::Command::new("/bin/cp")
            .args(["-R", "-p"])
            .args([&trip.folder, &folder])
            .status();
        assert!(copied.is_ok_and(|status| status.success()));
        if !file.is_empty() {
            write(&folder, &[(file, "mine")])?;
        }
        for command in commands {
            run(&folder, command)?;
        }
        let before = state(&folder)?;
        let found = trip.refused(&folder, name)?;
        assert!(found.contains(reason), "{name}: {found}");
        assert_eq!(state(&folder)?, before, "{name}");
    }
    let missing = trip.refused(&trip.f.root.join("missing"), "missing")?;
    assert_eq!(missing, "no longer exists");
    write(&trip.f.bundle, &[("session.json", "{}")])?;
    let damaged = trip.refused(&trip.folder, "damaged")?;
    assert!(damaged.contains("is damaged"), "{damaged}");
    fs::remove_dir_all(&trip.f.bundle).map_err(error)?;
    let gone = trip.refused(&trip.folder, "gone")?;
    assert!(gone.contains("is gone"), "{gone}");
    Ok(())
}

#[test]
fn work_done_before_a_move_is_called_off_is_kept() -> Result<()> {
    let trip = trip("plain", worked)?;
    let folder = &trip.folder;
    let mut before = state(folder)?;
    let vault = trip.vault("vault")?;
    assert_eq!(land(&vault, &trip.left(folder), &trip.arriving())?, Ok(()));
    fs::remove_file(folder.join("was-folder")).map_err(error)?;
    let names = ["changed", "fresh/run", "was-file/more", "was-folder"];
    write(folder, &names.map(|name| (name, "worked on")))?;
    undo(&vault)?;
    for name in ["changed", "was-file/more", "was-folder"] {
        let kept = fs::read(vault.join("after").join(name)).map_err(error)?;
        assert_eq!(kept, b"worked on", "{name}");
    }
    let now = state(folder)?;
    for name in ["fresh", "fresh/run"] {
        before.insert(name.into(), now[Path::new(name)].clone());
    }
    assert_eq!(now, before);
    let late = land(&vault, &trip.left(folder), &trip.arriving());
    assert!(late.is_err_and(|failure| failure.message.contains("called off")));
    Ok(())
}
