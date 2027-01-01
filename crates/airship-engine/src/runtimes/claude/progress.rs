use std::{
    collections::{BTreeMap, VecDeque},
    fs::{File, Metadata},
    io::{BufRead, BufReader, Read, Seek, SeekFrom},
    os::unix::fs::MetadataExt,
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime},
};

use serde_json::{Value, json};

use super::{
    string, text,
    transcript::{Parser, tagged, tool_title},
    usage::epoch,
};
use crate::{
    delivery::transcript::{BUDGET, LARGEST, LINE, PENDING, Snapshot, cap, projection::event_at},
    operations::hash,
    runtimes::ReadAdapter,
};

const IDLE_SESSIONS: usize = 8;
const SESSIONS: usize = 64;
const RECENT: Duration = Duration::from_secs(60);
const FOLLOWED: usize = 32;
const TASKS: usize = 256;
const SETTLED: Duration = Duration::from_secs(2);
const NOTICES: usize = 128;
const LISTED: usize = 4096;
const META: u64 = 64 * 1024;
const PRINT: usize = 8;
pub(crate) const MARK: &str = ".agents-";

type Cached = (String, Instant, Arc<Mutex<Live>>);

static LIVE: Mutex<VecDeque<Cached>> = Mutex::new(VecDeque::new());

struct Budget(u64, Instant);

#[derive(Default)]
struct Tail {
    identity: Option<(u64, u64)>,
    offset: u64,
    skipping: bool,
}

impl Tail {
    fn starting(offset: u64) -> Self {
        Self {
            offset: offset.saturating_sub(1),
            skipping: offset > 0,
            identity: None,
        }
    }

    fn replaced(&self, metadata: &Metadata) -> bool {
        self.offset > metadata.len()
            || self
                .identity
                .is_some_and(|old| old != (metadata.dev(), metadata.ino()))
    }

    fn advance(
        &mut self,
        file: &File,
        budget: &mut Budget,
        mut feed: impl FnMut(&Value, u64),
    ) -> std::io::Result<bool> {
        let metadata = file.metadata()?;
        self.identity = Some((metadata.dev(), metadata.ino()));
        let mut reader = BufReader::with_capacity(64 * 1024, file);
        reader.seek(SeekFrom::Start(self.offset))?;
        let mut line = Vec::new();
        while self.offset < metadata.len() {
            if budget.0 == 0 || Instant::now() >= budget.1 {
                return Ok(false);
            }
            line.clear();
            let count = (&mut reader).take(LINE).read_until(b'\n', &mut line)? as u64;
            let complete = line.last() == Some(&b'\n');
            if count == 0 || (!complete && !self.skipping && count < LINE) {
                break;
            }
            if complete
                && !self.skipping
                && let Ok(record) = serde_json::from_slice(&line)
            {
                feed(&record, self.offset);
            }
            self.skipping = !complete;
            self.offset += count;
            budget.0 = budget.0.saturating_sub(count);
        }
        Ok(true)
    }
}

#[derive(Default)]
struct Agent {
    tail: Tail,
    ready: bool,
    steps: u64,
    latest: Option<String>,
    status: &'static str,
    at: f64,
}

impl Agent {
    fn refresh(&mut self, path: &Path, budget: &mut Budget) -> std::io::Result<bool> {
        let file = File::open(path)?;
        if self.tail.replaced(&file.metadata()?) {
            *self = Self::default();
        }
        let mut tail = std::mem::take(&mut self.tail);
        let ready = tail.advance(&file, budget, |record, _| self.observe(record));
        self.tail = tail;
        ready
    }

