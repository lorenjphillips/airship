use super::*;
use airship_engine::units::{Spec, worktree};

fn failure(failure: storage::Error) -> ErrorRecord {
    let code = if matches!(failure, storage::Error::InvalidRequest("worktree_exists")) {
        "already_exists"
    } else {
        "invalid_value"
    };
    let mut record = error(code, format!("Cannot plan worktree: {failure}"));
    record.hint = Some("Choose a committed repository, an unused --branch and unit name, and --base REF when origin/HEAD is unavailable.".into());
    record
}

pub(super) fn resolver_request(
    value: &Value,
    defaults: Option<&Value>,
) -> Result<Option<worktree::Request>, ErrorRecord> {
    if value.is_null() {
        return Ok(None);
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
    if flag(invocation, "worktree") || workspace.is_some() {
        let paths = context.launcher.paths.clone();
        let source = PathBuf::from(&spec.cwd);
        let name = name.to_owned();
        let request = workspace.unwrap_or_else(|| worktree::Request {
            base: invocation
                .arguments
                .get("base")
                .and_then(Value::as_str)
                .map(String::from),
            branch: invocation
                .arguments
                .get("branch")
                .and_then(Value::as_str)
                .map(String::from),
            ..worktree::Request::default()
        });
        let intent = tokio::task::spawn_blocking(move || {
            worktree::resolve_request(
                &paths,
                &name,
                &source,
                &request,
                &super::units::executable("git"),
            )
        })
        .await
        .map_err(|failure| error("internal", failure.to_string()))?
        .map_err(failure)?;
        spec.cwd = intent.path.display().to_string();
        spec.launch.cwd = spec.cwd.clone();
        if let Some(runner) = &mut spec.runner {
            runner.specification["worktree"] = json!({"path":intent.path,"branch":intent.branch,"base":intent.base,"detach":intent.detach});
            runner.specification["branch"] = json!(intent.branch);
            runner.specification["base"] = json!(intent.base);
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
            &json!({"base":"FETCH_HEAD","fetch":["refs/pull/27/head"]}),
            Some(&json!({"strategy":"worktree","detach":true})),
        )?
        .ok_or_else(|| error("internal", "missing workspace"))?;
        assert!(review.detach);
        assert_eq!(review.base.as_deref(), Some("FETCH_HEAD"));
        assert_eq!(review.fetch, ["refs/pull/27/head"]);
        let resolve = resolver_request(&json!({"base":"FETCH_HEAD","branch":"topic","detach":false,"fetch":["refs/pull/27/head"]}), Some(&json!({"detach":true})))?.ok_or_else(|| error("internal", "missing workspace"))?;
        assert!(!resolve.detach);
        assert_eq!(resolve.branch.as_deref(), Some("topic"));
        assert!(resolver_request(&Value::Null, None)?.is_none());
        for value in [
            json!("/tmp/foreign"),
            json!({"fetch":"refs/pull/27/head"}),
            json!({"base":7}),
            json!({"path":"/tmp/foreign"}),
        ] {
            assert!(resolver_request(&value, None).is_err());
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
