use super::*;
use airship_protocol::ipc::bulk::{self, Content};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Seek, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
};

static DESTINATIONS: std::sync::Mutex<std::collections::BTreeSet<String>> =
    std::sync::Mutex::new(std::collections::BTreeSet::new());
pub struct Lease(String);
impl Lease {
    pub fn new(destination: &str) -> Result<Self, ErrorRecord> {
        let mut destinations = DESTINATIONS
            .lock()
            .map_err(|_| error("store_busy", "upload admission unavailable"))?;
        if destinations.len() >= 2 || destinations.contains(destination) {
            return Err(error("store_busy", "upload transfer budget exhausted"));
        }
        destinations.insert(destination.into());
        Ok(Self(destination.into()))
    }
}
impl Drop for Lease {
    fn drop(&mut self) {
        if let Ok(mut destinations) = DESTINATIONS.lock() {
            destinations.remove(&self.0);
        }
    }
}

pub fn spool() -> io::Result<File> {
    let path = std::env::temp_dir().join(format!(
        "airship-upload-{}",
        engine_units::new_launch_id().map_err(io::Error::other)?
    ));
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)?;
    fs::remove_file(path)?;
    Ok(file)
}

fn invalid(message: impl ToString) -> ErrorRecord {
    error("invalid_value", message.to_string())
}
pub fn content(file: &mut File) -> Result<Content, ErrorRecord> {
    file.rewind().map_err(invalid)?;
    let content = Content::read(file, bulk::BINARY_LIMIT).map_err(|failure| {
        let mut record = error(
            if matches!(failure, bulk::Error::TooLarge) {
                "upload_too_large"
            } else {
                "invalid_value"
            },
            failure.to_string(),
        );
        record.details = json!({"limit":bulk::BINARY_LIMIT});
        record
    })?;
    file.rewind().map_err(invalid)?;
    Ok(content)
}

fn octal(field: &mut [u8], value: u64) -> io::Result<()> {
    let text = format!("{value:0width$o}", width = field.len() - 1);
    if text.len() >= field.len() {
        return Err(io::Error::other("tar number exceeds field"));
    }
    field.fill(0);
    field[..text.len()].copy_from_slice(text.as_bytes());
    Ok(())
}
fn header(name: &str, size: u64, directory: bool) -> io::Result<[u8; 512]> {
    let mut block = [0; 512];
    if name.len() <= 100 {
        block[..name.len()].copy_from_slice(name.as_bytes());
    } else {
        let (prefix, leaf) = name
            .rsplit_once('/')
            .ok_or_else(|| io::Error::other("tar path exceeds field"))?;
        if prefix.len() > 155 || leaf.len() > 100 {
            return Err(io::Error::other("tar path exceeds field"));
        }
        block[..leaf.len()].copy_from_slice(leaf.as_bytes());
        block[345..345 + prefix.len()].copy_from_slice(prefix.as_bytes());
    }
    octal(&mut block[100..108], if directory { 0o700 } else { 0o600 })?;
    octal(&mut block[124..136], size)?;
    block[148..156].fill(b' ');
    block[156] = if directory { b'5' } else { b'0' };
    block[257..263].copy_from_slice(b"ustar\0");
    block[263..265].copy_from_slice(b"00");
    let checksum: u64 = block.iter().map(|b| u64::from(*b)).sum();
    octal(&mut block[148..155], checksum)?;
    block[155] = b' ';
    Ok(block)
}

