pub(crate) enum RuntimeFailure {
    Hook,
    Observation,
}
pub(crate) fn record(failure: RuntimeFailure, error: &airship_protocol::public::ErrorRecord) {
    let component = match failure {
        RuntimeFailure::Hook => "runtime_hook",
        RuntimeFailure::Observation => "runtime_observation",
    };
    let code = if airship_protocol::public::ErrorRecord::registered(&error.code, "").is_some() {
        error.code.as_str()
    } else {
        "internal"
    };
    eprintln!(
        "{}",
        serde_json::json!({"component":component,"error":code})
    );
}
