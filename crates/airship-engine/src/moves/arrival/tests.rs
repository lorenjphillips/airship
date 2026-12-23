use super::*;
use crate::{moves::session::SessionBlob, runtimes::ReadAdapter};

const ID: &str = "0197c0de-0000-7000-8000-000000000001";
const FIRST: &[u8] = b"{\"turn\":1}\n";
const SECOND: &[u8] = b"{\"turn\":1}\n{\"turn\":2}\n";
const THIRD: &[u8] = b"{\"turn\":1}\n{\"turn\":2}\n{\"turn\":3}\n";

struct Fixture {
    root: PathBuf,
}

impl Fixture {
    fn new() -> Result<Self> {
        let root = std::env::temp_dir()
            .canonicalize()
            .map_err(error)?
            .join(format!(
                "airship-arrival-{}",
                crate::operations::random_hex(8).map_err(error)?
            ));
        for name in ["source", "home", "vault", "bundle"] {
            fs::create_dir_all(root.join(name)).map_err(error)?;
        }
        Ok(Self { root })
    }

    fn at(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    fn put(&self, name: &str, bytes: &[u8]) -> Result<()> {
        let path = self.at(name);
        fs::create_dir_all(path.parent().ok_or_else(|| error("parent"))?).map_err(error)?;
        fs::write(path, bytes).map_err(error)
    }

    fn files(&self, name: &str) -> Result<Vec<(PathBuf, Vec<u8>)>> {
        let root = self.at(name);
        let mut pending = vec![root.clone()];
        let mut files = Vec::new();
        while let Some(folder) = pending.pop() {
            for entry in fs::read_dir(folder).map_err(error)? {
                let path = entry.map_err(error)?.path();
                if path.is_dir() {
                    pending.push(path);
                } else {
                    let bytes = fs::read(&path).map_err(error)?;
                    files.push((path.strip_prefix(&root).map_err(error)?.into(), bytes));
                }
            }
        }
        files.sort();
        Ok(files)
    }

    fn place(&self, files: &[(&str, Option<&[u8]>)]) -> Result<()> {
        let arriving: Vec<_> = files
            .iter()
            .map(|(path, bytes)| Arriving {
                path: path.into(),
                content: bytes.map(Content::of),
            })
            .collect();
        super::place(&self.at("vault"), &self.at("home"), &arriving, |index| {
            Ok(files[index].1.unwrap_or_default().to_vec())
        })
    }

    fn conversation(&self, codex: bool) -> Result<Conversation<'_>> {
        let key = crate::runtimes::claude::session::project_key(&self.root)
            .ok_or_else(|| error("project"))?;
        let (from, to, log) = if codex {
            (
                "sessions/2026".into(),
                "sessions/2026".into(),
                format!("rollout-{ID}.jsonl"),
            )
        } else {
            (
                "projects/elsewhere".to_owned(),
                format!("projects/{key}"),
                format!("{ID}.jsonl"),
            )
        };
        Ok(Conversation {
            fixture: self,
            codex,
            source: [format!("{from}/{log}"), format!("{from}/{ID}/side")],
            landed: [format!("home/{to}/{log}"), format!("home/{to}/{ID}/side")],
        })
    }
}

struct Conversation<'a> {
    fixture: &'a Fixture,
    codex: bool,
    source: [String; 2],
    landed: [String; 2],
}

