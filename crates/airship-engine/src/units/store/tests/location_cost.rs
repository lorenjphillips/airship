use super::*;
use crate::runtimes::ReadAdapter;
use std::path::{Path, PathBuf};

fn locations() -> Result<Connection> {
    let mut db = database()?;
    initialize(&db)?;
    locations::set_home(&db, Path::new("/state"))?;
    apply(
        &mut db,
        Request::Begin(Box::new(begin_request("planner")?)),
        1000,
    )?;
    db.execute_batch(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<10001)
         INSERT INTO units SELECT 'past-'||i,'lane-'||i,host,json_set(spec,'$.role','lane',
         '$.cwd','/tree/'||i,'$.launch.cwd','/launch/'||i,
         '$.launch.env.AIRSHIP_UNIT','lane-'||i,'$.launch.env.HOME','/user'),
         'launch-'||i,NULL,NULL,'closed',NULL,1,i,i,operation_id FROM n CROSS JOIN units;",
    )?;
    Ok(db)
}

#[test]
fn closed_locations_leave_discovery_and_cleanup_bounded() -> Result<()> {
    let mut db = locations()?;
    db.progress_handler(2000, Some(|| true))?;
    let homes = locations::homes(&db, &ReadAdapter::ALL, Some("/default"))?;
    assert_eq!(
        homes,
        [
            "/default/.claude",
            "/default/.codex",
            "/default/.gemini",
            "/user/.claude",
            "/user/.codex",
            "/user/.gemini"
        ]
        .map(PathBuf::from)
    );

    let folders = locations::folders(&db, "past-1")?;
    let expected = std::iter::once(PathBuf::from("/tree/1"))
        .chain(
            (9971..=10001)
                .rev()
                .map(|i| PathBuf::from(format!("/tree/{i}"))),
        )
        .collect::<Vec<_>>();
    assert_eq!(folders, expected);

    for (path, expected) in [
        ("/missing", false),
        ("/tree/1000", true),
        ("/launch", true),
        ("/tree/0", false),
    ] {
        let Reply::Workspace { occupied, .. } = locations::workspace(&db, &[path.into()], None)?
        else {
            return Err(Error::Closed);
        };
        assert_eq!(occupied, expected);
    }
    db.progress_handler(32000, Some(|| true))?;
    let projects = locations::projects(&db)?;
    let expected = (6002..=10001)
        .rev()
        .map(|i| (format!("/tree/{i}"), i))
        .collect::<Vec<_>>();
    assert_eq!(projects, expected);
    Ok(())
}

#[test]
fn locations_follow_replacements_and_keep_separate_project_and_move_rankings() -> Result<()> {
    let mut db = database()?;
    let Reply::Accepted { unit, .. } = apply(
        &mut db,
        Request::Begin(Box::new(begin_request("planner")?)),
        1000,
    )?
    else {
        return Err(Error::Closed);
    };
    db.execute_batch(
        "WITH paths(id,name,cwd,started) AS (VALUES
           ('b','second','/alpha',20),('a','first','/beta',20),('c','last','/beta',10),
           ('d','older','/alpha',15),('e','local','/state/cache',40))
         INSERT INTO units SELECT paths.id,paths.name,host,json_set(spec,'$.cwd',paths.cwd),
         paths.id,NULL,NULL,'closed',NULL,1,paths.started,50,operation_id FROM paths CROSS JOIN units;"
    )?;
    initialize(&db)?;
    locations::set_home(&db, Path::new("/state"))?;
    let ranked = || locations::projects(&db);
    assert_eq!(
        ranked()?,
        [
            ("/fixture".into(), 1000),
            ("/alpha".into(), 20),
            ("/beta".into(), 20)
        ]
    );
    assert_eq!(
        locations::folders(&db, "c")?,
        ["/beta", "/fixture", "/state/cache", "/alpha"].map(PathBuf::from)
    );
    assert_eq!(
        locations::folders(&db, &unit.id)?,
        ["/fixture", "/state/cache", "/beta", "/alpha"].map(PathBuf::from)
    );
    db.execute_batch(
        "UPDATE units SET spec=json_set(spec,'$.worktree',json('{}')) WHERE id='b';
        UPDATE units SET spec=json_set(spec,'$.runner',json('{}')) WHERE id='a';",
    )?;
    assert_eq!(
        ranked()?,
        [
            ("/fixture".into(), 1000),
            ("/alpha".into(), 15),
            ("/beta".into(), 10)
        ]
    );
    db.execute_batch(
        "DELETE FROM units WHERE id='d';
        UPDATE units SET spec=json_set(spec,'$.cwd','/changed'),started=30 WHERE id='c';",
    )?;
    assert_eq!(
        ranked()?,
        [("/fixture".into(), 1000), ("/changed".into(), 30)]
    );
    let Reply::Workspace { occupied, open } =
        locations::workspace(&db, &["/fixture".into()], Some(&unit.id))?
    else {
        return Err(Error::Closed);
    };
    assert!(!occupied && open.is_empty());
    Ok(())
}

