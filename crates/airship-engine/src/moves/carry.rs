use super::{
    arrival::{self, Arriving},
    options, session,
};
use crate::runtimes::AdapterError;
use airship_protocol::ipc::bulk::Content;
use serde_json::Value;
use std::path::Path;

type Result<T> = std::result::Result<T, AdapterError>;
const FILES: &[&str] = &[
    "runner.json",
    "exec.json",
    "prompt.md",
    "result.json",
    "handoff.md",
];

pub fn finish_snapshot(bundle: &Path, carry: &super::Carry) -> Result<String> {
    let path = Path::new("carry.json");
    let document = serde_json::to_value(carry).map_err(session::error)?;
    let bytes = serde_json::to_vec(&document).map_err(session::error)?;
    if !carry.remote_reported.is_empty()
        && bundle.join(path).try_exists().map_err(session::error)?
    {
        let existing = session::read(bundle, path)?;
        if existing != bytes {
            let legacy = serde_json::json!({"steps":carry.steps,"decisions":carry.decisions});
            if existing != serde_json::to_vec(&legacy).map_err(session::error)? {
                return Err(session::error("move carry differs from the snapshot"));
            }
            arrival::write(bundle, path, &bytes)?;
        }
    } else {
        session::put(bundle, path, &bytes)?;
    }
    super::workspace::bundle_digest(bundle)
}

pub fn export(unit: &Path, bundle: &Path) -> Result<()> {
    if !unit.exists() {
        return Ok(());
    }
    for name in FILES {
        if unit.join(name).try_exists().map_err(session::error)? {
            let bytes = session::read(unit, Path::new(name))?;
            session::put(bundle, &Path::new("unit").join(name), &bytes)?;
        }
    }
    Ok(())
}

pub fn import(bundle: &Path, unit: &Path, vault: &Path, mappings: &[(&str, &str)]) -> Result<()> {
    let mut arriving = Vec::new();
    let mut contents = Vec::new();
    for name in FILES {
        let path = Path::new("unit").join(name);
        let mut bytes = Vec::new();
        let carried = bundle.join(&path).try_exists().map_err(session::error)?;
        if carried {
            bytes = session::read(bundle, &path)?;
            if name.ends_with(".json") {
                let mut value: Value = serde_json::from_slice(&bytes).map_err(session::error)?;
                for (from, to) in mappings {
                    options::remap(&mut value, from, to);
                }
                bytes = serde_json::to_vec(&value).map_err(session::error)?;
            }
        }
        arriving.push(Arriving {
            path: name.into(),
            content: carried.then(|| Content::of(&bytes)),
        });
        contents.push(bytes);
    }
    arrival::place(vault, unit, &arriving, |index| {
        contents
            .get(index)
            .cloned()
            .ok_or_else(|| session::error("unit file missing"))
    })
}