impl Conversation<'_> {
    fn name(&self) -> Result<String> {
        let row = latest(
            &self.fixture.at("home"),
            Path::new("session_index.jsonl"),
            ID,
        )?;
        let row: Value = serde_json::from_str(&row.unwrap_or_default()).map_err(error)?;
        Ok(row["thread_name"].as_str().unwrap_or_default().into())
    }

    fn arrive(&self, vault: &str, contents: [&[u8]; 2], same_host: bool) -> Result<()> {
        let root = &self.fixture.root;
        let _ = fs::remove_dir_all(root.join("bundle/session"));
        fs::create_dir_all(root.join(vault)).map_err(error)?;
        let mut files = Vec::new();
        for (path, bytes) in self.source.iter().zip(contents) {
            self.fixture.put(&format!("bundle/session/{path}"), bytes)?;
            files.push(session::SessionFile {
                path: path.into(),
                sha256: Content::of(bytes).sha256,
                bytes: bytes.len() as u64,
            });
        }
        files.reverse();
        let (runtime, adapter) = if self.codex {
            ("codex", ReadAdapter::Codex)
        } else {
            ("claude", ReadAdapter::Claude)
        };
        let blob = SessionBlob {
            runtime: runtime.into(),
            id: Some(ID.into()),
            files,
            index_line: self
                .codex
                .then(|| format!(r#"{{"id":"{ID}","thread_name":"after"}}"#)),
        };
        let place = Place {
            config: &root.join("home"),
            cwd: root,
            same_host,
        };
        adapter.import_session(&blob, &root.join("bundle"), &place, &root.join(vault))?;
        adapter.verify_session_files(&blob, place.config, place.cwd)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn an_undone_arrival_leaves_every_file_as_it_was_and_keeps_later_writes() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.put("home/kept/older", b"one\n")?;
    fixture.put("home/same", b"same\n")?;
    fixture.put("home/stale", b"stale\n")?;
    fixture.put("home/unrelated", b"untouched\n")?;
    let before = fixture.files("home")?;
    let arriving: &[(&str, Option<&[u8]>)] = &[
        ("kept/older", Some(b"one\ntwo\n")),
        ("same", Some(b"same\n")),
        ("stale", None),
        ("absent", None),
        ("new/deep/log", Some(b"fresh\n")),
    ];
    fixture.place(arriving)?;
    let placed = fixture.files("home")?;
    fixture.place(arriving)?;
    assert_eq!(fixture.files("home")?, placed);
    assert_eq!(
        placed
            .iter()
            .map(|(path, bytes)| (path.to_string_lossy(), bytes.as_slice()))
            .collect::<Vec<_>>(),
        [
            ("kept/older".into(), b"one\ntwo\n" as &[u8]),
            ("new/deep/log".into(), b"fresh\n"),
            ("same".into(), b"same\n"),
            ("unrelated".into(), b"untouched\n"),
        ]
    );

    for name in ["home/kept/older", "home/same", "home/new/deep/log"] {
        OpenOptions::new()
            .append(true)
            .open(fixture.at(name))
            .and_then(|mut file| file.write_all(b"later\n"))
            .map_err(error)?;
    }
    undo(&fixture.at("vault"), true)?;
    assert_eq!(fixture.files("home")?, before);
    assert!(!fixture.at("home/new").exists());
    assert_eq!(
        fixture.files("vault/after")?,
        [
            ("kept/older".into(), b"one\ntwo\nlater\n".to_vec()),
            ("new/deep/log".into(), b"fresh\nlater\n".to_vec()),
            ("same".into(), b"same\nlater\n".to_vec()),
        ]
    );

    fixture.put("home/kept/older", b"one\nafterwards\n")?;
    undo(&fixture.at("vault"), true)?;
    assert!(fixture.place(arriving).is_err());
    assert_eq!(
        fs::read(fixture.at("home/kept/older")).map_err(error)?,
        b"one\nafterwards\n"
    );
    Ok(())
}

#[test]
fn an_interrupted_arrival_finishes_or_unwinds_from_any_point() -> Result<()> {
    let arriving: &[(&str, Option<&[u8]>)] = &[
        ("first", Some(b"one\ntwo\n")),
        ("second", Some(b"same\n")),
        ("third", Some(b"new\n")),
        ("fourth", None),
    ];
    for (stop, finish) in [
        (0, false),
        (0, true),
        (1, false),
        (1, true),
        (2, false),
        (2, true),
    ] {
        let fixture = Fixture::new()?;
        fixture.put("home/first", b"one\n")?;
        fixture.put("home/second", b"same\n")?;
        fixture.put("home/fourth", b"old\n")?;
        let before = fixture.files("home")?;
        let contents: Vec<_> = arriving
            .iter()
            .map(|(path, bytes)| Arriving {
                path: path.into(),
                content: bytes.map(Content::of),
            })
            .collect();
        let vault = fixture.at("vault");
        assert!(
            super::place(&vault, &fixture.at("home"), &contents, |index| {
                if index == stop {
                    return Err(error("stopped"));
                }
                Ok(arriving[index].1.unwrap_or_default().to_vec())
            })
            .is_err()
        );
        if finish {
            fixture.place(arriving)?;
        }
        undo(&vault, stop % 2 == 0)?;
        assert_eq!(fixture.files("home")?, before);
    }
    Ok(())
}

#[test]
fn an_expired_arrival_leaves_files_alone_that_are_no_longer_its_own() -> Result<()> {
    let arriving = [
        Arriving {
            path: "log".into(),
            content: Some(Content::of(SECOND)),
        },
        Arriving {
            path: "side".into(),
            content: Some(Content::of(b"side\n")),
        },
    ];
    let contents = [SECOND, b"side\n"];
    for later in ["nothing", "written", "arrived", "removed"] {
        let fixture = Fixture::new()?;
        fs::create_dir(fixture.at("second")).map_err(error)?;
        fixture.put("home/log", FIRST)?;
        let before = fixture.files("home")?;
        let arrive = |vault: &str| {
            super::place(
                &fixture.at(vault),
                &fixture.at("home"),
                &arriving,
                |index| Ok(contents[index].to_vec()),
            )
        };
        arrive("vault")?;
        match later {
            "written" => {
                fixture.put("home/log", THIRD)?;
                fixture.put("home/side", b"by hand\n")?;
            }
            "arrived" => arrive("second")?,
            "removed" => {
                fs::remove_file(fixture.at("home/log")).map_err(error)?;
                fs::remove_file(fixture.at("home/side")).map_err(error)?;
            }
            _ => {}
        }
        let expected = if later == "nothing" {
            before
        } else {
            fixture.files("home")?
        };
        undo(&fixture.at("vault"), false)?;
        assert_eq!(fixture.files("home")?, expected, "{later}");
        assert!(arrive("vault").is_err());
        if later == "arrived" {
            undo(&fixture.at("second"), true)?;
            assert_eq!(fs::read(fixture.at("home/log")).map_err(error)?, SECOND);
        }
    }
    Ok(())
}

#[test]
fn a_file_that_cannot_be_put_back_does_not_hold_up_the_others() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.put("home/first", b"one\n")?;
    fixture.put("home/second", b"two\n")?;
    let before = fixture.files("home")?;
    let arriving: &[(&str, Option<&[u8]>)] = &[
        ("first", Some(b"one\nmore\n")),
        ("second", Some(b"two\nmore\n")),
    ];
    fixture.place(arriving)?;
    let first = fixture.at("home/first");
    fs::remove_file(&first).map_err(error)?;
    fs::create_dir(&first).map_err(error)?;
    assert!(undo(&fixture.at("vault"), true).is_err());
    assert_eq!(
        fs::read(fixture.at("home/second")).map_err(error)?,
        b"two\n"
    );
    fs::remove_dir(&first).map_err(error)?;
    assert!(fixture.place(arriving).is_err());
    undo(&fixture.at("vault"), true)?;
    assert_eq!(fixture.files("home")?, before);
    Ok(())
}

#[test]
fn a_session_that_arrives_after_its_move_was_called_off_changes_nothing() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.put("home/log", b"one\n")?;
    undo(&fixture.at("vault"), true)?;
    assert!(fixture.place(&[("log", Some(b"one\ntwo\n"))]).is_err());
    assert_eq!(fs::read(fixture.at("home/log")).map_err(error)?, b"one\n");
    Ok(())
}

