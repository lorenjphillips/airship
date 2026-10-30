use super::{options, session};
use crate::runtimes::AdapterError;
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

pub fn import(bundle: &Path, unit: &Path, mappings: &[(&str, &str)]) -> Result<()> {
    for name in FILES {
        let path = Path::new("unit").join(name);
        if !bundle.join(&path).try_exists().map_err(session::error)? {
            continue;
        }
        let mut bytes = session::read(bundle, &path)?;
        if name.ends_with(".json")
            && let Ok(mut value) = serde_json::from_slice::<Value>(&bytes)
        {
            for (from, to) in mappings {
                options::remap(&mut value, from, to);
            }
            bytes = serde_json::to_vec(&value).map_err(session::error)?;
        }
        session::put(unit, Path::new(name), &bytes)?;
    }
    Ok(())
}
