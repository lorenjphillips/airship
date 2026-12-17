use crate::{
    operations::{hash, random_hex},
    paths::Paths,
    storage::{Error, Result},
};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::Path,
};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Attachment {
    pub name: String,
    pub host_path: String,
    pub size: u64,
    pub kind: String,
    pub host: String,
    pub delivery: String,
    pub sha256: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line_start: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line_end: Option<u64>,
}
fn error(code: &'static str) -> Error {
    Error::DeliveryCode(code)
}
fn stamp(metadata: &fs::Metadata) -> (u64, u64, u64, i64, i64, i64, i64) {
    (
        metadata.dev(),
        metadata.ino(),
        metadata.len(),
        metadata.mtime(),
        metadata.mtime_nsec(),
        metadata.ctime(),
        metadata.ctime_nsec(),
    )
}
fn inspect(path: &Path) -> Result<Vec<u8>> {
    let selected = path
        .canonicalize()
        .map_err(|_| error("attachment_source_missing"))?;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(selected)
        .map_err(|_| error("attachment_changed"))?;
    let before = file.metadata()?;
    if !before.is_file() {
        return Err(error("attachment_type_unsupported"));
    }
    if before.len() > 20 * 1024 * 1024 {
        return Err(error("attachment_too_large"));
    }
    let mut bytes = Vec::new();
    (&file).take(20 * 1024 * 1024 + 1).read_to_end(&mut bytes)?;
    if stamp(&before) != stamp(&file.metadata()?) || bytes.len() as u64 != before.len() {
        return Err(error("attachment_changed"));
    }
    Ok(bytes)
}
fn kind(name: &str, bytes: &[u8]) -> Result<&'static str> {
    let extension = Path::new(name)
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let image = match extension.as_str() {
        "png" => Some(bytes.starts_with(b"\x89PNG\r\n\x1a\n")),
        "jpg" | "jpeg" => Some(bytes.starts_with(b"\xff\xd8\xff")),
        "gif" => Some(bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")),
        "webp" => Some(bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP")),
        _ => None,
    };
    if let Some(valid) = image {
        return if valid {
            Ok("image")
        } else {
            Err(error("attachment_type_unsupported"))
        };
    }
    if extension == "pdf" {
        return if bytes.starts_with(b"%PDF-") {
            Ok("file")
        } else {
            Err(error("attachment_type_unsupported"))
        };
    }
    if bytes.contains(&0) || std::str::from_utf8(bytes).is_err() {
        return Err(error("attachment_type_unsupported"));
    }
    Ok("file")
}
pub fn local(path: &Path, host: &str, range: Option<(u64, u64)>) -> Result<Attachment> {
    let absolute = if path.is_absolute() {
        path.to_owned()
    } else {
        std::env::current_dir()?.join(path)
    };
    let bytes = inspect(&absolute)?;
    let name = absolute
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| error("attachment_type_unsupported"))?
        .to_owned();
    let kind = kind(&name, &bytes)?;
    if let Some((start, end)) = range {
        let text = std::str::from_utf8(&bytes).map_err(|_| error("attachment_range_invalid"))?;
        if kind == "image"
            || name.to_ascii_lowercase().ends_with(".pdf")
            || start == 0
            || end < start
            || end > text.lines().count() as u64
        {
            return Err(error("attachment_range_invalid"));
        }
    }
    Ok(Attachment {
        name,
        host_path: absolute.display().to_string(),
        size: bytes.len() as u64,
        kind: kind.into(),
        host: host.into(),
        delivery: "host_reference".into(),
        sha256: hash(&bytes),
        line_start: range.map(|value| value.0),
        line_end: range.map(|value| value.1),
    })
}
pub fn validate_descriptors(attachments: &[Attachment]) -> Result<()> {
    if attachments.len() > 10
        || attachments
            .iter()
            .map(|attachment| attachment.size)
            .try_fold(0u64, |total, size| total.checked_add(size))
            .is_none_or(|total| total > 50 * 1024 * 1024)
    {
        return Err(error("attachment_too_large"));
    }
    for attachment in attachments {
        if attachment.size > 20 * 1024 * 1024 {
            return Err(error("attachment_too_large"));
        }
        if attachment.name.chars().any(char::is_control)
            || attachment.host_path.chars().any(char::is_control)
        {
            return Err(error("attachment_type_unsupported"));
        }
        crate::delivery::forbid_forgery(&attachment.name)?;
        crate::delivery::forbid_forgery(&attachment.host_path)?;
        if attachment.name.is_empty()
            || Path::new(&attachment.name)
                .file_name()
                .and_then(|name| name.to_str())
                != Some(&attachment.name)
            || !Path::new(&attachment.host_path).is_absolute()
            || !matches!(attachment.kind.as_str(), "file" | "image")
            || attachment.delivery != "host_reference"
            || attachment.sha256.len() != 64
            || !attachment
                .sha256
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit())
            || attachment.line_start.is_some() != attachment.line_end.is_some()
        {
            return Err(error("attachment_type_unsupported"));
        }
    }
    Ok(())
}
pub fn validate(attachments: &[Attachment], host: &str) -> Result<Vec<Vec<u8>>> {
    validate_descriptors(attachments)?;
    let mut retained = Vec::new();
    for attachment in attachments {
        if attachment.host != host {
            return Err(error("attachment_source_missing"));
        }
        let bytes = inspect(Path::new(&attachment.host_path))?;
        if hash(&bytes) != attachment.sha256
            || bytes.len() as u64 != attachment.size
            || kind(&attachment.name, &bytes)? != attachment.kind
        {
            return Err(error("attachment_changed"));
        }
        if let (Some(start), Some(end)) = (attachment.line_start, attachment.line_end)
            && (start == 0
                || end < start
                || std::str::from_utf8(&bytes).is_err()
                || end > std::str::from_utf8(&bytes).map_or(0, |text| text.lines().count()) as u64
                || attachment.kind == "image"
                || attachment.name.to_ascii_lowercase().ends_with(".pdf"))
        {
            return Err(error("attachment_range_invalid"));
        }
        retained.push(bytes);
    }
    Ok(retained)
}
fn directory(path: &Path) -> Result<()> {
    match fs::DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => {}
        Err(failure) if failure.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(failure) => return Err(failure.into()),
    }
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() || metadata.mode() & 0o077 != 0 {
        return Err(error("attachment_upload_failed"));
    }
    Ok(())
}
pub fn snapshots(
    paths: &Paths,
    attachments: &[Attachment],
    retained: Vec<Vec<u8>>,
) -> Result<Vec<Attachment>> {
    paths.validate()?;
    if attachments.len() != retained.len() {
        return Err(Error::InvalidRequest("attachment snapshots"));
    }
    if attachments.is_empty() {
        return Ok(vec![]);
    }
    let uploads = paths.home().join("uploads");
    directory(&uploads)?;
    let root = uploads.join(format!("delivery-{}", random_hex(16)?));
    directory(&root)?;
    let mut result = Vec::new();
    for (attachment, bytes) in attachments.iter().zip(retained) {
        if hash(&bytes) != attachment.sha256 {
            return Err(error("attachment_changed"));
        }
        let path = root.join(format!("{}-{}", result.len(), attachment.name));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o400)
            .open(&path)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o400))?;
        let mut snapshot = attachment.clone();
        snapshot.host_path = path.display().to_string();
        result.push(snapshot);
    }
    File::open(&root)?.sync_all()?;
    File::open(&uploads)?.sync_all()?;
    Ok(result)
}
pub(super) const REFERENCES: &str = "Attached files (host references; use native file tools):";

pub fn native_text(original: &str, attachments: &[Attachment]) -> String {
    if attachments.is_empty() {
        return original.into();
    }
    let mut text = original.to_owned();
    text.push(' ');
    text.push_str(REFERENCES);
    for attachment in attachments {
        text.push_str(&format!(" {}: {}", attachment.name, attachment.host_path));
        if let (Some(start), Some(end)) = (attachment.line_start, attachment.line_end) {
            text.push_str(&format!(" (lines {start}-{end})"));
        }
    }
    text
}
