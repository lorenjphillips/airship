use super::*;

pub(in crate::service) async fn dispatch(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
    key: Option<airship_protocol::ipc::RequestKey>,
    input: Option<&str>,
) -> ReplyResult {
    dispatch_secret(service, caller, invocation, key, input, None).await
}

pub(in crate::service) async fn dispatch_secret(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
    key: Option<airship_protocol::ipc::RequestKey>,
    input: Option<&str>,
    secret_input: Option<airship_protocol::ipc::SecretInput>,
) -> ReplyResult {
    dispatch_with(service, caller, invocation, key, input, secret_input, None).await
}

pub(in crate::service) async fn dispatch_watch(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
    cursor: &Value,
) -> ReplyResult {
    dispatch_with(service, caller, invocation, None, None, None, Some(cursor)).await
}

async fn dispatch_with(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
    key: Option<airship_protocol::ipc::RequestKey>,
    input: Option<&str>,
    secret_input: Option<airship_protocol::ipc::SecretInput>,
    watch_cursor: Option<&Value>,
) -> ReplyResult {
    if let Some(reply) = observations::live::receive(service, caller, invocation).await {
        return DispatchReply::from_result(Ok((reply, None)));
    }
    let result = boxed(|| {
        dispatch_inner(
            service,
            caller,
            invocation,
            key,
            input,
            secret_input,
            watch_cursor,
        )
    })
    .await
    .map_err(|failure| explain(caller, failure));
    let mut reply = DispatchReply::from_result(result)?;
    if framework_cmds::is_read(invocation.command) {
        let home = service.home.clone();
        let host = service.host.clone();
        let invocation = invocation.clone();
        reply.warnings = tokio::task::spawn_blocking(move || {
            framework_cmds::warnings(&home, &host, &invocation)
        })
        .await
        .map_err(|failure| error("internal", failure.to_string()))?;
    }
    if invocation.command == CommandId::AccountsSignOut {
        reply
            .warnings
            .extend(runtime_cmds::sign_out_warning(&reply.data));
    }
    Ok(reply)
}

pub(super) fn accepts_input(command: CommandId) -> bool {
    matches!(
        command,
        CommandId::InternalHostApply
            | CommandId::InternalLaneDone
            | CommandId::Evacuate
            | CommandId::Move
            | CommandId::MoveCheck
            | CommandId::InternalMoveCheckSource
    ) || airship_engine::transport::move_scope::is_host_operation(command)
}
