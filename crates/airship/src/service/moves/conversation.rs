use super::*;
use moves::arrival;

pub(super) async fn withdraw(service: &Service, id: &str) -> Result<(), ErrorRecord> {
    let vaults = [
        move_directory(service, id, "arrival/unit")?,
        move_directory(service, id, "arrival/session")?,
    ];
    tokio::task::spawn_blocking(move || {
        for vault in vaults {
            arrival::undo(&vault).map_err(adapter_error)?;
        }
        Ok(())
    })
    .await
    .map_err(|failure| error("internal", failure.to_string()))?
}
