use super::*;
use airship_engine::repos::{self, Request};

pub(super) async fn folders(service: &Service, invocation: &Invocation) -> DispatchResult {
    let host = service.host.clone();
    let home = airship_engine::paths::account_home()
        .map_err(|failure| error("invalid_value", failure.to_string()))?;
    let requested = text(invocation, "path").to_owned();
    let cursor = invocation
        .arguments
        .get("cursor")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let limit = invocation
        .arguments
        .get("limit")
        .and_then(Value::as_i64)
        .unwrap_or(100);
    let limit = usize::try_from(limit)
        .map_err(|_| error("invalid_value", "Folder page limit is too large"))?;
    let page = tokio::task::spawn_blocking(move || {
        airship_engine::folders::browse(&host, &home, &requested, cursor.as_deref(), limit)
    })
    .await
    .map_err(|failure| error("internal", failure.to_string()))??;
    Ok((
        serde_json::to_value(page).map_err(|failure| error("internal", failure.to_string()))?,
        None,
    ))
}

pub(super) async fn dispatch(
    service: &Service,
    caller: &VerifiedCaller,
    invocation: &Invocation,
) -> DispatchResult {
    let request = if invocation.command == CommandId::RepoLs {
        Request::List
    } else {
        if invocation.command == CommandId::RepoTrust {
            external(caller)?;
            if !flag(invocation, "operator") {
                return Err(error("operator_only", "repo trust requires --operator"));
            }
        }
        let directory = PathBuf::from(text(invocation, "dir"));
        if !directory.is_absolute() {
            return Err(error(
                "invalid_value",
                "repository directory must be absolute",
            ));
        }
        let (path, identity) = if invocation.command == CommandId::RepoTrust {
            let (path, identity) = repos::inspect(&units::executable("git"), &directory)
                .await
                .map_err(|failure| error("requirement_missing", failure.to_string()))?;
            (path, Some(identity))
        } else {
            match repos::inspect(&units::executable("git"), &directory).await {
                Ok((root, _)) => (root, None),
                Err(_) => (revoke_path(&directory)?, None),
            }
        };
        Request::Change {
            authorization: Authorization::for_caller(
                caller,
                invocation.command == CommandId::RepoTrust,
                None,
            )
            .map_err(storage_error)?
            .at_policy(framework::policy(service).await?),
            path,
            identity,
            dry_run: invocation.options.get("dry_run") == Some(&Value::Bool(true)),
        }
    };
    match service
        .writer
        .submit(DbRequest::Repos(request))
        .await
        .map_err(storage_error)?
    {
        DbReply::Repos(data) => Ok((data, None)),
        _ => Err(error("internal", "unexpected repository reply")),
    }
}

fn revoke_path(directory: &Path) -> Result<PathBuf, ErrorRecord> {
    let mut normalized = PathBuf::new();
    for component in directory.components() {
        match component {
            std::path::Component::ParentDir => {
                normalized.pop();
            }
            std::path::Component::CurDir => {}
            other => normalized.push(other.as_os_str()),
        }
    }
    let mut ancestor = normalized.as_path();
    let mut missing = Vec::new();
    loop {
        match ancestor.canonicalize() {
            Ok(mut root) => {
                for name in missing.into_iter().rev() {
                    root.push(name);
                }
                return Ok(root);
            }
            Err(failure) if failure.kind() == io::ErrorKind::NotFound => {
                missing.push(
                    ancestor
                        .file_name()
                        .ok_or_else(|| error("invalid_value", "invalid repository directory"))?
                        .to_owned(),
                );
                ancestor = ancestor
                    .parent()
                    .ok_or_else(|| error("invalid_value", "invalid repository directory"))?;
            }
            Err(failure) => return Err(error("invalid_value", failure.to_string())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn folder_discovery_requires_verified_external_authority()
    -> Result<(), Box<dyn std::error::Error>> {
        let spec = catalog::find("folders").ok_or("folder catalog entry missing")?;
        assert_eq!(spec.effects, catalog::Effect::Read);
        assert_eq!(spec.scope, catalog::Scope::Remote);
        assert!(spec.operator_only);
        assert!(!spec.operator_flag);
        assert!(!spec.agent_safe);
        let inspector = NativeProcessInspector;
        let process = inspector.inspect(std::process::id())?;
        let unverified = identity::verify_local(
            PeerCredentials {
                uid: process.identity.uid,
                gid: process.gid,
                pid: None,
            },
            &inspector,
            &scope("box-b", process.identity.uid, &[]),
        )?;
        assert_eq!(
            external(&unverified).err().map(|failure| failure.code),
            Some("caller_unverified".into())
        );
        let roots = [ManagedRoot {
            process: process.identity.clone(),
            unit_id: "fixture-unit".into(),
            launch_id: "fixture-launch".into(),
            restrictions: Default::default(),
            known_descendants: Vec::new(),
        }];
        let managed = identity::verify_local(
            PeerCredentials {
                uid: process.identity.uid,
                gid: process.gid,
                pid: Some(process.identity.pid),
            },
            &inspector,
            &scope("box-b", process.identity.uid, &roots),
        )?;
        assert_eq!(
            external(&managed).err().map(|failure| failure.code),
            Some("operator_only".into())
        );
        Ok(())
    }
    #[test]
    fn revoke_accepts_a_deleted_checkout_under_an_existing_parent()
    -> Result<(), Box<dyn std::error::Error>> {
        let parent = std::env::temp_dir().canonicalize()?;
        let missing = parent
            .join(format!("airship-missing-checkout-{}", std::process::id()))
            .join("repo");
        assert_eq!(
            revoke_path(&missing).map_err(|failure| failure.message)?,
            missing
        );
        Ok(())
    }
}
