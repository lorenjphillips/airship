use super::*;

pub(crate) fn controller_upload(
    home: &Path,
    config: &airship_engine::config::Config,
    invocation: &Invocation,
) -> Result<Value, ErrorRecord> {
    let host = invocation
        .options
        .get("host")
        .and_then(Value::as_str)
        .filter(|host| !host.is_empty())
        .unwrap_or(&config.host);
    if host != config.host && !config.hosts.iter().any(|configured| configured == host) {
        return Err(error(
            "host_not_found",
            "upload destination is not configured",
        ));
    }
    let inputs = invocation
        .arguments
        .get("files")
        .and_then(Value::as_array)
        .ok_or_else(|| error("bad_args", "upload requires local files or directories"))?;
    let mut sources = Vec::new();
    let mut names = Vec::new();
    let mut total = 0u64;
    let mut entries = 0usize;
    for input in inputs {
        let input = input
            .as_str()
            .ok_or_else(|| error("invalid_value", "upload source must be a path"))?;
        let path = if input == "~" {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
        } else if let Some(suffix) = input.strip_prefix("~/") {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(suffix)
        } else {
            PathBuf::from(input)
        };
        let path = std::path::absolute(path).map_err(|e| error("invalid_value", e.to_string()))?;
        let metadata = std::fs::metadata(&path).map_err(|e| {
            let mut failure = error(
                if e.kind() == io::ErrorKind::NotFound {
                    "upload_source_missing"
                } else {
                    "invalid_value"
                },
                "upload source is unavailable",
            );
            failure.details = json!({"path":path});
            failure
        })?;
        if !metadata.is_file() && !metadata.is_dir() {
            return Err(error(
                "invalid_value",
                "upload source must be a regular file or directory",
            ));
        }
        upload_size(&path, true, &mut total, &mut entries)?;
        names.push(upload_name(&path, metadata.is_dir(), &names)?);
        sources.push(path);
    }
    if sources.is_empty() {
        return Err(error("bad_args", "upload requires at least one source"));
    }
    if invocation.options.get("dry_run") == Some(&Value::Bool(true)) {
        return Ok(json!({"host":host,"dir":null,"paths":[],"bytes":total,"names":names}));
    }
    if host == config.host {
        return Ok(json!({"host":host,"dir":null,"paths":sources}));
    }
    let mut archive = upload::archive(&sources, &names)?;
    let content = upload::content(&mut archive)?;
    crate::client::runtime()?.block_on(crate::client::upload(
        home,
        host,
        content,
        &mut archive,
        false,
    ))
}

pub(super) fn upload_name(
    path: &Path,
    directory: bool,
    names: &[String],
) -> Result<String, ErrorRecord> {
    let base = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("upload");
    if base.contains(['\\', '\0', '\n']) {
        return Err(error("invalid_value", "upload name is invalid"));
    }
    let stem = if directory {
        base
    } else {
        Path::new(base)
            .file_stem()
            .and_then(|name| name.to_str())
            .unwrap_or(base)
    };
    let suffix = if directory {
        String::new()
    } else {
        Path::new(base)
            .extension()
            .and_then(|name| name.to_str())
            .map(|extension| format!(".{extension}"))
            .unwrap_or_default()
    };
    let mut name = base.to_owned();
    let mut count = 2;
    while names.contains(&name) {
        name = format!("{stem} ({count}){suffix}");
        count += 1;
    }
    Ok(name)
}

fn upload_size(
    path: &Path,
    top: bool,
    total: &mut u64,
    entries: &mut usize,
) -> Result<(), ErrorRecord> {
    const LIMIT: u64 = 512 * 1024 * 1024;
    *entries += 1;
    if *entries > 100000 || path.components().count() > 256 {
        return Err(error("invalid_value", "upload contains too many entries"));
    }
    let metadata = if top {
        std::fs::metadata(path)
    } else {
        std::fs::symlink_metadata(path)
    }
    .map_err(|e| error("invalid_value", e.to_string()))?;
    if metadata.is_file() {
        *total = total
            .checked_add(metadata.len())
            .ok_or_else(|| error("upload_too_large", "upload size overflow"))?;
        if *total > LIMIT {
            let mut failure = error("upload_too_large", "upload exceeds 512 MiB");
            failure.details = json!({"bytes":total,"limit":LIMIT});
            return Err(failure);
        }
    } else if metadata.is_dir() {
        for entry in std::fs::read_dir(path).map_err(|e| error("invalid_value", e.to_string()))? {
            upload_size(
                &entry
                    .map_err(|e| error("invalid_value", e.to_string()))?
                    .path(),
                false,
                total,
                entries,
            )?;
        }
    }
    Ok(())
}
