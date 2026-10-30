use crate::{
    operations::{Authorization, InspectionScope, random_hex},
    paths::OwnerLock,
    storage::{self, db},
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::io::AsyncReadExt;

pub(crate) const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS repo_trust(path TEXT PRIMARY KEY,identity TEXT NOT NULL,trusted_at INTEGER NOT NULL);";

pub enum Request {
    List,
    Change {
        authorization: Authorization,
        path: PathBuf,
        identity: Option<Value>,
        dry_run: bool,
    },
}
impl Request {
    pub(crate) fn bytes(&self) -> storage::Result<usize> {
        Ok(match self {
            Self::List => 0,
            Self::Change { path, identity, .. } => {
                path.as_os_str().len() + serde_json::to_vec(identity)?.len()
            }
        })
    }
}

async fn git(executable: &Path, directory: &Path, arguments: &[&str]) -> std::io::Result<String> {
    let mut child = tokio::process::Command::new(executable)
        .arg("--no-optional-locks")
        .arg("-C")
        .arg(directory)
        .args(arguments)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let mut output = child
        .stdout
        .take()
        .ok_or_else(|| std::io::Error::other("missing git output"))?
        .take(65537);
    let work = async {
        let mut bytes = Vec::new();
        output.read_to_end(&mut bytes).await?;
        if bytes.len() > 65536 {
            return Err(std::io::Error::other("repository identity exceeds limit"));
        }
        if !child.wait().await?.success() {
            return Err(std::io::Error::other("committed git repository required"));
        }
        String::from_utf8(bytes)
            .map(|text| text.trim().to_owned())
            .map_err(std::io::Error::other)
    };
    tokio::time::timeout(Duration::from_secs(5), work)
        .await
        .map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "repository inspection timed out",
            )
        })?
}

pub async fn inspect(executable: &Path, directory: &Path) -> std::io::Result<(PathBuf, Value)> {
    let root = PathBuf::from(git(executable, directory, &["rev-parse", "--show-toplevel"]).await?)
        .canonicalize()?;
    let roots = git(executable, &root, &["rev-list", "--max-parents=0", "HEAD"]).await?;
    let mut roots = roots.lines().map(String::from).collect::<Vec<_>>();
    roots.sort();
    roots.truncate(3);
    if roots.is_empty()
        || roots.iter().any(|root| {
            ![40, 64].contains(&root.len()) || !root.bytes().all(|byte| byte.is_ascii_hexdigit())
        })
    {
        return Err(std::io::Error::other("committed git repository required"));
    }
    Ok((
        root.clone(),
        json!({"roots":roots,"root":root,"name":root.file_name().map(|name|name.to_string_lossy()),"remotes":{}}),
    ))
}

pub(crate) fn apply(
    connection: &mut Connection,
    owner: &OwnerLock,
    request: Request,
    now: u64,
) -> storage::Result<Value> {
    owner.validate()?;
    match request {
        Request::List => {
            let repos = connection
                .prepare(
                    "SELECT path,identity,trusted_at FROM repo_trust ORDER BY path LIMIT 10001",
                )?
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        crate::storage::unsigned(row, 2)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            if repos.len() > 10000 {
                return Err(storage::Error::StoreBusy);
            }
            Ok(
                json!({"repos":repos.into_iter().map(|(path,identity,at)| serde_json::from_str::<Value>(&identity).map(|identity|json!({"path":path,"identity":identity,"trusted":true,"trusted_at":at}))).collect::<serde_json::Result<Vec<_>>>()?}),
            )
        }
        Request::Change {
            authorization,
            path,
            identity,
            dry_run,
        } => {
            if identity.is_some() && !matches!(authorization.inspect, InspectionScope::Operator) {
                return Err(storage::Error::Refused);
            }
            let transaction =
                connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let revision: u64 = transaction.query_row(
                "SELECT policy_revision FROM meta WHERE singleton=1",
                [],
                |row| crate::storage::unsigned(row, 0),
            )?;
            if revision != authorization.policy_revision {
                return Err(storage::Error::RevisionChanged);
            }
            let path = path
                .to_str()
                .ok_or(storage::Error::InvalidRequest("repo_path"))?;
            let removed: bool = transaction.query_row(
                "SELECT EXISTS(SELECT 1 FROM repo_trust WHERE path=?1)",
                [path],
                |row| row.get(0),
            )?;
            let data = json!({"repos":[{"path":path,"identity":identity,"trusted":identity.is_some(),"trusted_at":if identity.is_some(){Some(now)}else{None},"removed":removed && identity.is_none()}],"dry_run":dry_run});
            if dry_run {
                return Ok(data);
            }
            if let Some(identity) = &identity {
                transaction.execute("INSERT INTO repo_trust VALUES(?1,?2,?3) ON CONFLICT(path) DO UPDATE SET identity=excluded.identity,trusted_at=excluded.trusted_at",params![path,identity.to_string(),db(now)?])?;
            } else {
                transaction.execute("DELETE FROM repo_trust WHERE path=?1", [path])?;
            }
            transaction.execute("INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) VALUES(?1,?2,?3,1,'public',?4,?5)",params![random_hex(16)?,if identity.is_some(){"repo.trusted"}else{"repo.untrusted"},path,json!({"caller":authorization.principal_key,"path":path}).to_string(),db(now)?])?;
            transaction.commit()?;
            Ok(data)
        }
    }
}