    fn observe(&mut self, record: &Value) {
        let kind = string(&record["type"]);
        if record["isSidechain"] != true || !["user", "assistant"].contains(&kind) {
            return;
        }
        self.at = epoch(&record["timestamp"]).unwrap_or(self.at);
        let message = &record["message"];
        self.status = match message["stop_reason"].as_str() {
            _ if interruption(record) => "interrupted",
            _ if record["isApiErrorMessage"] == true => "error",
            None | Some("tool_use" | "pause_turn") => "running",
            Some(_) => "ok",
        };
        for block in message["content"].as_array().into_iter().flatten() {
            if block["type"] == "tool_use" {
                let mut title = json!(tool_title(
                    block["name"].as_str().unwrap_or("tool"),
                    &block["input"]
                ));
                cap(&mut title, 1024);
                self.steps += 1;
                self.latest = title.as_str().map(str::to_owned);
                self.status = "running";
            }
        }
    }
}

struct Task {
    id: String,
    start: u64,
    last: u64,
    status: String,
    yielded: bool,
}

struct Live {
    session: String,
    widest: bool,
    scanned: Option<SystemTime>,
    unread: bool,
    tail: Tail,
    parser: Parser,
    prompted: bool,
    output: u64,
    message: (String, u64),
    tasks: VecDeque<Task>,
    ended: VecDeque<(String, f64, &'static str)>,
    links: BTreeMap<String, String>,
    agents: BTreeMap<String, Agent>,
}

fn interruption(record: &Value) -> bool {
    let content = &record["message"]["content"];
    let marker = |value: &Value| string(value).starts_with("[Request interrupted");
    record["type"] == "user"
        && (marker(content)
            || content
                .as_array()
                .into_iter()
                .flatten()
                .any(|block| marker(&block["text"])))
}

fn prompt(record: &Value) -> bool {
    let content = &record["message"]["content"];
    record["type"] == "user"
        && record["isMeta"] != true
        && record["isSidechain"] != true
        && record["isCompactSummary"] != true
        && matches!(record["origin"]["kind"].as_str(), None | Some("human"))
        && !interruption(record)
        && content
            .as_array()
            .is_none_or(|blocks| blocks.iter().all(|block| block["type"] != "tool_result"))
}

impl Live {
    fn starting(session: &str, length: u64, window: u64) -> Self {
        Self {
            session: session.into(),
            widest: window >= length.min(LARGEST),
            scanned: None,
            unread: false,
            tail: Tail::starting(length.saturating_sub(window)),
            parser: Parser::for_transcript(session),
            prompted: false,
            output: 0,
            message: Default::default(),
            tasks: VecDeque::new(),
            ended: VecDeque::new(),
            links: BTreeMap::new(),
            agents: BTreeMap::new(),
        }
    }

    fn refresh(&mut self, path: &Path, fresh: bool, deadline: Instant) -> std::io::Result<bool> {
        let file = File::open(path)?;
        let metadata = file.metadata()?;
        let length = metadata.len();
        let current = self.tail.identity.is_some()
            && !fresh
            && !self.tail.replaced(&metadata)
            && length - self.tail.offset <= LARGEST;
        if !current {
            *self = Self::starting(&self.session, length, PENDING);
        }
        let mut ready = self.advance(&file, deadline)?;
        if ready && !self.prompted && !self.widest {
            *self = Self::starting(&self.session, length, LARGEST);
            ready = self.advance(&file, deadline)?;
        }
        Ok(ready)
    }

    fn advance(&mut self, file: &File, deadline: Instant) -> std::io::Result<bool> {
        let mut budget = Budget(LARGEST, deadline);
        let mut tail = std::mem::take(&mut self.tail);
        let ready = tail.advance(file, &mut budget, |record, offset| {
            self.observe(record, offset);
        });
        self.tail = tail;
        ready
    }

