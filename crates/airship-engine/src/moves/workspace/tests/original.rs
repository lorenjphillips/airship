use super::super::original::{self, Arriving, Left, land, land_with, landed, recover};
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

fn undo(vault: &Path) -> Result<()> {
    original::undo(vault, &|_| Ok(false))
}

fn run(folder: &Path, args: &str) -> Result<String> {
    let args: Vec<_> = args.split(' ').collect();
    String::from_utf8(git(folder, &words(&args))?).map_err(error)
}

fn copy(from: &Path, to: &Path) {
    let copied = std::process::Command::new("/bin/cp")
        .args(["-R", "-p"])
        .args([from, to])
        .status();
    assert!(copied.is_ok_and(|status| status.success()));
}

fn at_once(count: usize, case: impl Fn(usize) -> Result<()> + Sync) -> Result<()> {
    let case = &case;
    std::thread::scope(|scope| {
        let some = |first: usize| move || (first..count).step_by(8).try_for_each(case);
        let threads: Vec<_> = (0..8).map(|first| scope.spawn(some(first))).collect();
        let mut ended = threads.into_iter().map(|thread| thread.join());
        ended.try_for_each(|end| end.unwrap_or_else(|panic| resume_unwind(panic)))
    })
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

fn trip(kind: &str) -> Result<Trip> {
    let f = Fixture::new()?;
    let mut folder = f.source.clone();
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
    if kind != "plain" {
        write(&folder, &[(".gitignore", "build/\n*.local\n")])?;
        f.init()?;
        f.commit()?;
        for args in [
            "branch keep",
            "remote add origin https://example.invalid/team/project.git",
            "update-ref refs/remotes/origin/work HEAD",
            "symbolic-ref refs/remotes/origin/other refs/heads/keep",
            "config branch.work.remote origin",
            "config branch.work.merge refs/heads/work",
        ] {
            run(&folder, args)?;
        }
    }
    if kind == "worktree" {
        folder = f.root.join("linked");
        run(&f.source, "checkout --quiet --detach")?;
        run(&f.source, "worktree add --quiet ../linked work")?;
    }
    if kind != "plain" {
        write(&folder, &[("draft", "one"), ("kept", "edited")])?;
        write(&folder, &[("build/output", "built"), ("own.local", "mine")])?;
    }
    send(&folder, &f.bundle, &f.destination)?;
    if kind == "repository" {
        for args in [
            "checkout --quiet -b other",
            "config branch.other.remote origin",
            "config branch.other.merge refs/heads/other",
        ] {
            run(&f.destination, args)?;
        }
    }
    worked(&f.destination)?;
    if kind != "plain" {
        committed(&f.destination)?;
    }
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

fn committed(folder: &Path) -> Result<()> {
    write(folder, &[("brought.local", "from away")])?;
    let branch = run(folder, "symbolic-ref --short HEAD")?;
    for args in [
        "add --all --force changed fresh brought.local link",
        "commit --quiet -m Away",
        &format!("update-ref refs/remotes/origin/{} HEAD", branch.trim()),
    ] {
        run(folder, args)?;
    }
    write(folder, &[("draft", "two"), ("changed", "newer")])?;
    run(folder, "add draft").map(|_| ())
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
            if !name.starts_with(".git") {
                state.insert(name.into(), (found.mode(), bytes));
            }
        }
    }
    if let Ok(git) = super::super::git::directory(folder) {
        let head = fs::read(git.join("HEAD")).map_err(error)?;
        state.insert(".git/HEAD".into(), (0, head));
        for name in ["HEAD.lock", "index.lock"] {
            let locked = fs::read(git.join(name)).unwrap_or_default();
            state.insert(Path::new(".git").join(name), (0, locked));
        }
        for args in [
            "for-each-ref",
            "ls-files --stage",
            "config --local --list",
            "status --porcelain --branch",
        ] {
            state.insert(args.into(), (0, run(folder, args)?.into_bytes()));
        }
    }
    Ok(state)
}

fn keeps_ignored_files(folder: &Path) {
    for (name, text) in [("build/output", "built"), ("own.local", "mine")] {
        assert_eq!(
            fs::read_to_string(folder.join(name)).ok().as_deref(),
            Some(text)
        );
    }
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

    fn stopped(&self, folder: &Path, vault: &Path, fail: usize, crash: usize) -> Result<usize> {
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
        let (left, arriving) = (self.left(folder), self.arriving());
        let attempt = AssertUnwindSafe(|| land_with(vault, &left, &arriving, &mut step));
        let outcome = catch_unwind(attempt).ok().transpose()?;
        let failed = outcome.map(|outcome| outcome.is_err());
        assert_eq!(failed, (steps != crash).then_some(fail > 0));
        Ok(steps)
    }

    fn agrees(&self, folder: &Path, questions: &[&str]) -> Result<()> {
        for args in questions {
            assert_eq!(run(folder, args)?, run(&self.prepared, args)?, "{args}");
        }
        Ok(())
    }
}

