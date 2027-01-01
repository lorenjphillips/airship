use super::*;
use airship_engine::runtimes::claude::live::{self, IDLE_LIMIT, Overlay};
use std::{sync::Mutex, time::Instant};

const UNIT_LIMIT: usize = 256;

struct State {
    overlay: Overlay,
    shown: Arc<Value>,
    revision: u64,
    touched: Instant,
}

pub(in crate::service) struct Live {
    units: Mutex<(u64, BTreeMap<String, State>)>,
    changed: watch::Sender<()>,
}

impl Default for Live {
    fn default() -> Self {
        Self {
            units: Mutex::new((now() * 1000, BTreeMap::new())),
            changed: watch::channel(()).0,
        }
    }
}

impl State {
    fn settle(&mut self, now: Instant, last: &mut u64) -> bool {
        let shown = self.overlay.shown(now);
        let changed = shown != *self.shown;
        if changed {
            *last += 1;
            self.revision = *last;
            self.shown = Arc::new(shown);
        }
        changed
    }
}

fn empty() -> Arc<Value> {
    Arc::new(json!({"tools":[]}))
}

fn clock() -> Instant {
    tokio::time::Instant::now().into_std()
}

impl Live {
    fn change(&self, launch: &str, session: &str, apply: impl FnOnce(&mut Overlay, Instant)) {
        let Ok(mut units) = self.units.lock() else {
            return;
        };
        let now = clock();
        let (last, states) = &mut *units;
        states.retain(|id, state| id == launch || now - state.touched < IDLE_LIMIT);
        if states.len() >= UNIT_LIMIT
            && !states.contains_key(launch)
            && let Some(oldest) = states
                .iter()
                .min_by_key(|(_, state)| state.touched)
                .map(|(id, _)| id.clone())
        {
            states.remove(&oldest);
        }
        let state = states.entry(launch.into()).or_insert_with(|| State {
            overlay: Overlay::new(session),
            shown: empty(),
            revision: 0,
            touched: now,
        });
        if state.overlay.session() != session {
            state.overlay = Overlay::new(session);
        }
        state.touched = now;
        apply(&mut state.overlay, now);
        if state.settle(now, last) {
            self.changed.send_replace(());
        }
    }

    pub(in crate::service) fn commit(&self, launch: &str, session: &str, events: &[Value]) {
        if !events.is_empty() {
            self.change(launch, session, |overlay, _| overlay.commit(events));
        }
    }

    pub(super) fn end(&self, launch: &str, invocation: &Invocation) {
        if live::ends(text(invocation, "event"))
            && !dry_run(invocation)
            && let Some(payload) = invocation.options.get("stdin")
            && let Some(session) = payload["session_id"].as_str()
        {
            self.change(launch, session, |overlay, now| overlay.end(payload, now));
        }
    }

    fn current(&self, launch: &str, session: &str) -> (Arc<Value>, u64) {
        if let Ok(mut units) = self.units.lock() {
            let (last, states) = &mut *units;
            if let Some(state) = states.get_mut(launch)
                && state.overlay.session() == session
            {
                state.settle(clock(), last);
                return (state.shown.clone(), state.revision);
            }
        }
        (empty(), 0)
    }

    pub(in crate::service) fn view(&self, launch: &str, session: &str) -> Value {
        let (shown, revision) = self.current(launch, session);
        let mut view = Value::clone(&shown);
        view["revision"] = json!(revision);
        view
    }

    pub(in crate::service) async fn moved(&self, launch: &str, session: &str, known: u64) {
        let mut changes = self.changed.subscribe();
        while self.current(launch, session).1 == known && changes.changed().await.is_ok() {}
    }
}

pub(in crate::service) fn receive(
    service: &Service,
    caller: &VerifiedCaller,
    invocation: &Invocation,
) -> Option<Value> {
    let event = text(invocation, "event");
    if invocation.command != CommandId::Hook || !live::starts(event) {
        return None;
    }
    if caller.require_verified().is_ok()
        && let Principal::Unit { launch_id, .. } = caller.principal()
        && let Some(context) = &service.units
        && !dry_run(invocation)
        && invocation
            .options
            .get("launch_hint")
            .is_none_or(|hint| hint == launch_id)
        && let Some(payload) = invocation.options.get("stdin")
        && let Some(session) = payload["session_id"]
            .as_str()
            .filter(|session| airship_engine::runtimes::claude::session::valid_id(session))
    {
        let live = &context.observers.live;
        live.change(launch_id, session, |overlay, now| {
            overlay.update(event, payload, now);
        });
    }
    Some(Value::Null)
}
