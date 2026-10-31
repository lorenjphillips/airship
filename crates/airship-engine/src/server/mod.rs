mod files;
mod hosting;
pub mod mobile;
mod rehost;

use crate::{
    operations::{Authorization, InspectionScope},
    paths::{OwnerLock, Paths},
    storage,
};
use airship_protocol::public::ErrorRecord;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

pub(crate) use files::{SCHEMA, recover};
pub use hosting::{
    HostPlan, HostingChange, HostingEffect, HostingState, desired_definition, ensure, hosting,
    plan, status,
};
pub use rehost::{ManagedHosting, reconcile};

pub enum Request {
    MobileCredential {
        authorization: Authorization,
    },
    Hosting,
    HostingTransition {
        revision: u64,
        change: HostingChange,
    },
    Rehost {
        authorization: Authorization,
        plan: HostPlan,
        dry_run: bool,
    },
    Skill {
        authorization: Authorization,
        target: String,
        root: PathBuf,
        content: String,
        dry_run: bool,
    },
}
impl Request {
    pub(crate) fn bytes(&self) -> storage::Result<usize> {
        Ok(match self {
            Self::Hosting | Self::HostingTransition { .. } | Self::MobileCredential { .. } => 0,
            Self::Rehost { plan, .. } => serde_json::to_vec(plan)?.len(),
            Self::Skill { content, root, .. } => content.len() + root.as_os_str().len(),
        })
    }
}

pub(crate) fn apply(
    connection: &mut Connection,
    paths: &Paths,
    owner: &OwnerLock,
    request: Request,
    now: u64,
) -> storage::Result<Result<Value, ErrorRecord>> {
    owner.validate()?;
    let authorization = match &request {
        Request::Hosting => return Ok(Ok(hosting(connection)?)),
        Request::HostingTransition { revision, change } => {
            return Ok(Ok(hosting::transition(
                connection, paths, owner, *revision, *change, now,
            )?));
        }
        Request::Rehost { authorization, .. }
        | Request::Skill { authorization, .. }
        | Request::MobileCredential { authorization } => authorization,
    };
    if !matches!(
        authorization.inspect,
        InspectionScope::External | InspectionScope::Operator
    ) {
        return Err(storage::Error::Refused);
    }
    let revision: u64 = connection.query_row(
        "SELECT policy_revision FROM meta WHERE singleton=1",
        [],
        |row| storage::unsigned(row, 0),
    )?;
    if revision != authorization.policy_revision {
        return Err(storage::Error::RevisionChanged);
    }
    let result = match request {
        Request::MobileCredential { .. } => return mobile::issue_token(paths, owner),
        Request::Hosting => Ok(hosting(connection)?),
        Request::HostingTransition { revision, change } => {
            hosting::transition(connection, paths, owner, revision, change, now)
        }
        Request::Rehost {
            authorization,
            plan,
            dry_run,
        } => hosting::apply(connection, paths, owner, authorization, plan, now, dry_run),
        Request::Skill {
            authorization,
            target,
            root,
            content,
            dry_run,
        } => {
            if !crate::config::valid_id(&target)
                || !root.is_absolute()
                || content.len() > 1024 * 1024
            {
                return Err(storage::Error::InvalidRequest("skill_target"));
            }
            let path = root.join("skills/airship/SKILL.md");
            files::publish(
                connection,
                paths,
                owner,
                files::Publication {
                    path: &path,
                    content: content.as_bytes(),
                    label: "skill",
                },
                &authorization.principal_key,
                now,
                dry_run,
            )
            .map(|()| json!({"target":target,"files":[path],"dry_run":dry_run}))
        }
    };
    match result {
        Err(storage::Error::InvalidRequest("surface_file_exists")) => {
            Ok(Err(crate::config::document::error(
                "already_exists",
                "setup preserves an existing or edited file",
            )))
        }
        other => other.map(Ok),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        decisions::DecisionLimits,
        operations::random_hex,
        storage::{DbReply, DbRequest, SystemClock, Writer},
    };
    use std::{
        fs,
        os::unix::fs::{MetadataExt, PermissionsExt, symlink},
        sync::Arc,
    };

    #[test]
    fn skill_publication_is_owned_preserves_edits_and_refuses_symlinks()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!("airship-skills-{}", random_hex(16)?));
        fs::create_dir(&root)?;
        let root = root.canonicalize()?;
        let result = (|| -> Result<(), Box<dyn std::error::Error>> {
            let paths = Paths::resolve(&root.join("home"), fs::metadata(&root)?.uid())?;
            let writer = Writer::open(
                paths.clone(),
                "box-a".into(),
                Arc::new(SystemClock),
                DecisionLimits::default(),
            )?;
            let submit = |target: &str,
                          runtime_home: PathBuf,
                          content: &str,
                          dry_run|
             -> Result<Value, Box<dyn std::error::Error>> {
                match writer.submit_blocking(DbRequest::Server(Request::Skill {
                    authorization: Authorization {
                        principal_key: "external:fixture".into(),
                        asker_key: "fixture".into(),
                        policy_revision: 0,
                        inspect: InspectionScope::External,
                    },
                    target: target.into(),
                    root: runtime_home,
                    content: content.into(),
                    dry_run,
                }))? {
                    DbReply::Server(result) => result.map_err(|failure| failure.message.into()),
                    _ => Err("unexpected reply".into()),
                }
            };
            for target in ["claude", "codex"] {
                let runtime_home = root.join(target);
                let destination = runtime_home.join("skills/airship/SKILL.md");
                submit(target, runtime_home.clone(), "first", true)?;
                assert!(!runtime_home.exists());
                submit(target, runtime_home.clone(), "first", false)?;
                assert_eq!(fs::read_to_string(&destination)?, "first");
                assert_eq!(
                    fs::metadata(&destination)?.permissions().mode() & 0o777,
                    0o600
                );
                submit(target, runtime_home.clone(), "second", false)?;
                assert_eq!(fs::read_to_string(&destination)?, "second");
                fs::write(&destination, "operator edit")?;
                assert!(submit(target, runtime_home.clone(), "third", false).is_err());
                assert_eq!(fs::read_to_string(&destination)?, "operator edit");
            }
            let outside = root.join("outside");
            fs::create_dir(&outside)?;
            let linked = root.join("linked");
            symlink(&outside, &linked)?;
            assert!(submit("codex", linked, "content", false).is_err());
            assert!(!outside.join("skills").exists());
            let state = crate::install::state(paths.home())?.ok_or("missing install state")?;
            assert_eq!(state.outside.len(), 2);
            assert!(state.outside.iter().all(|record| record.label == "skill"));
            Ok(())
        })();
        fs::remove_dir_all(root)?;
        result
    }
}