#[test]
fn a_returning_session_lands_in_its_folder_or_leaves_it_as_it_was() -> Result<()> {
    let trip = trip("plain")?;
    let folder = &trip.folder;
    let before = state(folder)?;
    let vault = trip.vault("whole")?;
    let steps = trip.stopped(folder, &vault, 0, usize::MAX)?;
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
    let used = original::undo(&vault, &|path| Ok(path == folder)).err();
    assert!(used.is_some_and(|it| it.message.contains("used by another session")));
    assert_eq!(state(folder)?, now);
    let aside = trip.f.root.join("aside");
    fs::rename(folder, &aside).map_err(error)?;
    copy(&aside, folder);
    let other = landed(&vault).err();
    assert!(other.is_some_and(|it| it.message.contains("replaced by another folder")));
    assert!(undo(&vault).is_err());
    assert_eq!(state(folder)?, now);
    fs::remove_dir_all(folder).map_err(error)?;
    fs::rename(&aside, folder).map_err(error)?;
    undo(&vault)?;
    assert_eq!(state(folder)?, before);
    assert_eq!(landed(&vault)?, None);

    let vault = trip.vault("failed")?;
    let all = trip.stopped(folder, &vault, steps, usize::MAX)?;
    assert_eq!(state(folder)?, before);
    assert!(all > steps + 10);
    for at in 1..=all {
        let vault = trip.vault(&at.to_string())?;
        trip.stopped(folder, &vault, steps, at)?;
        if at % 2 == 0 {
            recover(&vault)?;
            assert_eq!(state(folder)?, before, "{at}");
        }
        let replayed = land(&vault, &trip.left(folder), &trip.arriving())?;
        assert!(replayed.is_err_and(|it| it.contains("stopped")), "{at}");
        assert_eq!(state(folder)?, before, "{at}");
    }
    Ok(())
}

#[test]
fn a_returning_session_lands_on_its_branch_or_leaves_the_repository_as_it_was() -> Result<()> {
    let trip = trip("repository")?;
    let before = state(&trip.folder)?;
    let project = |name: &str| {
        let folder = trip.f.root.join(format!("project-{name}"));
        copy(&trip.folder, &folder);
        Ok((folder, trip.vault(name)?))
    };
    let (folder, vault) = project("whole")?;
    let steps = trip.stopped(&folder, &vault, 0, usize::MAX)?;
    trip.agrees(
        &folder,
        &[
            "symbolic-ref HEAD",
            "log --format=%H",
            "status --porcelain",
            "diff --cached",
            "config --get-regexp branch.other",
        ],
    )?;
    keeps_ignored_files(&folder);
    let keep = "for-each-ref refs/heads/keep refs/heads/work";
    assert_eq!(run(&folder, keep)?, run(&trip.folder, keep)?);
    undo(&vault)?;
    assert_eq!(state(&folder)?, before);

    let (folder, vault) = project("failed")?;
    let all = trip.stopped(&folder, &vault, steps, usize::MAX)?;
    assert_eq!(state(&folder)?, before);
    let (folder, vault) = project("raced")?;
    let mut raced = false;
    let mut step = || {
        if !std::mem::replace(&mut raced, true) {
            run(&folder, "branch other keep")?;
        }
        Ok(())
    };
    let outcome = land_with(&vault, &trip.left(&folder), &trip.arriving(), &mut step)?;
    assert!(outcome.is_err());
    run(&folder, "branch --quiet -D other")?;
    assert_eq!(state(&folder)?, before);

    let (folder, vault) = project("opened")?;
    trip.stopped(&folder, &vault, steps, all - 3)?;
    let opened = trip.f.root.join("opened-elsewhere");
    run(&folder, "worktree add --quiet ../opened-elsewhere other")?;
    assert!(land(&vault, &trip.left(&folder), &trip.arriving())?.is_err());
    trip.agrees(&opened, &["rev-parse HEAD", "symbolic-ref HEAD"])?;
    run(&folder, "worktree remove --force ../opened-elsewhere")?;
    run(&folder, "branch --quiet -D other")?;
    assert_eq!(state(&folder)?, before);

    let ends = (steps - 4..=steps).chain(all - 5..=all);
    let points: Vec<_> = (1..=3).chain(ends).collect();
    at_once(points.len(), |index| {
        let at = points[index];
        let (folder, vault) = project(&at.to_string())?;
        trip.stopped(&folder, &vault, steps, at)?;
        let replayed = land(&vault, &trip.left(&folder), &trip.arriving())?;
        assert!(replayed.is_err_and(|it| it.contains("stopped")), "{at}");
        assert_eq!(state(&folder)?, before, "{at}");
        Ok(())
    })
}