fn checksum(block: &mut [u8; 512]) -> io::Result<()> {
    block[148..156].fill(b' ');
    let sum = block.iter().map(|b| u64::from(*b)).sum();
    octal(&mut block[148..155], sum)?;
    block[155] = b' ';
    Ok(())
}
fn pax_record(key: &str, value: &str) -> String {
    let suffix = format!(" {key}={value}\n");
    let mut length = suffix.len() + 1;
    loop {
        let next = suffix.len() + length.to_string().len();
        if next == length {
            return format!("{length}{suffix}");
        }
        length = next;
    }
}
fn pax(bytes: &[u8]) -> io::Result<(Option<String>, Option<u64>)> {
    let mut rest = bytes;
    let mut path = None;
    let mut size = None;
    let mut keys = std::collections::BTreeSet::new();
    while !rest.is_empty() {
        let space = rest
            .iter()
            .position(|b| *b == b' ')
            .ok_or_else(|| io::Error::other("invalid pax length"))?;
        let length: usize = std::str::from_utf8(&rest[..space])
            .map_err(io::Error::other)?
            .parse()
            .map_err(io::Error::other)?;
        if length <= space + 2 || length > rest.len() || rest[length - 1] != b'\n' {
            return Err(io::Error::other("invalid pax record"));
        }
        let record = std::str::from_utf8(&rest[space + 1..length - 1]).map_err(io::Error::other)?;
        let (key, value) = record
            .split_once('=')
            .ok_or_else(|| io::Error::other("invalid pax value"))?;
        if !keys.insert(key.to_owned()) {
            return Err(io::Error::other("duplicate pax key"));
        }
        match key {
            "path" => {
                relative(value)?;
                path = Some(value.to_owned());
            }
            "size" => {
                if !value.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(io::Error::other("invalid pax size"));
                }
                size = Some(value.parse().map_err(io::Error::other)?);
            }
            "mtime" | "atime" | "ctime" | "uid" | "gid" | "uname" | "gname" | "charset" => {}
            _ => return Err(io::Error::other("unsupported pax key")),
        }
        rest = &rest[length..];
    }
    Ok((path, size))
}

fn pack_entry(
    file: &mut File,
    source: &Path,
    name: &str,
    top: bool,
    count: &mut usize,
) -> io::Result<()> {
    *count += 1;
    if *count > 100_000 || source.components().count() > 256 {
        return Err(io::Error::other("upload has too many entries"));
    }
    let meta = if top {
        fs::metadata(source)?
    } else {
        fs::symlink_metadata(source)?
    };
    if !meta.is_file() && !meta.is_dir() {
        return Ok(());
    }
    let size = if meta.is_file() { meta.len() } else { 0 };
    let padded = size
        .checked_add(511)
        .ok_or_else(|| io::Error::other("upload size overflow"))?
        / 512
        * 512;
    if file.stream_position()?.saturating_add(512 + padded + 1024) > bulk::BINARY_LIMIT {
        return Err(io::Error::new(
            io::ErrorKind::FileTooLarge,
            "upload tar exceeds 512 MiB",
        ));
    }
    let block = match header(name, size, meta.is_dir()) {
        Ok(block) => block,
        Err(_) => {
            let body = pax_record("path", name);
            let padded = body.len().div_ceil(512) * 512;
            if file
                .stream_position()?
                .saturating_add(1024 + padded as u64 + size.div_ceil(512) * 512 + 1024)
                > bulk::BINARY_LIMIT
            {
                return Err(io::Error::new(
                    io::ErrorKind::FileTooLarge,
                    "upload tar exceeds 512 MiB",
                ));
            }
            let mut extension = header("PaxHeaders/content", body.len() as u64, false)?;
            extension[156] = b'x';
            checksum(&mut extension)?;
            file.write_all(&extension)?;
            file.write_all(body.as_bytes())?;
            file.write_all(&vec![0; padded - body.len()])?;
            header("content", size, meta.is_dir())?
        }
    };
    file.write_all(&block)?;
    if meta.is_dir() {
        let mut entries = fs::read_dir(source)?.collect::<io::Result<Vec<_>>>()?;
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let leaf = entry
                .file_name()
                .into_string()
                .map_err(|_| io::Error::other("upload name is not UTF-8"))?;
            if leaf.contains(['\\', '\n']) {
                return Err(io::Error::other("upload name is invalid"));
            }
            pack_entry(file, &entry.path(), &format!("{name}/{leaf}"), false, count)?;
        }
    } else {
        let mut input = File::open(source)?;
        let same = |other: &fs::Metadata| {
            meta.dev() == other.dev()
                && meta.ino() == other.ino()
                && meta.len() == other.len()
                && meta.mtime() == other.mtime()
                && meta.mtime_nsec() == other.mtime_nsec()
                && meta.ctime() == other.ctime()
                && meta.ctime_nsec() == other.ctime_nsec()
        };
        if !same(&input.metadata()?) {
            return Err(io::Error::other("upload source changed"));
        }
        let copied = io::copy(&mut (&mut input).take(size), file)?;
        if copied != size || !same(&input.metadata()?) {
            return Err(io::Error::other("upload source changed"));
        }
        file.write_all(&vec![0; (padded - size) as usize])?;
    }
    Ok(())
}

