use super::*;
use airship_engine::repos::{self, Request};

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
                Err(_) => (
                    directory
                        .canonicalize()
                        .map_err(|failure| error("invalid_value", failure.to_string()))?,
                    None,
                ),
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
