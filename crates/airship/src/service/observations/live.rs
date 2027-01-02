use super::*;
use airship_engine::{
    delivery::transcript::Snapshot as Page,
    runtimes::claude::live::{self, IDLE_LIMIT, Overlay},
};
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

    pub(in crate::service) fn commit(&self, launch: &str, session: &str, read: &Page) {
        if !read.offsets.is_empty() {
            self.change(launch, session, |overlay, _| overlay.commit(read));
        }
    }

    pub(super) fn end(&self, launch: &str) {
        if let Ok(mut units) = self.units.lock()
            && let (last, states) = &mut *units
            && let Some(state) = states.get_mut(launch)
        {
            state.overlay.end();
            if state.settle(clock(), last) {
                self.changed.send_replace(());
            }
        }
    }

    pub(super) fn retain(&self, active: &BTreeSet<&str>) {
        if let Ok(mut units) = self.units.lock() {
            let (now, held) = (clock(), units.1.len());
            units.1.retain(|launch, state| {
                active.contains(launch.as_str()) && now - state.touched < IDLE_LIMIT
            });
            if units.1.len() < held {
                self.changed.send_replace(());
            }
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

async fn sender<'a>(
    service: &'a Service,
    caller: &'a VerifiedCaller,
    invocation: &Invocation,
) -> Option<(&'a Live, &'a str)> {
    let Principal::Unit {
        origin_host,
        unit_id,
        launch_id,
    } = caller.principal()
    else {
        return None;
    };
    let evidence = caller.verification_evidence();
    let hint = invocation.options.get("launch_hint");
    if !matches!(evidence, identity::VerificationEvidence::Local(_))
        || origin_host != &service.host
        || hint.is_some_and(|hint| hint != launch_id)
    {
        return None;
    }
    let context = service.units.as_ref()?;
    let runtime = text(invocation, "runtime");
    let reports = |snapshot: &airship_engine::units::Snapshot| {
        let unit = hooks::open_unit(snapshot, unit_id, launch_id)?;
        let adapter = context.read_adapters.get(runtime);
        Some(unit.spec.runtime == runtime && adapter.is_some_and(|found| found.live_detail()))
    };
    let known = match units::cached(service)
        .await
        .and_then(|snapshot| reports(&snapshot))
    {
        Some(known) => known,
        None => reports(&*units::snapshot(service).await.ok()?)?,
    };
    known.then_some((&context.observers.live, launch_id))
}

pub(in crate::service) async fn receive(
    service: &Service,
    caller: &VerifiedCaller,
    invocation: &Invocation,
) -> Option<Value> {
    if invocation.command != CommandId::Hook || !live::starts(text(invocation, "event")) {
        return None;
    }
    if !dry_run(invocation)
        && let Some(payload) = invocation.options.get("stdin")
        && let Some(session) = payload["session_id"]
            .as_str()
            .filter(|session| airship_engine::runtimes::claude::session::valid_id(session))
        && let Some((live, launch)) = sender(service, caller, invocation).await
    {
        live.change(launch, session, |overlay, now| overlay.start(payload, now));
    }
    Some(Value::Null)
}