#[test]
fn a_file_that_changes_during_the_arrival_is_not_replaced() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.put("home/log", b"one\n")?;
    let arriving = [Arriving {
        path: "log".into(),
        content: Some(Content::of(b"one\ntwo\n")),
    }];
    let (vault, home) = (fixture.at("vault"), fixture.at("home"));
    assert!(super::place(&vault, &home, &arriving, |_| Err(error("stopped"))).is_err());
    fixture.put("home/log", b"one\nelsewhere\n")?;
    assert!(fixture.place(&[("log", Some(b"one\ntwo\n"))]).is_err());
    assert_eq!(
        fs::read(home.join("log")).map_err(error)?,
        b"one\nelsewhere\n"
    );
    Ok(())
}

#[test]
fn a_conversation_returns_only_where_it_continues_the_older_copy() -> Result<()> {
    for codex in [false, true] {
        for (earlier, returns) in [
            (FIRST, true),
            (SECOND, true),
            (THIRD, false),
            (b"{\"turn\":1}\n{\"else\":2}\n", false),
        ] {
            let fixture = Fixture::new()?;
            let conversation = fixture.conversation(codex)?;
            fixture.put(&conversation.landed[0], earlier)?;
            fixture.put(&conversation.landed[1], b"older side\n")?;
            let before = fixture.files("home")?;
            let arrived = conversation.arrive("vault", [SECOND, b"side\n"], false);
            assert_eq!(arrived.is_ok(), returns, "codex {codex}: {arrived:?}");
            if !returns {
                assert_eq!(fixture.files("home")?, before);
                assert!(!fixture.at("vault/before").exists());
                continue;
            }
            for (name, expected) in conversation.landed.iter().zip([SECOND, b"side\n"]) {
                assert_eq!(fs::read(fixture.at(name)).map_err(error)?, expected);
            }
        }
    }
    Ok(())
}