    fn observe(&mut self, record: &Value, offset: u64) {
        if record
            .get("sessionId")
            .is_some_and(|id| id.as_str() != Some(&self.session))
        {
            return;
        }
        for source in [record, &record["attachment"]] {
            if source["origin"]["kind"] == "task-notification" {
                let body = [&source["message"]["content"], &source["prompt"]].map(text);
                self.notified(&body.concat(), epoch(&record["timestamp"]).unwrap_or(0.0));
            }
        }
        let queued = ReadAdapter::Claude.turn_record(record);
        if prompt(queued.as_ref().unwrap_or(record)) {
            self.prompted = true;
            self.output = 0;
            self.message = Default::default();
        }
        self.count(record);
        for event in self.parser.feed(record, offset) {
            let Some(tool) = event.tool.filter(|tool| tool["category"] == "task") else {
                continue;
            };
            let status = string(&tool["status"]).to_owned();
            if let Some(task) = self.tasks.iter_mut().find(|task| task.id == event.id) {
                task.last = offset;
                task.status = status;
                continue;
            }
            self.tasks.push_back(Task {
                id: event.id,
                start: offset,
                last: offset,
                status,
                yielded: false,
            });
        }
        while self.tasks.len() > TASKS {
            let mut tasks = self.tasks.iter();
            let yielded = tasks.position(|task| self.yielded(task));
            let settled = || self.tasks.iter().position(|task| !self.active(task));
            self.tasks.remove(yielded.or_else(settled).unwrap_or(0));
        }
        self.parser.index_checkpoint();
    }

    fn notified(&mut self, body: &str, at: f64) {
        for notice in body.split("<task-notification>") {
            let status = match tagged(notice, "status") {
                Some("completed") => "ok",
                Some("failed") => "error",
                Some("killed" | "stopped") => "interrupted",
                _ => continue,
            };
            if let Some(agent) = tagged(notice, "task-id").filter(|id| id.len() <= 64) {
                self.ended.push_back((agent.into(), at, status));
            }
        }
        let excess = self.ended.len().saturating_sub(NOTICES);
        self.ended.drain(..excess);
    }

    fn count(&mut self, record: &Value) {
        let message = &record["message"];
        let Some(output) = message["usage"]["output_tokens"].as_u64() else {
            return;
        };
        if record["type"] != "assistant" || record["isSidechain"] == true {
            return;
        }
        let id = message["id"].as_str().or_else(|| record["uuid"].as_str());
        let key = hash(format!("{}\0{id:?}", string(&record["requestId"])).as_bytes());
        if self.message.0 != key {
            self.message = (key, 0);
        }
        let added = output.saturating_sub(self.message.1);
        self.message.1 += added;
        self.output = self.output.saturating_add(added);
    }

    fn link(&mut self, directory: &Path, deadline: Instant) {
        let changed = std::fs::metadata(directory).and_then(|found| found.modified());
        let Ok(changed) = changed else {
            return;
        };
        if self.scanned == Some(changed) {
            return;
        }
        let Ok(entries) = std::fs::read_dir(directory) else {
            return;
        };
        for entry in entries.take(LISTED).flatten() {
            if Instant::now() >= deadline {
                self.unread = true;
                return;
            }
            let name = entry.file_name();
            let Some(agent) = name
                .to_str()
                .and_then(|name| name.strip_prefix("agent-")?.strip_suffix(".meta.json"))
            else {
                continue;
            };
            if self.links.values().any(|known| known == agent) {
                continue;
            }
            let meta = File::open(entry.path())
                .ok()
                .and_then(|file| serde_json::from_reader::<_, Value>(file.take(META)).ok());
            if let Some(call) = meta.as_ref().and_then(|meta| meta["toolUseId"].as_str()) {
                let id = self.parser.tool_event_id(call);
                self.links.insert(id, agent.into());
            }
        }
        self.scanned = Some(changed).filter(|at| at.elapsed().is_ok_and(|age| age >= SETTLED));
    }

    fn follow(&mut self, path: &Path, wanted: &[String], budget: &mut Budget) {
        let directory = path.with_extension("").join("subagents");
        if wanted.iter().any(|id| !self.links.contains_key(id)) {
            self.link(&directory, budget.1);
        }
        for id in wanted {
            let Some(name) = self.links.get(id) else {
                continue;
            };
            let agent = self.agents.entry(id.clone()).or_default();
            let source = directory.join(format!("agent-{name}.jsonl"));
            let read = agent.refresh(&source, budget);
            self.unread |= matches!(read, Ok(false));
            agent.ready = read.unwrap_or(false);
        }
    }

