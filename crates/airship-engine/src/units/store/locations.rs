use super::*;
use crate::runtimes::ReadAdapter;
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS location_root(singleton INTEGER PRIMARY KEY,home TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS unit_locations(
 cwd TEXT PRIMARY KEY,started INTEGER NOT NULL,name TEXT NOT NULL,id TEXT NOT NULL,project INTEGER);
CREATE INDEX IF NOT EXISTS recent_folders ON unit_locations(started DESC,name,id,cwd);
CREATE INDEX IF NOT EXISTS recent_projects ON unit_locations(project DESC,cwd) WHERE project IS NOT NULL;
CREATE VIEW IF NOT EXISTS refresh_location AS SELECT cwd FROM unit_locations;
DROP TRIGGER IF EXISTS refresh_cwd;
CREATE TRIGGER refresh_cwd INSTEAD OF INSERT ON refresh_location BEGIN
 DELETE FROM unit_locations WHERE cwd=NEW.cwd;
 INSERT INTO unit_locations
 SELECT NEW.cwd,started,name,id,
  CASE WHEN EXISTS (SELECT 1 FROM location_root WHERE singleton=1 AND
    (NEW.cwd=home OR substr(NEW.cwd,1,length(home)+1)=home||'/')) THEN NULL
  ELSE (SELECT started FROM units INDEXED BY units_project
   WHERE json_valid(spec) AND json_extract(spec,'$.worktree') IS NULL AND json_extract(spec,'$.runner') IS NULL
   AND json_extract(spec,'$.cwd')=NEW.cwd
   ORDER BY started DESC,name,id LIMIT 1) END
 FROM units INDEXED BY units_cwd WHERE json_valid(spec) AND json_extract(spec,'$.cwd')=NEW.cwd
 ORDER BY started DESC,name,id LIMIT 1;
END;
CREATE TRIGGER IF NOT EXISTS location_added AFTER INSERT ON units WHEN json_valid(NEW.spec) BEGIN
 INSERT INTO refresh_location VALUES(json_extract(NEW.spec,'$.cwd'));
END;
CREATE TRIGGER IF NOT EXISTS location_removed AFTER DELETE ON units WHEN json_valid(OLD.spec) BEGIN
 INSERT INTO refresh_location VALUES(json_extract(OLD.spec,'$.cwd'));
END;
CREATE TRIGGER IF NOT EXISTS location_changed AFTER UPDATE OF spec,started,name,id ON units BEGIN
 INSERT INTO refresh_location SELECT json_extract(OLD.spec,'$.cwd') WHERE json_valid(OLD.spec)
 UNION SELECT json_extract(NEW.spec,'$.cwd') WHERE json_valid(NEW.spec);
END;
";

pub(super) fn install(db: &Connection) -> Result<()> {
    db.execute_batch(SCHEMA)?;
    for adapter in ReadAdapter::ALL {
        for (name, key, filter) in inputs(adapter) {
            db.execute_batch(&format!(
                "CREATE INDEX IF NOT EXISTS {name} ON units({key}) WHERE {filter}"
            ))?;
        }
    }
    Ok(())
}

pub(crate) fn set_home(db: &Connection, home: &Path) -> Result<()> {
    let changed = db.execute(
        "INSERT INTO location_root VALUES(1,?1) ON CONFLICT(singleton)
         DO UPDATE SET home=excluded.home WHERE home<>excluded.home",
        [home.to_string_lossy()],
    )?;
    if changed != 0 {
        db.execute_batch("INSERT INTO refresh_location SELECT DISTINCT json_extract(spec,'$.cwd') FROM units WHERE json_valid(spec)")?;
    }
    Ok(())
}

fn inputs(adapter: ReadAdapter) -> [(String, String, String); 2] {
    let var = adapter.home_variable();
    let key = format!("json_extract(spec,'$.launch.env.{var}')");
    let fallback = "json_extract(spec,'$.launch.env.HOME')";
    [
        (
            format!("units_{var}"),
            key.clone(),
            format!("json_valid(spec) AND {key} IS NOT NULL"),
        ),
        (
            format!("units_{var}_fallback"),
            fallback.into(),
            format!("json_valid(spec) AND {key} IS NULL AND {fallback} IS NOT NULL"),
        ),
    ]
}

pub(super) fn homes(
    db: &Connection,
    adapters: &[ReadAdapter],
    home: Option<&str>,
) -> Result<Vec<PathBuf>> {
    let mut paths = BTreeSet::new();
    let mut bytes = 0;
    let default = home
        .map(|value| ("HOME".into(), value.to_owned()))
        .into_iter()
        .collect();
    for adapter in adapters {
        paths.insert(adapter.config_home(&default).into_os_string());
        for ((name, key, filter), variable) in inputs(*adapter)
            .into_iter()
            .zip([adapter.home_variable(), "HOME"])
        {
            let rows = format!("FROM units INDEXED BY {name} WHERE {filter}");
            let mut query = db.prepare(&format!(
                "WITH RECURSIVE keys(k) AS (
                 SELECT (SELECT {key} {rows} ORDER BY {key} LIMIT 1)
                 UNION ALL SELECT (SELECT {key} {rows} AND {key}>k ORDER BY {key} LIMIT 1)
                 FROM keys WHERE k IS NOT NULL)
                 SELECT k FROM keys WHERE k IS NOT NULL"
            ))?;
            for value in query.query_map([], |row| row.get::<_, String>(0))? {
                let path = adapter.config_home(&[(variable.into(), value?)].into());
                bytes += path.as_os_str().len() + 1;
                if bytes > read::SAVED_SPEC_BYTES {
                    return Err(Error::StoreBusy);
                }
                paths.insert(path.into_os_string());
            }
        }
    }
    Ok(paths.into_iter().map(PathBuf::from).collect())
}

