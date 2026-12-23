use super::*;

const POINTERS: &[(&str, &str)] = &[
    ("filter.lfs.clean", "tr -d '!' | tr a-z A-Z"),
    ("filter.lfs.smudge", "tr A-Z a-z; printf '!!'"),
];

const PRIVATE: &str = "*.txt text eol=crlf\n# only here\n";

struct Case {
    rules: &'static str,
    settings: &'static [(&'static str, &'static str)],
    elsewhere: bool,
    stored: &'static [u8],
    working: &'static [u8],
}

fn configure(workspace: &Path, settings: &[(&str, &str)]) -> Result<()> {
    for (key, value) in settings {
        git(workspace, &words(&["config", key, value]))?;
    }
    Ok(())
}

fn status(workspace: &Path) -> Result<Vec<Vec<u8>>> {
    [
        &["status", "--porcelain=v1", "-z", "--untracked-files=all"] as &[&str],
        &["diff", "--cached", "--binary", "--full-index", "HEAD"],
        &["diff", "--binary", "--full-index"],
        &["ls-files", "--stage", "-z"],
    ]
    .into_iter()
    .map(|args| git(workspace, &words(args)))
    .collect()
}

#[test]
fn converted_files_land_with_the_same_bytes_and_the_same_status() -> Result<()> {
    let cases = [
        Case {
            rules: "* text=auto eol=lf\n",
            settings: &[],
            elsewhere: false,
            stored: b"one\ntwo\n",
            working: b"one\ntwo\n",
        },
        Case {
            rules: "*.txt text eol=crlf\n",
            settings: &[],
            elsewhere: false,
            stored: b"one\ntwo\n",
            working: b"one\r\ntwo\r\n",
        },
        Case {
            rules: "*.txt crlf\n",
            settings: &[("core.eol", "crlf")],
            elsewhere: false,
            stored: b"one\ntwo\n",
            working: b"one\r\ntwo\r\n",
        },
        Case {
            rules: "",
            settings: &[("core.autocrlf", "TRUE")],
            elsewhere: false,
            stored: b"one\ntwo\n",
            working: b"one\r\ntwo\r\n",
        },
        Case {
            rules: PRIVATE,
            settings: &[],
            elsewhere: false,
            stored: b"one\ntwo\n",
            working: b"one\r\ntwo\r\n",
        },
        Case {
            rules: "*.txt ident\n",
            settings: &[],
            elsewhere: false,
            stored: b"$Id$\n",
            working: b"$Id: 055c8729cdcc372500a08db659c045e16c4409fb $\n",
        },
        Case {
            rules: "*.txt text working-tree-encoding=UTF-16LE\n",
            settings: &[],
            elsewhere: false,
            stored: b"ab\n",
            working: b"a\0b\0\n\0",
        },
        Case {
            rules: "*.txt filter=lfs -text\n",
            settings: POINTERS,
            elsewhere: false,
            stored: b"POINTER\n",
            working: b"pointer\n!!",
        },
        Case {
            rules: "*.txt filter=lfs -text\n",
            settings: POINTERS,
            elsewhere: true,
            stored: b"POINTER\n",
            working: b"pointer\n!!",
        },
    ];
    std::thread::scope(|scope| {
        let groups: Vec<_> = cases
            .chunks(3)
            .map(|group| scope.spawn(|| group.iter().try_for_each(lands_unchanged)))
            .collect();
        groups.into_iter().try_for_each(|group| {
            group
                .join()
                .map_err(|_| error("a conversion case failed"))?
        })
    })
}

fn lands_unchanged(case: &Case) -> Result<()> {
    let f = Fixture::new()?;
    f.init()?;
    configure(&f.source, case.settings)?;
    if case.rules == PRIVATE {
        f.put(".git/info/attributes", case.rules.as_bytes())?;
    } else {
        f.put(".gitattributes", case.rules.as_bytes())?;
    }
    let names = ["clean.txt", "folder/staged.txt", "unstaged.txt", "both.txt"];
    for name in names {
        f.put(name, case.working)?;
    }
    f.commit()?;
    for name in names {
        assert_eq!(
            git(
                &f.source,
                &words(&["cat-file", "blob", &format!("HEAD:{name}")])
            )?,
            case.stored,
            "{}",
            case.rules
        );
        fs::remove_file(f.source.join(name)).map_err(error)?;
    }
    git(&f.source, &words(&["checkout", "--quiet", "--", "."]))?;
    assert_eq!(
        fs::read(f.source.join("clean.txt")).map_err(error)?,
        case.working,
        "{}",
        case.rules
    );
    let edited = [case.working, case.working].concat();
    for name in ["folder/staged.txt", "both.txt"] {
        f.put(name, &edited)?;
        fs::File::options()
            .write(true)
            .open(f.source.join(name))
            .and_then(|file| {
                file.set_modified(std::time::SystemTime::now() - Duration::from_secs(60))
            })
            .map_err(error)?;
    }
    git(&f.source, &words(&["add", "folder/staged.txt", "both.txt"]))?;
    f.put("both.txt", case.working)?;
    f.put("unstaged.txt", &edited)?;
    let expected = status(&f.source)?;

    if case.elsewhere {
        git(
            &f.source,
            &words(&["config", "--remove-section", "filter.lfs"]),
        )?;
    }
    let manifest = f.land()?;
    for workspace in [&f.source, &f.destination] {
        if case.settings == POINTERS {
            configure(workspace, POINTERS)?;
        }
    }
    for name in names {
        assert_eq!(
            fs::read(f.destination.join(name)).map_err(error)?,
            fs::read(f.source.join(name)).map_err(error)?,
            "{name} {}",
            case.rules
        );
    }
    let private = f.destination.join(".git/info/attributes");
    assert_eq!(private.exists(), case.rules == PRIVATE);
    assert_eq!(
        manifest
            .entries
            .iter()
            .any(|entry| entry.path == Path::new("clean.txt")),
        case.stored != case.working
    );
    assert_eq!(status(&f.destination)?, expected, "{}", case.rules);
    assert_eq!(status(&f.source)?, expected, "{}", case.rules);
    Ok(())
}

#[test]
fn a_file_changed_by_an_unknown_filter_refuses_before_anything_is_copied() -> Result<()> {
    for (active, untracked) in [(true, false), (false, false), (false, true)] {
        let f = Fixture::new()?;
        f.init()?;
        if active {
            configure(&f.source, &[("filter.sealed.clean", "tr a-z A-Z")])?;
        }
        f.put(".gitattributes", b"private* filter=sealed\n")?;
        f.put("private", b"words\n")?;
        f.commit()?;
        if untracked {
            f.put("private.new", b"words\n")?;
        }
        let refused = active || untracked;
        let checks = super::super::super::options::workspace_checks(&f.source, &f.root);
        assert_eq!(
            checks
                .iter()
                .any(|check| check["id"] == "ws.carry_size" && check["level"] == "fail"),
            refused
        );
        let landed = snapshot(&f.source, &f.bundle);
        assert_eq!(landed.is_err(), refused);
        if let Err(failure) = landed {
            assert!(failure.message.contains("sealed"));
            assert!(fs::read_dir(&f.bundle).map_err(error)?.next().is_none());
        }
    }
    Ok(())
}
