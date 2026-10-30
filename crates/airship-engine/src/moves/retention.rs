use super::{Record, session};
use crate::runtimes::AdapterError;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
};

type Result<T> = std::result::Result<T, AdapterError>;

#[derive(Serialize, Deserialize)]
struct Receipt {
    move_id: String,
    digest: String,
    retained_at: u64,
}

fn location(home: &Path, id: &str) -> Result<PathBuf> {
    if !id.starts_with("mv-")
        || id.len() > 128
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    {
        return Err(session::error("invalid retained move identity"));
    }
    Ok(home.join("moves/retained").join(id))
}

pub fn retain(home: &Path, record: &Record, now: u64) -> Result<()> {
    let target = location(home, &record.binding.id)?;
    session::directory(home, target.strip_prefix(home).map_err(session::error)?)?;
    let source = home.join("moves").join(&record.binding.id).join("bundle");
    let bundle = target.join("bundle");
    let digest = record
        .manifest_sha256
        .as_deref()
        .ok_or_else(|| session::error("retention manifest missing"))?;
    if source.exists() {
        if super::workspace::bundle_digest(&source)? != digest {
            return Err(session::error("retained bundle digest differs"));
        }
        if bundle.exists() {
            return Err(session::error(
                "retention destination already contains a bundle",
            ));
        }
        fs::rename(&source, &bundle).map_err(session::error)?;
        fs::File::open(&target)
            .and_then(|file| file.sync_all())
            .map_err(session::error)?;
    }
    if super::workspace::bundle_digest(&bundle)? != digest {
        return Err(session::error("retained bundle is incomplete"));
    }
    let receipt = Receipt {
        move_id: record.binding.id.clone(),
        digest: digest.into(),
        retained_at: now,
    };
    if !target.join("receipt.json").exists() {
        session::put(
            &target,
            Path::new("receipt.json"),
            &serde_json::to_vec(&receipt).map_err(session::error)?,
        )?;
    }
    Ok(())
}

pub fn gc(home: &Path, record: &Record, now: u64, days: u64) -> Result<bool> {
    if !record.state.terminal() {
        return Ok(false);
    }
    let target = location(home, &record.binding.id)?;
    if !target.exists() {
        return Ok(false);
    }
    let receipt: Receipt =
        serde_json::from_slice(&session::read(&target, Path::new("receipt.json"))?)
            .map_err(session::error)?;
    if receipt.move_id != record.binding.id
        || Some(&receipt.digest) != record.manifest_sha256.as_ref()
        || now.saturating_sub(receipt.retained_at) < days.saturating_mul(86400)
    {
        return Ok(false);
    }
    let bundle = target.join("bundle");
    if super::workspace::bundle_digest(&bundle)? != receipt.digest {
        return Err(session::error(
            "retained bundle changed; refusing garbage collection",
        ));
    }
    let files = super::transfer::files(&bundle)?;
    for file in files {
        fs::remove_file(bundle.join(file)).map_err(session::error)?;
    }
    fn empty(path: &Path) -> Result<()> {
        for entry in fs::read_dir(path).map_err(session::error)? {
            let entry = entry.map_err(session::error)?;
            if !fs::symlink_metadata(entry.path())
                .map_err(session::error)?
                .is_dir()
            {
                return Err(session::error("unexpected retained artifact"));
            }
            empty(&entry.path())?;
        }
        fs::remove_dir(path).map_err(session::error)
    }
    empty(&bundle)?;
    fs::remove_file(target.join("receipt.json")).map_err(session::error)?;
    fs::remove_dir(target).map_err(session::error)?;
    Ok(true)
}
