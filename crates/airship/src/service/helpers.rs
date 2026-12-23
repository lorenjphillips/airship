use super::*;
use airship_engine::{
    doctor::{Check, Level},
    host::probe,
};

pub(super) async fn remove(service: &Service) {
    if let Some(context) = &service.units {
        probe::remove_abandoned(&context.launcher.server, &context.launcher.paths).await;
    }
}

pub(super) async fn run(service: Arc<Service>) {
    let Some(context) = &service.units else {
        return;
    };
    let mut stop = service.stop.subscribe();
    loop {
        remove(&service).await;
        let dropped = probe::abandoned(&context.launcher.server);
        if let Left(_) = race(stop.wait_for(|stopped| *stopped), dropped).await {
            return;
        }
    }
}

pub(super) fn check(service: &Service) -> Option<Check> {
    let context = service.units.as_ref()?;
    let failure = probe::cleanup_failure(&context.launcher.server)?;
    Some(
        Check::new(
            "runtime.helpers",
            Level::Warn,
            "A finished runtime check may have left its terminal session behind",
        )
        .detail(failure)
        .remedy("close the session if it is still open; the next check retries the removal"),
    )
}