pub fn archive(sources: &[PathBuf], names: &[String]) -> Result<File, ErrorRecord> {
    let mut file = spool().map_err(invalid)?;
    let mut count = 0;
    for (source, name) in sources.iter().zip(names) {
        pack_entry(&mut file, source, name, true, &mut count).map_err(|failure| {
            if failure.kind() == io::ErrorKind::FileTooLarge {
                let mut record = error("upload_too_large", "upload tar exceeds 512 MiB");
                record.details = json!({"limit":bulk::BINARY_LIMIT});
                record
            } else {
                invalid(failure)
            }
        })?;
    }
    file.write_all(&[0; 1024]).map_err(invalid)?;
    file.rewind().map_err(invalid)?;
    Ok(file)
}

fn number(bytes: &[u8]) -> io::Result<u64> {
    let text = std::str::from_utf8(bytes)
        .map_err(io::Error::other)?
        .trim_matches(['\0', ' ']);
    if text.is_empty() {
        return Ok(0);
    }
    if !text.bytes().all(|b| (b'0'..=b'7').contains(&b)) {
        return Err(io::Error::other("invalid tar number"));
    }
    u64::from_str_radix(text, 8).map_err(io::Error::other)
}
fn name(bytes: &[u8]) -> io::Result<&str> {
    let end = bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len());
    std::str::from_utf8(&bytes[..end]).map_err(io::Error::other)
}
fn relative(value: &str) -> io::Result<PathBuf> {
    if value.is_empty() || value.contains(['\\', '\0', '\n']) || Path::new(value).is_absolute() {
        return Err(io::Error::other("invalid upload path"));
    }
    let mut path = PathBuf::new();
    for component in Path::new(value).components() {
        match component {
            std::path::Component::Normal(part) => path.push(part),
            std::path::Component::CurDir => {}
            _ => return Err(io::Error::other("upload path escapes destination")),
        }
    }
    if path.as_os_str().is_empty() || path.components().count() > 256 {
        return Err(io::Error::other("invalid upload path"));
    }
    Ok(path)
}