pub fn trusted(connection: &Connection, root: &Path, identity: &Value) -> storage::Result<bool> {
    let saved: Option<String> = connection
        .query_row(
            "SELECT identity FROM repo_trust WHERE path=?1",
            [root.to_string_lossy().as_ref()],
            |row| row.get(0),
        )
        .optional()?;
    let Some(saved) = saved else {
        return Ok(false);
    };
    let saved: Value = serde_json::from_str(&saved)?;
    Ok(saved["roots"]
        .as_array()
        .zip(identity["roots"].as_array())
        .is_some_and(|(a, b)| a.iter().any(|root| b.contains(root))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        decisions::DecisionLimits,
        paths::Paths,
        storage::{DbReply, DbRequest, SystemClock, Writer},
    };
    use std::{fs, os::unix::fs::MetadataExt, sync::Arc};

    #[test]
    fn trust_requires_operator_and_survives_writer_restart()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!("airship-repos-{}", random_hex(16)?));
        fs::create_dir(&root)?;
        let result = (|| -> Result<(), Box<dyn std::error::Error>> {
            let paths = Paths::resolve(&root.join("home"), fs::metadata(&root)?.uid())?;
            let open = || {
                Writer::open(
                    paths.clone(),
                    "box-a".into(),
                    Arc::new(SystemClock),
                    DecisionLimits::default(),
                )
            };
            let authorization = |inspect| Authorization {
                principal_key: "external:fixture".into(),
                asker_key: "fixture".into(),
                policy_revision: 0,
                inspect,
            };
            let change = |inspect, identity, dry_run| {
                DbRequest::Repos(Request::Change {
                    authorization: authorization(inspect),
                    path: root.clone(),
                    identity,
                    dry_run,
                })
            };
            let writer = open()?;
            assert!(
                writer
                    .submit_blocking(change(
                        InspectionScope::External,
                        Some(json!({"roots":["abc"]})),
                        false
                    ))
                    .is_err()
            );
            writer.submit_blocking(change(
                InspectionScope::Operator,
                Some(json!({"roots":["abc"]})),
                true,
            ))?;
            match writer.submit_blocking(DbRequest::Repos(Request::List))? {
                DbReply::Repos(data) => assert_eq!(data["repos"], json!([])),
                _ => return Err("unexpected reply".into()),
            }
            writer.submit_blocking(change(
                InspectionScope::Operator,
                Some(json!({"roots":["abc"]})),
                false,
            ))?;
            drop(writer);
            let writer = open()?;
            match writer.submit_blocking(DbRequest::Repos(Request::List))? {
                DbReply::Repos(data) => assert_eq!(data["repos"][0]["trusted"], true),
                _ => return Err("unexpected reply".into()),
            }
            writer.submit_blocking(change(InspectionScope::External, None, false))?;
            match writer.submit_blocking(DbRequest::Repos(Request::List))? {
                DbReply::Repos(data) => assert_eq!(data["repos"], json!([])),
                _ => return Err("unexpected reply".into()),
            }
            Ok(())
        })();
        fs::remove_dir_all(root)?;
        result
    }
}
