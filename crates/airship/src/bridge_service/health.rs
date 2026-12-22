use super::*;
use std::sync::Mutex;

struct Peer {
    reachable: bool,
    since: u64,
    checked: u64,
    failure: Option<ErrorRecord>,
}

static PEERS: Mutex<BTreeMap<(PathBuf, String), Peer>> = Mutex::new(BTreeMap::new());

pub(in crate::service) fn record(home: &Path, host: &str, failure: Option<&ErrorRecord>) {
    let Ok(mut peers) = PEERS.lock() else {
        return;
    };
    let checked = now();
    let reachable = failure.is_none();
    let peer = peers
        .entry((home.to_owned(), host.to_owned()))
        .or_insert(Peer {
            reachable,
            since: checked,
            checked,
            failure: None,
        });
    if peer.reachable != reachable {
        peer.since = checked;
    }
    peer.reachable = reachable;
    peer.checked = checked;
    peer.failure = failure.cloned();
}

pub(in crate::service) async fn retry_now(service: &Service, host: &str) {
    if let Ok(context) = context(service).await
        && let Ok(peer) = context.trust.enrollment(host)
    {
        context.pool.retry_peer(&peer.endpoint.identity).await;
    }
}

pub(in crate::service) fn reached_since(home: &Path, host: &str, since: u64) -> bool {
    PEERS.lock().is_ok_and(|peers| {
        peers
            .get(&(home.to_owned(), host.to_owned()))
            .is_some_and(|peer| peer.reachable && peer.checked >= since)
    })
}

pub(in crate::service) fn observe<T>(
    home: &Path,
    host: &str,
    result: Result<T, ErrorRecord>,
) -> Result<T, ErrorRecord> {
    match &result {
        Ok(_) => record(home, host, None),
        Err(failure)
            if failure.kind == airship_protocol::errors::ExitKind::Unreachable
                || failure.code == "host_not_found" =>
        {
            record(home, host, Some(failure))
        }
        Err(_) => {}
    }
    result
}

pub(in crate::service) fn peers(home: &Path) -> Value {
    let Ok(peers) = PEERS.lock() else {
        return json!([]);
    };
    peers
        .iter()
        .filter(|((owner, _), _)| owner == home)
        .map(|((_, host), peer)| {
            json!({
                "host": host,
                "reachable": peer.reachable,
                "since": peer.since,
                "checked": peer.checked,
                "error": peer.failure.as_ref().map(|failure| json!({"code": failure.code, "message": failure.message})),
            })
        })
        .collect()
}