#[test]
fn a_linked_worktree_is_only_put_back_while_nobody_else_worked_in_it() -> Result<()> {
    let trip = trip("worktree")?;
    let folder = &trip.folder;
    let before = state(folder)?;
    let vault = trip.vault("linked")?;
    trip.stopped(folder, &vault, 0, usize::MAX)?;
    keeps_ignored_files(folder);
    let refs = "for-each-ref refs/heads/work refs/remotes/origin/work";
    trip.agrees(
        folder,
        &["status --porcelain --branch", "diff --cached", refs],
    )?;
    let refuses = |reason: &str| -> Result<()> {
        let now = state(folder)?;
        let refused = undo(&vault).err().map(|failure| failure.message);
        assert!(refused.is_some_and(|it| it.contains(reason)), "{reason}");
        assert_eq!(state(folder)?, now, "{reason}");
        Ok(())
    };
    for (reason, meanwhile, back) in [
        (
            "other commits on work",
            "commit --quiet --allow-empty -m Later",
            "reset --quiet --soft HEAD~",
        ),
        (
            "another branch",
            "checkout --quiet --detach",
            "checkout --quiet work",
        ),
        ("staged changes", "add changed", "reset --quiet -- changed"),
    ] {
        run(folder, meanwhile)?;
        refuses(reason)?;
        run(folder, back)?;
    }
    let git = super::super::git::directory(folder)?;
    for name in ["index", "HEAD"] {
        let theirs = git.join(format!("{name}.lock"));
        fs::copy(git.join(name), &theirs).map_err(error)?;
        refuses("another Git command")?;
        fs::remove_file(theirs).map_err(error)?;
    }
    let (stopped, renamed) = (trip.vault("renamed")?, trip.f.root.join("renamed"));
    let remote = "refs/remotes/origin/work";
    let first = run(&trip.f.source, "rev-parse HEAD")?;
    run(folder, &format!("symbolic-ref {remote} refs/heads/work"))?;
    undo(&vault)?;
    let theirs = run(folder, &format!("symbolic-ref {remote}"))?;
    assert_eq!(theirs.trim(), "refs/heads/work");
    run(
        folder,
        &format!("update-ref --no-deref {remote} {}", first.trim()),
    )?;
    assert_eq!(state(folder)?, before);

    trip.stopped(folder, &stopped, 0, 4)?;
    assert!(git.join("index.lock").exists() && git.join("HEAD.lock").exists());
    fs::rename(folder, &renamed).map_err(error)?;
    let lost = land(&stopped, &trip.left(folder), &trip.arriving()).err();
    assert!(lost.is_some_and(|it| it.message.contains("could not be put back")));
    assert!(!git.join("index.lock").exists() && !git.join("HEAD.lock").exists());
    fs::rename(&renamed, folder).map_err(error)?;
    assert!(land(&stopped, &trip.left(folder), &trip.arriving())?.is_err());
    assert_eq!(state(folder)?, before);
    Ok(())
}

#[test]
fn a_repository_the_session_cannot_return_to_stays_untouched() -> Result<()> {
    let trip = trip("repository")?;
    let mine = "commit --quiet --allow-empty -m Mine";
    let ahead = ["branch other", "reset --quiet --soft HEAD~"];
    let since = "has changed since";
    let cases: [(&str, &str, &[&str], &str); 7] = [
        ("merge", ".git/MERGE_HEAD", &[], since),
        ("commit", "", &[mine], since),
        ("switch", "", &["checkout --quiet -b mine"], since),
        ("ignored", "brought.local", &[], "has its own brought.local"),
        (
            "ahead",
            "",
            &[mine, ahead[0], ahead[1]],
            "other commits on other",
        ),
        (
            "open",
            "",
            &["worktree add --quiet -b other ../open-other"],
            "open in another",
        ),
        (
            "link",
            "",
            &["symbolic-ref refs/heads/other refs/heads/keep"],
            "a link to another",
        ),
    ];
    at_once(cases.len(), |index| {
        let (name, file, commands, reason) = cases[index];
        let folder = trip.f.root.join(name);
        copy(&trip.folder, &folder);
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
        Ok(())
    })
}

#[test]
fn a_folder_that_is_not_as_the_session_left_it_stays_untouched() -> Result<()> {
    let trip = trip("plain")?;
    let since = "has changed since";
    for (name, file, reason) in [
        ("edit", "kept", since),
        ("new", "new", since),
        ("project", ".git/HEAD", since),
        ("same", ".DS_Store", ""),
    ] {
        let folder = trip.f.root.join(name);
        copy(&trip.folder, &folder);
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
    let trip = trip("plain")?;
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
    let trip = trip("plain")?;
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