    fn active(&self, task: &Task) -> bool {
        match self.status(&task.id, &task.status) {
            Some(status) => status == "running",
            None => self.unread || task.status == "running",
        }
    }

    fn yielded(&self, task: &Task) -> bool {
        let agent = self.agents.get(&task.id);
        task.yielded && agent.is_some_and(|agent| agent.ready && agent.status != "running")
    }

    fn trim(&mut self, wanted: &[String]) {
        let mut tasks = std::mem::take(&mut self.tasks);
        tasks.retain_mut(|task| {
            task.yielded = !wanted.contains(&task.id);
            if !task.yielded {
                return true;
            }
            let status = self.status(&task.id, &task.status);
            let Some(status) = status.filter(|status| *status != "running") else {
                return false;
            };
            if let Some(agent) = self.agents.get_mut(&task.id) {
                agent.status = status;
            }
            true
        });
        self.tasks = tasks;
    }

    fn followed(&self) -> Vec<String> {
        let mut kept: Vec<_> = self.tasks.iter().collect();
        kept.retain(|task| !self.yielded(task));
        let mut excess = kept.len().saturating_sub(FOLLOWED);
        kept.retain(|task| {
            let dropped = excess > 0 && !self.active(task);
            excess -= usize::from(dropped);
            !dropped
        });
        let kept = kept.into_iter().skip(excess);
        kept.map(|task| task.id.clone()).collect()
    }

    fn status(&self, id: &str, call: &str) -> Option<&'static str> {
        let agent = self.agents.get(id).filter(|agent| agent.ready)?;
        if agent.status != "running" {
            return Some(agent.status).filter(|status| !status.is_empty());
        }
        let name = self.links.get(id);
        let mut notices = self.ended.iter().rev();
        let ended = notices.find(|notice| Some(&notice.0) == name);
        Some(match (ended, call) {
            (Some((_, at, status)), _) if *at >= agent.at => status,
            (_, "error") => "error",
            (_, "interrupted") => "interrupted",
            _ => "running",
        })
    }

    fn progress(&self, id: &str, call: &str) -> Option<Value> {
        let status = self.status(id, call)?;
        let agent = self.agents.get(id)?;
        let mut progress = json!({"steps":agent.steps,"status":status});
        if let Some(latest) = &agent.latest {
            progress["latest"] = json!(latest);
        }
        Some(progress)
    }
}

fn live(path: &Path, session: &str) -> Option<Arc<Mutex<Live>>> {
    let key = hash(format!("{session}\0{}", path.display()).as_bytes());
    let mut sessions = LIVE.lock().ok()?;
    let found = sessions.iter().position(|(known, ..)| *known == key);
    let shared = match found.and_then(|index| sessions.remove(index)) {
        Some((.., shared)) => shared,
        None => Arc::new(Mutex::new(Live::starting(session, 0, PENDING))),
    };
    let now = Instant::now();
    sessions.push_back((key, now, shared.clone()));
    while sessions.len() > SESSIONS
        || (sessions.len() > IDLE_SESSIONS && now.duration_since(sessions[0].1) > RECENT)
    {
        sessions.pop_front();
    }
    Some(shared)
}

fn print(value: &str) -> String {
    hash(value.as_bytes()).chars().take(PRINT).collect()
}

fn reported<'a>(seen: Option<&'a str>, id: &str) -> Option<&'a str> {
    let key = print(id);
    seen?
        .split('-')
        .find_map(|entry| entry.strip_prefix(key.as_str()))
}

