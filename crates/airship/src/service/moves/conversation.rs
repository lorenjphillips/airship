use super::*;
use moves::arrival;

pub(super) async fn withdraw(service: &Service, destination: &Record) -> Result<(), ErrorRecord> {
    let ran = destination.destination_launch.is_some();
    let vaults = ["arrival/unit", "arrival/session"]
        .map(|name| move_directory(service, &destination.binding.id, name));
    tokio::task::spawn_blocking(move || {
        vaults
            .into_iter()
            .map(|vault| arrival::undo(&vault?, ran).map_err(adapter_error))
            .fold(Ok(()), Result::and)
    })
    .await
    .map_err(|failure| error("internal", failure.to_string()))?
}
