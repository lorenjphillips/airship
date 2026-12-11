use super::*;
use airship_engine::units::{Spec, worktree};

fn failure(failure: storage::Error) -> ErrorRecord {
    let code = if matches!(failure, storage::Error::InvalidRequest("worktree_exists")) {
        "already_exists"
    } else {
        "invalid_value"
    };
    let mut record = error(code, format!("Cannot plan worktree: {failure}"));
    record.hint = Some("Run from a committed clone whose origin names its default branch, choose an unused branch and unit name, close the unit holding that branch, or pass --base REF when origin/HEAD is unavailable.".into());
    record
}

fn slug(reference: &str, fallback: &str) -> String {
    let mut slug = String::new();
    for character in reference.chars() {
        if character.is_ascii_alphanumeric() || character == '_' {
            slug.push(character.to_ascii_lowercase());
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let slug = slug
        .chars()
        .take(24)
        .collect::<String>()
        .trim_end_matches(['-', '_'])
        .trim_start_matches('_')
        .to_owned();
    if slug.is_empty() {
        fallback.to_owned()
    } else {
        slug
    }
}

pub(super) fn role_context(role: &str, reference: &str, vars: &Value) -> Value {
    json!({"role":role,"ref":reference,"slug":slug(reference, role),"vars":vars})
}

fn role_request(
    defaults: &Value,
    context: &Value,
) -> Result<Option<worktree::Request>, ErrorRecord> {
    if defaults["strategy"] != "worktree" {
        return Ok(None);
    }
    let invalid = |message: String| {
        error(
            "framework_hook_failed",
            format!("Invalid role workspace: {message}"),
        )
    };
    let field = |key: &str| match &defaults[key] {
        Value::Null => Ok(None),
        Value::String(value) => airship_engine::framework::render(value, context)
            .map(Some)
            .map_err(|failure| invalid(failure.message)),
        _ => Err(invalid(format!("{key} must be a string"))),
    };
    let reuse = match field("reuse")?.as_deref() {
        None => false,
        Some("branch") => true,
        Some(other) => return Err(invalid(format!("unsupported reuse {other}"))),
    };
    Ok(Some(worktree::Request::role(
        field("base")?,
        field("branch")?,
        defaults["detach"].as_bool().unwrap_or(false),
        reuse,
    )))
}

pub(super) fn resolver_request(
    value: &Value,
    defaults: Option<&Value>,
    lane: Option<&Value>,
) -> Result<Option<worktree::Request>, ErrorRecord> {
    if value.is_null() {
        return match (defaults, lane) {
            (Some(defaults), Some(context)) => role_request(defaults, context),
            _ => Ok(None),
        };
    }
    let mut request: worktree::Request =
        serde_json::from_value(value.clone()).map_err(|failure| {
            error(
                "framework_hook_failed",
                format!("Invalid resolver workspace: {failure}"),
            )
        })?;
    if value.get("detach").is_none() {
        request.detach = defaults
            .and_then(|value| value["detach"].as_bool())
            .unwrap_or(false);
    }
    Ok(Some(request))
}

pub(super) async fn fetch(
    service: &Service,
    name: &str,
    spec: &Spec,
    mut request: worktree::Request,
) -> Result<worktree::Request, ErrorRecord> {
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context unavailable"))?;
    let paths = context.launcher.paths.clone();
    let source = PathBuf::from(&spec.cwd);
    let name = name.to_owned();
    tokio::task::spawn_blocking(move || {
        worktree::fetch(
            &paths,
            &name,
            &source,
            &mut request,
            &super::units::executable("git"),
        )
        .map(|()| request)
    })
    .await
    .map_err(|failure| error("internal", failure.to_string()))?
    .map_err(failure)
}

pub(super) async fn resolve(
    service: &Service,
    invocation: &Invocation,
    name: &str,
    spec: &mut Spec,
    workspace: Option<worktree::Request>,
) -> Result<(), ErrorRecord> {
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context unavailable"))?;
    let disposable = workspace.is_some();
    if flag(invocation, "worktree") || disposable {
        let paths = context.launcher.paths.clone();
        let source = PathBuf::from(&spec.cwd);
        let name = name.to_owned();
        let argument = |key: &str| {
            invocation
                .arguments
                .get(key)
                .and_then(Value::as_str)
                .map(String::from)
        };
        let (base, branch) = (argument("base"), argument("branch"));
        let mut intent = tokio::task::spawn_blocking(move || {
            let git = super::units::executable("git");
            match workspace {
                Some(request) => worktree::resolve_request(&paths, &name, &source, &request, &git),
                None => worktree::resolve(
                    &paths,
                    &name,
                    &source,
                    base.as_deref(),
                    branch.as_deref(),
                    &git,
                ),
            }
        })
        .await
        .map_err(|failure| error("internal", failure.to_string()))?
        .map_err(failure)?;
        intent.disposable = disposable;
        spec.cwd = intent.path.display().to_string();
        spec.launch.cwd = spec.cwd.clone();
        if let Some(runner) = &mut spec.runner {
            runner.specification["worktree"] = json!({
                "path": intent.path,
                "branch": intent.branch,
                "head": intent.base,
                "detach": intent.detach,
            });
            runner.specification["branch"] = json!(intent.branch);
            runner.specification["base"] = json!(intent.runner_base());
        }
        spec.worktree = Some(intent);
        return Ok(());
    }
    if flag(invocation, "allow_shared_worktree") {
        return Ok(());
    }
    let snapshot = super::units::snapshot(service).await?;
    if !snapshot.units.iter().any(|unit| {
        unit.closed.is_none() && unit.phase == "live" && worktree::owned_path(&unit.spec).is_some()
    }) {
        return Ok(());
    }
    let server = context.launcher.server.clone();
    let cwd = PathBuf::from(&spec.cwd);
    let owner = tokio::task::spawn_blocking(move || {
        let panes = server
            .read()
            .panes()
            .map_err(|failure| error("busy", failure.to_string()))?;
        let live = snapshot
            .units
            .iter()
            .filter(|unit| {
                let root = snapshot
                    .launches
                    .iter()
                    .find(|launch| launch.id == unit.launch_id && launch.phase == "released")
                    .and_then(|launch| launch.root.as_ref())
                    .and_then(|root| root.managed().ok());
                root.is_some_and(|root| {
                    panes.iter().any(|pane| {
                        Some(&pane.id) == unit.pane.as_ref()
                            && pane.unit == unit.name
                            && pane.launch == unit.launch_id
                            && !pane.dead
                            && server.process_matches(pane, &root.process)
                    })
                })
            })
            .map(|unit| unit.id.clone())
            .collect::<Vec<_>>();
        worktree::sharing_owner(&cwd, &snapshot.units, &live)
            .map(|owner| owner.map(|owner| format!("{}:{}", owner.host, owner.name)))
            .map_err(|failure| error("invalid_value", failure.to_string()))
    })
    .await
    .map_err(|failure| error("internal", failure.to_string()))??;
    if let Some(owner) = owner {
        let mut failure = error(
            "worktree_in_use",
            format!("The launch directory is inside the worktree owned by {owner}."),
        );
        failure.hint = Some("Choose another directory or use --allow-shared-worktree.".into());
        failure.details = json!({"owner":owner,"cwd":spec.cwd});
        return Err(failure);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolver_workspace_merges_detach_without_losing_pr_fields() -> Result<(), ErrorRecord> {
        let review = resolver_request(
            &json!({"base":"FETCH_HEAD","fetch":["refs/pull/27/head"],"compare":"main"}),
            Some(&json!({"strategy":"worktree","detach":true})),
            None,
        )?
        .ok_or_else(|| error("internal", "missing workspace"))?;
        assert!(review.detach);
        assert_eq!(review.base.as_deref(), Some("FETCH_HEAD"));
        assert_eq!(review.fetch, ["refs/pull/27/head"]);
        assert_eq!(review.compare.as_deref(), Some("main"));
        let resolve = resolver_request(&json!({"base":"FETCH_HEAD","branch":"topic","detach":false,"fetch":["refs/pull/27/head"]}), Some(&json!({"detach":true})), None)?.ok_or_else(|| error("internal", "missing workspace"))?;
        assert!(!resolve.detach);
        assert_eq!(resolve.branch.as_deref(), Some("topic"));
        assert!(resolver_request(&Value::Null, None, None)?.is_none());
        for value in [
            json!("/tmp/foreign"),
            json!({"fetch":"refs/pull/27/head"}),
            json!({"base":7}),
            json!({"path":"/tmp/foreign"}),
        ] {
            assert!(resolver_request(&value, None, None).is_err());
        }
        Ok(())
    }

    #[test]
    fn lane_roles_request_their_declared_worktree() -> Result<(), ErrorRecord> {
        let build = json!({"strategy":"worktree","base":"@default","branch":"airship/build-{{slug}}","reuse":"branch"});
        let context = role_context("build", "Fix the ~flaky~ Test!", &json!({"title":"x"}));
        let request = resolver_request(&Value::Null, Some(&build), Some(&context))?
            .ok_or_else(|| error("internal", "missing workspace"))?;
        assert_eq!(
            request.branch.as_deref(),
            Some("airship/build-fix-the-flaky-test")
        );
        assert_eq!(request.base.as_deref(), Some("@default"));
        assert!(request.reuse && !request.detach);
        let issue = role_context("build", "35", &Value::Null);
        let request = resolver_request(&Value::Null, Some(&build), Some(&issue))?
            .ok_or_else(|| error("internal", "missing workspace"))?;
        assert_eq!(request.branch.as_deref(), Some("airship/build-35"));
        let gate = json!({"strategy":"worktree","base":"@default","detach":true});
        let request = resolver_request(
            &Value::Null,
            Some(&gate),
            Some(&role_context("gate", "", &Value::Null)),
        )?
        .ok_or_else(|| error("internal", "missing workspace"))?;
        assert!(request.detach && request.branch.is_none());
        assert!(resolver_request(&Value::Null, Some(&build), None)?.is_none());
        assert!(
            resolver_request(
                &Value::Null,
                Some(&json!({"strategy":"caller"})),
                Some(&context)
            )?
            .is_none()
        );
        for invalid in [
            json!({"strategy":"worktree","reuse":"always"}),
            json!({"strategy":"worktree","branch":"{{missing}}"}),
            json!({"strategy":"worktree","base":7}),
        ] {
            assert!(resolver_request(&Value::Null, Some(&invalid), Some(&context)).is_err());
        }
        Ok(())
    }

    #[test]
    fn delegated_start_retains_workspace_flags() -> Result<(), ErrorRecord> {
        let invocation = Invocation {
            command: CommandId::Start,
            arguments: json!({"name":"worker","cwd":"/fixture/destination/project","worktree":true,
                "allow_shared_worktree":true,"base":"refs/heads/main","branch":"feature/work"})
            .as_object()
            .cloned()
            .unwrap_or_default(),
            options: json!({"host":"box-b","dry_run":true})
                .as_object()
                .cloned()
                .unwrap_or_default(),
        };
        let checked = crate::cli::validate_invocation(&invocation)?;
        for key in ["cwd", "worktree", "allow_shared_worktree", "base", "branch"] {
            assert_eq!(checked.arguments[key], invocation.arguments[key]);
        }
        assert_eq!(checked.options["host"], "box-b");
        assert_eq!(checked.options["dry_run"], true);
        Ok(())
    }
}
