use crate::inspector::NativeProcessInspector;
use crate::service::{admit_run, error, storage_error};
use airship_engine::{host::process::ProcessInspector, migrate};
use airship_protocol::{CommandId, ipc::Invocation, public::ErrorRecord};
use serde_json::{Value, json};
use std::path::Path;

pub(crate) fn run(home: &Path, host: &str, invocation: Invocation) -> Result<Value, ErrorRecord> {
    let uid = NativeProcessInspector
        .inspect(std::process::id())
        .map_err(|failure| error("caller_unverified", failure.to_string()))?
        .identity
        .uid;
    match invocation.command {
        CommandId::MigrateCheck => serde_json::to_value(migrate::check(home, uid))
            .map_err(|failure| error("internal", failure.to_string())),
        CommandId::MigrateStatus => migrate::status(home, uid).map_err(storage_error),
        CommandId::MigrateApply | CommandId::MigrateAbort | CommandId::RepairOperationTotals => {
            if invocation.arguments.get("operator") != Some(&Value::Bool(true)) {
                return Err(error(
                    "operator_flag_required",
                    "offline writes require --operator",
                ));
            }
            let own = admit_run(home, host, &NativeProcessInspector)?;
            if invocation.command == CommandId::RepairOperationTotals {
                return airship_engine::storage::repair_operation_totals(home, own.identity.uid)
                    .map(|generations| json!({"generations": generations}))
                    .map_err(storage_error);
            }
            if invocation.command == CommandId::MigrateAbort {
                return migrate::abort(home, own.identity.uid).map_err(storage_error);
            }
            let report = migrate::check(home, own.identity.uid);
            if !report.eligible {
                let mut failure = error(
                    "migration_blocked",
                    "offline migration prerequisites are not verified",
                );
                failure.details = json!({"blockers":report.blockers,"plan":report.plan});
                return Err(failure);
            }
            migrate::apply(home, own.identity.uid, host).map_err(|failure| {
                if matches!(failure, airship_engine::storage::Error::MigrationRequired) {
                    error("migration_blocked", "migration input, maintenance evidence or generation changed; rerun migrate check and inspect migrate status")
                } else {
                    storage_error(failure)
                }
            })
        }
        _ => Err(error("invalid_value", "not an offline migration command")),
    }
}