#[test]
fn overrides_replace_only_the_matching_adapters_fallback() -> Result<()> {
    let mut db = locations()?;
    db.execute_batch(
        "UPDATE units SET spec=json_set(spec,'$.launch.env.HOME','/other',
      '$.launch.env.CODEX_HOME','/custom') WHERE id='past-1'",
    )?;
    db.progress_handler(2000, Some(|| true))?;
    let homes = locations::homes(
        &db,
        &[ReadAdapter::Claude, ReadAdapter::Codex],
        Some("/user"),
    )?;
    assert_eq!(
        homes,
        ["/custom", "/other/.claude", "/user/.claude", "/user/.codex"].map(PathBuf::from)
    );
    Ok(())
}

fn repeated_starts() -> Result<Connection> {
    let mut db = database()?;
    initialize(&db)?;
    locations::set_home(&db, Path::new("/state"))?;
    apply(
        &mut db,
        Request::Begin(Box::new(begin_request("planner")?)),
        1000,
    )?;
    db.execute_batch(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<10001)
         INSERT INTO units SELECT 'past-'||i,'lane-'||i,host,json_set(spec,'$.cwd','/repeat/project'),
         'launch-'||i,NULL,NULL,'closed',NULL,1,i,i,operation_id FROM n CROSS JOIN units;",
    )?;
    Ok(db)
}

#[test]
fn repeated_starts_order_folders_by_the_latest_start() -> Result<()> {
    let db = repeated_starts()?;
    assert_eq!(
        locations::projects(&db)?,
        [("/repeat/project".into(), 10001), ("/fixture".into(), 1000)]
    );
    assert_eq!(
        locations::folders(&db, "past-1")?,
        ["/repeat/project", "/fixture"].map(PathBuf::from)
    );
    Ok(())
}

#[test]
fn checkpoint_homes_preserve_equivalent_spellings_until_resolution() -> Result<()> {
    let mut db = database()?;
    initialize(&db)?;
    for name in ["first", "second"] {
        apply(
            &mut db,
            Request::Begin(Box::new(begin_request(name)?)),
            1000,
        )?;
    }
    db.execute_batch(
        "UPDATE units SET spec=json_set(spec,'$.launch.env.CODEX_HOME',
         CASE name WHEN 'first' THEN '//alias' ELSE '/alias' END)",
    )?;
    let homes = locations::homes(&db, &[ReadAdapter::Codex], Some("/default"))?;
    let spellings: Vec<_> = homes.iter().map(|p| p.as_os_str()).collect();
    assert_eq!(spellings, ["//alias", "/alias", "/default/.codex"]);
    Ok(())
}

#[test]
fn cleanup_pages_cover_all_distinct_saved_folders_with_bounded_work() -> Result<()> {
    let mut db = locations()?;
    let mut expected = BTreeSet::from(["/fixture".to_string()]);
    for i in 1..=10001 {
        expected.insert(format!("/tree/{i}"));
        expected.insert(format!("/launch/{i}"));
    }
    let mut cursor = Some(FolderCursor::default());
    while let Some(page) = cursor {
        db.progress_handler(if page.launch { 48000 } else { 6500 }, Some(|| true))?;
        let Reply::SavedFolders { paths, next } = locations::saved_folders(&db, &page)? else {
            return Err(Error::Closed);
        };
        assert!(paths.len() <= 1000);
        for path in paths {
            assert!(expected.remove(&path), "{path}");
        }
        cursor = next;
    }
    assert!(expected.is_empty());
    Ok(())
}

#[test]
fn cleanup_seeks_past_repeated_launch_folders() -> Result<()> {
    let mut db = repeated_starts()?;
    db.execute_batch(
        "UPDATE units SET spec=json_set(spec,'$.launch.cwd','/other') WHERE id='past-1'",
    )?;
    db.progress_handler(2000, Some(|| true))?;
    let mut cursor = Some(FolderCursor::default());
    let mut found = Vec::new();
    while let Some(page) = cursor {
        let Reply::SavedFolders { paths, next } = locations::saved_folders(&db, &page)? else {
            return Err(Error::Closed);
        };
        found.extend(paths);
        cursor = next;
    }
    assert_eq!(found, ["/fixture", "/repeat/project", "/other"]);
    Ok(())
}

#[test]
fn renaming_under_home_skips_repeated_project_history() -> Result<()> {
    let mut db = repeated_starts()?;
    locations::set_home(&db, Path::new("/repeat"))?;
    db.progress_handler(2000, Some(|| true))?;
    assert_eq!(
        db.execute("UPDATE units SET name='renamed' WHERE id='past-1'", [])?,
        1
    );
    assert_eq!(locations::projects(&db)?, [("/fixture".into(), 1000)]);
    Ok(())
}

#[test]
fn unnormalised_home_folder_does_not_displace_the_last_project() -> Result<()> {
    let db = locations()?;
    db.execute_batch(
        "UPDATE units SET spec=json_set(spec,'$.cwd','//state/hidden') WHERE id='past-10001'",
    )?;
    let projects = locations::projects(&db)?;
    assert_eq!(projects.len(), 4000);
    assert_eq!(projects.last(), Some(&("/tree/6001".into(), 6001)));
    Ok(())
}