pub(super) fn projects(db: &Connection) -> Result<Vec<(String, u64)>> {
    let home: String = db.query_row(
        "SELECT home FROM location_root WHERE singleton=1",
        [],
        |row| row.get(0),
    )?;
    let mut statement = db.prepare(
        "SELECT cwd,project FROM unit_locations WHERE project IS NOT NULL ORDER BY project DESC,cwd",
    )?;
    let mut projects = Vec::new();
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let cwd: String = row.get(0)?;
        if !Path::new(&cwd).starts_with(&home) {
            projects.push((cwd, unsigned(row, 1)?));
            if projects.len() == crate::projects::CANDIDATES {
                break;
            }
        }
    }
    Ok(projects)
}

pub(super) fn saved_folders(db: &Connection, cursor: &FolderCursor) -> Result<Reply> {
    const PAGE: i64 = 1000;
    let comparison = if cursor.after.is_some() { ">" } else { ">=" };
    let sql = if cursor.launch {
        let key = "json_extract(spec,'$.launch.cwd')";
        let source = "FROM units INDEXED BY units_launch_cwd WHERE json_valid(spec)";
        format!("WITH RECURSIVE keys(k) AS (
            SELECT (SELECT {key} {source} AND {key}{comparison}?1 ORDER BY {key} LIMIT 1)
            UNION ALL SELECT (SELECT {key} {source} AND {key}>k ORDER BY {key} LIMIT 1)
            FROM keys WHERE k IS NOT NULL LIMIT ?2)
            SELECT k,NOT EXISTS(SELECT 1 FROM unit_locations WHERE cwd=k) FROM keys WHERE k IS NOT NULL")
    } else {
        format!("SELECT cwd,1 FROM unit_locations WHERE cwd{comparison}?1 ORDER BY cwd LIMIT ?2")
    };
    let mut query = db.prepare(&sql)?;
    let mut rows = query.query(params![cursor.after.as_deref().unwrap_or_default(), PAGE])?;
    let mut paths = Vec::new();
    let mut next = (!cursor.launch).then_some(FolderCursor {
        launch: true,
        after: None,
    });
    for index in 1..=PAGE {
        let Some(row) = rows.next()? else { break };
        let path: String = row.get(0)?;
        if index == PAGE {
            next = Some(FolderCursor {
                launch: cursor.launch,
                after: Some(path.clone()),
            });
        }
        if row.get(1)? {
            paths.push(path);
        }
    }
    Ok(Reply::SavedFolders { paths, next })
}

pub(super) fn folders(db: &Connection, first: &str) -> Result<Vec<PathBuf>> {
    use crate::moves::workspace::history::PLACES;
    let mut statement = db.prepare(
        "SELECT json_extract(spec,'$.cwd') FROM units WHERE id=?1
        UNION ALL SELECT cwd FROM (SELECT cwd FROM unit_locations ORDER BY started DESC,name,id)",
    )?;
    let mut seen = HashSet::new();
    let mut folders = Vec::new();
    for cwd in statement.query_map([first], |row| row.get::<_, String>(0))? {
        let path = PathBuf::from(cwd?);
        if seen.insert(path.clone()) {
            folders.push(path);
            if folders.len() == PLACES {
                break;
            }
        }
    }
    Ok(folders)
}

pub(super) fn workspace(db: &Connection, paths: &[String], own: Option<&str>) -> Result<Reply> {
    if own.is_none() {
        for field in ["cwd", "launch.cwd"] {
            let key = format!("json_extract(spec,'$.{field}')");
            let mut probe = db.prepare(&format!(
                "SELECT EXISTS(SELECT 1 FROM units WHERE json_valid(spec) AND {key}=?1)
                 OR EXISTS(SELECT 1 FROM units WHERE json_valid(spec) AND {key}>=?2 AND {key}<?3)"
            ))?;
            for path in paths {
                if probe.query_row(
                    params![path, format!("{path}/"), format!("{path}0")],
                    |row| row.get(0),
                )? {
                    return Ok(Reply::Workspace {
                        occupied: true,
                        open: Vec::new(),
                    });
                }
            }
        }
    }
    let mut query = db.prepare(
        "SELECT json_extract(spec,'$.cwd'),json_extract(spec,'$.launch.cwd')
        FROM units INDEXED BY units_active_name WHERE closed IS NULL AND id IS NOT ?1 LIMIT 10001",
    )?;
    let mut rows = query.query([own])?;
    let mut open = Vec::new();
    while let Some(row) = rows.next()? {
        if open.len() >= 20000 {
            return Err(Error::StoreBusy);
        }
        open.push(row.get(0)?);
        open.push(row.get(1)?);
    }
    Ok(Reply::Workspace {
        occupied: false,
        open,
    })
}