#[test]
fn a_move_can_be_retried_after_the_runtime_wrote_to_a_failed_one() -> Result<()> {
    for codex in [false, true] {
        let fixture = Fixture::new()?;
        let conversation = fixture.conversation(codex)?;
        fixture.put(&conversation.landed[0], FIRST)?;
        let earlier = format!("{{\"id\":\"{ID}\",\"thread_name\":\"before\"}}\n");
        fixture.put("home/session_index.jsonl", earlier.as_bytes())?;
        conversation.arrive("vault", [SECOND, b"side\n"], false)?;
        assert_eq!(conversation.name()?, if codex { "after" } else { "before" });
        let reopened = [SECOND, b"{\"reopened\":true}\n"].concat();
        fixture.put(&conversation.landed[0], &reopened)?;
        undo(&fixture.at("vault"), true)?;
        assert_eq!(
            fs::read(fixture.at(&conversation.landed[0])).map_err(error)?,
            FIRST
        );
        assert_eq!(conversation.name()?, "before");
        if codex {
            let index =
                fs::read_to_string(fixture.at("home/session_index.jsonl")).map_err(error)?;
            assert!(index.ends_with(&earlier));
        }
        conversation.arrive("second", [THIRD, b"side\n"], false)?;
        conversation.arrive("second", [THIRD, b"side\n"], false)?;
        assert_eq!(
            fs::read(fixture.at(&conversation.landed[0])).map_err(error)?,
            THIRD
        );
        assert_eq!(conversation.name()?, if codex { "after" } else { "before" });
    }
    Ok(())
}

#[test]
fn a_late_undo_keeps_a_newer_arrival_and_its_name() -> Result<()> {
    let fixture = Fixture::new()?;
    let conversation = fixture.conversation(true)?;
    fixture.put(&conversation.landed[0], FIRST)?;
    let earlier = format!("{{\"id\":\"{ID}\",\"thread_name\":\"before\"}}\n");
    fixture.put("home/session_index.jsonl", earlier.as_bytes())?;
    for vault in ["vault", "second"] {
        conversation.arrive(vault, [SECOND, b"side\n"], false)?;
    }
    let landed = fixture.files("home")?;
    undo(&fixture.at("vault"), false)?;
    assert_eq!(fixture.files("home")?, landed);
    assert_eq!(conversation.name()?, "after");
    Ok(())
}

#[test]
fn a_conversation_that_is_open_linked_or_already_here_is_left_alone() -> Result<()> {
    for codex in [false, true] {
        let fixture = Fixture::new()?;
        let conversation = fixture.conversation(codex)?;
        let landed = fixture.at(&conversation.landed[0]);
        fixture.put(&conversation.landed[0], FIRST)?;
        let writer = OpenOptions::new()
            .append(true)
            .open(&landed)
            .map_err(error)?;
        assert!(
            conversation
                .arrive("vault", [SECOND, b"side\n"], false)
                .is_err()
        );
        assert_eq!(fs::read(&landed).map_err(error)?, FIRST);
        drop(writer);

        fixture.put("elsewhere", FIRST)?;
        fs::remove_file(&landed).map_err(error)?;
        std::os::unix::fs::symlink(fixture.at("elsewhere"), &landed).map_err(error)?;
        assert!(
            conversation
                .arrive("vault", [SECOND, b"side\n"], false)
                .is_err()
        );
        assert_eq!(fs::read(fixture.at("elsewhere")).map_err(error)?, FIRST);
    }

    let fixture = Fixture::new()?;
    let conversation = fixture.conversation(true)?;
    fixture.put(&conversation.landed[0], SECOND)?;
    fixture.put(&conversation.landed[1], b"side\n")?;
    let source = fs::metadata(fixture.at(&conversation.landed[0])).map_err(error)?;
    let _writer = OpenOptions::new()
        .append(true)
        .open(fixture.at(&conversation.landed[0]))
        .map_err(error)?;
    conversation.arrive("vault", [SECOND, b"side\n"], true)?;
    undo(&fixture.at("vault"), true)?;
    let after = fs::metadata(fixture.at(&conversation.landed[0])).map_err(error)?;
    assert_eq!((after.ino(), after.len()), (source.ino(), source.len()));
    Ok(())
}