pub fn unpack(file: &mut File, destination: Option<&Path>) -> io::Result<Vec<String>> {
    file.rewind()?;
    let mut names = Vec::new();
    let mut entries = 0usize;
    let mut total = 0u64;
    let mut seen = std::collections::BTreeSet::new();
    let mut kinds = std::collections::BTreeMap::<PathBuf, bool>::new();
    let mut extended = None;
    loop {
        let mut block = [0; 512];
        file.read_exact(&mut block)?;
        if block == [0; 512] {
            if extended.is_some() {
                return Err(io::Error::other("orphan tar metadata"));
            }
            file.read_exact(&mut block)?;
            if block != [0; 512] {
                return Err(io::Error::other("invalid tar terminator"));
            }
            let mut tail = [0; 8192];
            loop {
                let count = file.read(&mut tail)?;
                if count == 0 {
                    break;
                }
                if tail[..count].iter().any(|b| *b != 0) {
                    return Err(io::Error::other("data follows tar terminator"));
                }
            }
            return Ok(names);
        }
        entries += 1;
        if entries > 100_000 {
            return Err(io::Error::other("too many tar entries"));
        }
        let expected = number(&block[148..156])?;
        let checksum: u64 = block
            .iter()
            .enumerate()
            .map(|(i, b)| {
                if (148..156).contains(&i) {
                    32
                } else {
                    u64::from(*b)
                }
            })
            .sum();
        if checksum != expected || !matches!(block[156], 0 | b'0' | b'5' | b'x' | b'L') {
            return Err(io::Error::other(
                "invalid tar checksum or unsupported entry",
            ));
        }
        if matches!(block[156], b'x' | b'L') {
            if extended.is_some() {
                return Err(io::Error::other("repeated tar metadata"));
            }
            let size = number(&block[124..136])?;
            if size == 0 || size > 64 * 1024 {
                return Err(io::Error::other("oversized tar metadata"));
            }
            let mut bytes = vec![0; size as usize];
            file.read_exact(&mut bytes)?;
            let mut padding = vec![0; ((512 - size % 512) % 512) as usize];
            file.read_exact(&mut padding)?;
            extended = Some(if block[156] == b'x' {
                pax(&bytes)?
            } else {
                let path = name(&bytes)?.to_owned();
                relative(&path)?;
                (Some(path), None)
            });
            continue;
        }
        let (extended_path, extended_size) = extended.take().unwrap_or_default();
        let leaf = name(&block[..100])?;
        let prefix = if &block[257..262] == b"ustar" {
            name(&block[345..500])?
        } else {
            ""
        };
        let value = if prefix.is_empty() {
            leaf.to_owned()
        } else {
            format!("{prefix}/{leaf}")
        };
        let value = extended_path.unwrap_or(value);
        let path = relative(&value)?;
        if !seen.insert(path.clone()) {
            return Err(io::Error::other("duplicate upload entry"));
        }
        let directory = block[156] == b'5';
        if kinds.get(&path).is_some_and(|kind| !*kind || !directory) {
            return Err(io::Error::other("conflicting upload entry"));
        }
        kinds.insert(path.clone(), directory);
        for ancestor in path
            .ancestors()
            .skip(1)
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            if kinds.get(ancestor) == Some(&false) {
                return Err(io::Error::other("upload parent is a file"));
            }
            kinds.insert(ancestor.to_owned(), true);
        }
        let top = path
            .components()
            .next()
            .ok_or_else(|| io::Error::other("empty tar path"))?
            .as_os_str()
            .to_str()
            .ok_or_else(|| io::Error::other("invalid tar name"))?
            .to_owned();
        if !names.contains(&top) {
            names.push(top);
        }
        let size = extended_size.unwrap_or(number(&block[124..136])?);
        total = total
            .checked_add(size)
            .ok_or_else(|| io::Error::other("upload size overflow"))?;
        if total > bulk::BINARY_LIMIT || block[156] == b'5' && size != 0 {
            return Err(io::Error::other("invalid tar size"));
        }
        if let Some(directory) = destination {
            let output = directory.join(&path);
            if block[156] == b'5' {
                directories(directory, &path)?;
            } else {
                if let Some(parent) = path.parent() {
                    directories(directory, parent)?;
                }
                let mut output = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(output)?;
                if io::copy(&mut (&mut *file).take(size), &mut output)? != size {
                    return Err(io::Error::other("truncated upload"));
                }
                output.sync_all()?;
            }
        } else if block[156] != b'5'
            && io::copy(&mut (&mut *file).take(size), &mut io::sink())? != size
        {
            return Err(io::Error::other("truncated upload"));
        }
        let padding = (512 - size % 512) % 512;
        let mut pad = vec![0; padding as usize];
        file.read_exact(&mut pad)?;
    }
}
fn directories(root: &Path, path: &Path) -> io::Result<()> {
    let mut cursor = root.to_owned();
    for component in path.components() {
        cursor.push(component);
        match fs::symlink_metadata(&cursor) {
            Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => {}
            Ok(_) => return Err(io::Error::other("upload parent is not a directory")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                fs::DirBuilder::new().mode(0o700).create(&cursor)?
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn owned_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    bytes.len() == 23
        && bytes[8] == b'T'
        && bytes[15] == b'Z'
        && bytes[16] == b'-'
        && bytes[..8]
            .iter()
            .chain(bytes[9..15].iter())
            .all(u8::is_ascii_digit)
        && bytes[17..]
            .iter()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b))
}

fn stamp(seconds: u64) -> String {
    let days = (seconds / 86400) as i64 + 719468;
    let era = days / 146097;
    let doe = days - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    year += i64::from(month <= 2);
    format!(
        "{year:04}{month:02}{day:02}T{:02}{:02}{:02}Z",
        seconds / 3600 % 24,
        seconds / 60 % 60,
        seconds % 60
    )
}
fn allowed(service: &Service, caller: &VerifiedCaller) -> Result<(), ErrorRecord> {
    caller
        .require_verified()
        .map_err(|failure| error(failure.code(), failure.to_string()))?;
    if matches!(
        caller.principal(),
        Principal::Helper { .. } | Principal::MoveJob { .. }
    ) {
        return Err(error(
            "operator_only",
            "framework helpers and move jobs cannot upload files; upload from the app or an operator terminal",
        ));
    }
    if caller.restrictions().read_only {
        return Err(error(
            "operator_only",
            "this caller is restricted to read-only access and cannot upload files; upload from the app or an operator terminal",
        ));
    }
    if service
        .maintenance
        .load(std::sync::atomic::Ordering::Acquire)
    {
        return Err(error("busy", "maintenance stopped upload admission"));
    }
    Ok(())
}

pub(in crate::service) async fn admit(
    service: &Service,
    caller: &mut VerifiedCaller,
) -> Result<(), ErrorRecord> {
    allowed(service, caller)?;
    if matches!(
        caller.verification_evidence(),
        identity::VerificationEvidence::Delegated(_)
    ) {
        caller.admit_privileged_mutation(
            &NativeProcessInspector,
            &scope(&service.host, service.uid, &[]),
        )
    } else {
        caller.admit_with_helpers(
            &NativeProcessInspector,
            &scope(&service.host, service.uid, &service.current_roots().await?),
            &framework::roots(service).await?,
        )
    }
    .map_err(|failure| error(failure.code(), failure.to_string()))?;
    Ok(())
}

async fn revalidate(service: &Service, caller: &mut VerifiedCaller) -> Result<(), ErrorRecord> {
    allowed(service, caller)?;
    caller
        .revalidate_with_helpers(
            &NativeProcessInspector,
            &scope(&service.host, service.uid, &service.current_roots().await?),
            &framework::roots(service).await?,
        )
        .map_err(|failure| error(failure.code(), failure.to_string()))
}

pub(in crate::service) struct UploadRequest {
    pub key: airship_protocol::ipc::RequestKey,
    pub content: Content,
    pub dry_run: bool,
}

pub(in crate::service) async fn receive(
    service: &Service,
    caller: &mut VerifiedCaller,
    request: UploadRequest,
    mut file: File,
    sink: &mut ReplySink<'_>,
    id: String,
) -> io::Result<()> {
    let UploadRequest {
        key,
        content,
        dry_run,
    } = request;
    let mut accepted = None;
    let result = async {
        revalidate(service, caller).await?;
        let names = tokio::task::spawn_blocking(move || { let names = unpack(&mut file, None); (file, names) }).await.map_err(invalid)?;
        let (file, names) = names;
        let names = names.map_err(invalid)?;
        if dry_run { return Ok((json!({"host":service.host,"dir":null,"paths":[],"bytes":content.bytes,"names":names}), None)); }
        let root = service.home.join("uploads");
        let dir = root.join(format!("{}-{}", stamp(now()), &engine_units::new_launch_id().map_err(invalid)?[..6]));
        let policy = framework::policy(service).await?;
        let authorization = Authorization::for_caller(caller, false, None).map_err(failure)?.at_policy(policy);
        let reply = session_ops::request(&service.writer, Request::Mutate(Box::new(Mutation {
            authorization, generation: service.generation.clone(), key: RequestKey { random: key.random, issued_at: key.issued_at }, command: "_upload".into(), payload: json!({"content":content}), unit: None, revision: 0, action: Action::Work(json!({"upload":content,"directory":dir})), dry_run: false,
        }))).await.map_err(failure)?;
        let operation = match reply {
            Reply::Complete { operation, result } => return Ok((result, Some(operation))),
            Reply::Intent(operation) => operation,
            _ => return Err(error("internal", "unexpected upload intent")),
        };
        let receipt = units::receipt(service, operation.clone()).await?;
        accepted = Some(receipt.operation.clone());
        sink.send(Message::Accepted { id: id.clone(), operation_id: receipt.operation, cursor: receipt.cursor }).await.map_err(invalid)?;
        revalidate(service, caller).await?;
        session_ops::request(&service.writer, Request::ClaimAtPolicy { operation: operation.clone(), policy }).await.map_err(failure)?;
        let host = service.host.clone();
        let data = tokio::task::spawn_blocking(move || -> io::Result<Value> {
            match fs::symlink_metadata(&root) {
                Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => {},
                Ok(_) => return Err(io::Error::other("upload root is not a directory")),
                Err(e) if e.kind() == io::ErrorKind::NotFound => fs::DirBuilder::new().mode(0o700).create(&root)?,
                Err(e) => return Err(e),
            }
            for entry in fs::read_dir(&root)? {
                let entry = entry?;
                let meta = entry.metadata()?;
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if owned_name(&name) && entry.file_type()?.is_dir() && !meta.file_type().is_symlink() && meta.modified()?.elapsed().is_ok_and(|age| age.as_secs() > 7 * 86400) { fs::remove_dir_all(entry.path())?; }
            }
            fs::DirBuilder::new().mode(0o700).create(&dir)?;
            let mut file = file;
            let outcome = unpack(&mut file, Some(&dir));
            match outcome {
                Ok(names) => { File::open(&dir)?.sync_all()?; File::open(&root)?.sync_all()?; Ok(json!({"host":host,"dir":dir,"paths":names.iter().map(|name|dir.join(name)).collect::<Vec<_>>()})) },
                Err(failure) => { fs::remove_dir_all(&dir)?; Err(failure) },
            }
        }).await.map_err(invalid)?.map_err(invalid)?;
        session_ops::request(&service.writer, Request::WorkResult { operation: operation.clone(), result: data.clone() }).await.map_err(failure)?;
        Ok((data, Some(operation)))
    }.await;
    let (envelope, operation_id) = match result {
        Ok((data, operation)) => (
            Envelope::success("_upload", &service.host, data),
            operation.and_then(|id| OperationId::try_from(id).ok()),
        ),
        Err(mut failure) => {
            if let Some(operation) = &accepted {
                failure.details = json!({"operation_id":operation.as_str(),"inspect":format!("airship operation show {}", operation.as_str())});
            }
            (
                Envelope::failure("_upload", &service.host, explain(caller, failure)),
                accepted,
            )
        }
    };
    sink.send(Message::Reply {
        id,
        exit: envelope.exit_code(),
        envelope,
        operation_id,
    })
    .await
}
#[cfg(test)]
mod tests {
    use super::*;
    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> io::Result<Self> {
            let root = std::env::temp_dir().join(format!(
                "airship-upload-fixture-{}",
                engine_units::new_launch_id().map_err(io::Error::other)?
            ));
            fs::DirBuilder::new().mode(0o700).create(&root)?;
            Ok(Self(root))
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn archive_roundtrip_preserves_binary_names_and_independent_links()
    -> Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new()?;
        let source = fixture.0.join("source");
        fs::create_dir(&source)?;
        let bytes: Vec<u8> = (0..1024 * 1024).map(|i| (i % 256) as u8).collect();
        fs::write(source.join("drop test.bin"), &bytes)?;
        fs::hard_link(source.join("drop test.bin"), source.join("independent.bin"))?;
        std::os::unix::fs::symlink("drop test.bin", source.join("skipped"))?;
        let mut archive = archive(
            &[source.clone(), source.join("drop test.bin")],
            &["source".into(), "drop test.bin".into()],
        )
        .map_err(|e| io::Error::other(e.message))?;
        let descriptor = content(&mut archive).map_err(|e| io::Error::other(e.message))?;
        assert!(descriptor.bytes > 2 * 1024 * 1024);
        assert_eq!(unpack(&mut archive, None)?, vec!["source", "drop test.bin"]);
        let destination = fixture.0.join("destination");
        fs::create_dir(&destination)?;
        unpack(&mut archive, Some(&destination))?;
        assert_eq!(fs::read(destination.join("source/drop test.bin"))?, bytes);
        assert_eq!(fs::read(destination.join("source/independent.bin"))?, bytes);
        assert_eq!(fs::read(destination.join("drop test.bin"))?, bytes);
        assert!(!destination.join("source/skipped").exists());
        assert_ne!(
            fs::metadata(destination.join("source/drop test.bin"))?.ino(),
            fs::metadata(destination.join("source/independent.bin"))?.ino()
        );
        Ok(())
    }

    #[test]
    fn extraction_rejects_traversal_links_duplicates_and_truncation() -> io::Result<()> {
        for path in [
            "../outside",
            "/outside",
            "folder/../../outside",
            "folder\\outside",
        ] {
            let mut file = spool()?;
            file.write_all(&header(path, 0, false)?)?;
            file.write_all(&[0; 1024])?;
            assert!(unpack(&mut file, None).is_err());
        }
        let mut file = spool()?;
        file.write_all(&header("same", 0, false)?)?;
        file.write_all(&header("same", 0, false)?)?;
        file.write_all(&[0; 1024])?;
        assert!(unpack(&mut file, None).is_err());
        let mut file = spool()?;
        file.write_all(&header("short", 100, false)?)?;
        file.write_all(b"short")?;
        assert!(unpack(&mut file, None).is_err());
        let mut file = spool()?;
        let mut block = header("link", 0, false)?;
        block[156] = b'2';
        block[148..156].fill(b' ');
        let checksum: u64 = block.iter().map(|b| u64::from(*b)).sum();
        octal(&mut block[148..155], checksum)?;
        block[155] = b' ';
        file.write_all(&block)?;
        file.write_all(&[0; 1024])?;
        assert!(unpack(&mut file, None).is_err());
        Ok(())
    }

    #[test]
    fn pax_paths_roundtrip_and_metadata_cannot_escape() -> Result<(), Box<dyn std::error::Error>> {
        let fixture = Fixture::new()?;
        let leaf = "x".repeat(180);
        let source = fixture.0.join(&leaf);
        fs::write(&source, b"long name")?;
        let mut file = archive(&[source], std::slice::from_ref(&leaf))
            .map_err(|e| io::Error::other(e.message))?;
        assert_eq!(unpack(&mut file, None)?, vec![leaf]);
        assert!(pax(pax_record("path", "../outside").as_bytes()).is_err());
        assert!(pax(pax_record("linkpath", "outside").as_bytes()).is_err());
        assert!(pax(b"999 path=safe\n").is_err());
        Ok(())
    }

    #[test]
    fn timestamps_and_destination_admission_are_bounded() -> io::Result<()> {
        assert_eq!(stamp(0), "19700101T000000Z");
        assert!(owned_name("19700101T000000Z-abcdef"));
        assert!(!owned_name("arbitrary-folder-abcdef"));
        let first = Lease::new("fixture-a").map_err(|e| io::Error::other(e.message))?;
        assert!(Lease::new("fixture-a").is_err());
        let second = Lease::new("fixture-b").map_err(|e| io::Error::other(e.message))?;
        assert!(Lease::new("fixture-c").is_err());
        drop(first);
        drop(second);
        Ok(())
    }
}