fn task_row(event: &Value) -> Option<(String, String)> {
    (event["tool"]["category"] == "task").then(|| {
        let id = string(&event["id"]).to_owned();
        (id, string(&event["tool"]["status"]).to_owned())
    })
}

pub(crate) fn attach(
    path: &Path,
    session: &str,
    seen: Option<&str>,
    snapshot: &mut Snapshot,
) -> Option<()> {
    let rows: Vec<_> = snapshot.events.iter().filter_map(task_row).collect();
    let current = snapshot.cursor.is_some();
    if !current && rows.is_empty() {
        return None;
    }
    let live = live(path, session)?;
    let mut live = live.lock().ok()?;
    let deadline = snapshot.started + BUDGET;
    let seen = seen.filter(|_| !snapshot.reset);
    let ready = live.refresh(path, snapshot.reset, deadline).ok()?;
    if current && ready && live.prompted {
        snapshot.turn_output_tokens = Some(live.output);
    }
    let mut budget = Budget(PENDING, deadline);
    let mut wanted = Vec::new();
    live.unread = false;
    if current {
        let tasks: Vec<_> = live
            .tasks
            .iter()
            .rev()
            .filter(|task| !live.yielded(task))
            .map(|task| task.id.clone())
            .collect();
        live.follow(path, &tasks, &mut budget);
        wanted = live.followed();
    }
    let tasks = wanted.len();
    for (id, _) in rows.iter().rev() {
        if wanted.len() < FOLLOWED && !wanted.contains(id) {
            wanted.push(id.clone());
        }
    }
    live.follow(path, &wanted[tasks..], &mut budget);
    for event in &mut snapshot.events {
        if let Some((id, status)) = task_row(event)
            && (wanted.contains(&id) || reported(seen, &id).is_some())
            && let Some(progress) = live.progress(&id, &status)
        {
            event["tool"]["progress"] = progress;
        }
    }
    if current {
        updates(path, session, (&live, &wanted), seen, snapshot);
        if ready && !live.unread {
            live.trim(&wanted);
        }
    }
    let Live { tasks, agents, .. } = &mut *live;
    agents.retain(|id, _| wanted.contains(id) || tasks.iter().any(|task| task.id == *id));
    Some(())
}

fn updates(
    path: &Path,
    session: &str,
    (live, wanted): (&Live, &[String]),
    seen: Option<&str>,
    snapshot: &mut Snapshot,
) {
    let mut mark = String::new();
    for task in &live.tasks {
        if task.start >= snapshot.source.offset {
            continue;
        }
        let known = reported(seen, &task.id);
        let followed = wanted.contains(&task.id);
        if !followed && known.is_none() {
            continue;
        }
        let row = snapshot
            .events
            .iter()
            .find(|event| event["id"] == task.id.as_str());
        let progress = match row {
            Some(row) => row["tool"].get("progress").cloned(),
            None => live.progress(&task.id, &task.status),
        };
        let shown = progress.as_ref().map(|value| print(&value.to_string()));
        let Some(shown) = shown.or_else(|| known.filter(|_| row.is_none()).map(str::to_owned))
        else {
            continue;
        };
        if let Some(progress) = progress
            && row.is_none()
            && seen.is_some()
            && known != Some(&shown)
        {
            let last = Some(task.last).filter(|last| *last < snapshot.source.offset);
            let offsets = [task.start, last.unwrap_or(task.start)];
            let event = event_at(ReadAdapter::Claude, path, session, &task.id, offsets);
            let Ok(Some(mut event)) = event else {
                continue;
            };
            event["tool"]["progress"] = progress;
            event["update_only"] = json!(true);
            snapshot.events.push(event);
        }
        if followed {
            let separator = if mark.is_empty() { MARK } else { "-" };
            mark.extend([separator, &print(&task.id), &shown]);
        }
    }
    if let Some(cursor) = &mut snapshot.cursor {
        cursor.push_str(&mark);
    }
}

#[cfg(test)]
#[path = "progress_tests.rs"]
mod tests;
