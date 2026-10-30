use airship_protocol::public::ErrorRecord;
use serde_json::{Value, json};
use std::path::Path;

pub fn origin(value: &str) -> Result<String, ErrorRecord> {
    let invalid = || {
        crate::config::document::error(
            "invalid_value",
            "--https-origin needs an HTTPS origin with no path or credentials",
        )
    };
    if value.bytes().any(|byte| !(33..127).contains(&byte)) {
        return Err(invalid());
    }
    let authority = value
        .strip_prefix("https://")
        .ok_or_else(invalid)?
        .strip_suffix('/')
        .unwrap_or_else(|| value.strip_prefix("https://").unwrap_or_default());
    if authority.len() > 253 || authority.contains(['/', '@', '?', '#']) {
        return Err(invalid());
    }
    let (hostname, port) = match authority.split_once(':') {
        Some((hostname, port)) => {
            if port.is_empty() || port.len() > 5 || !port.bytes().all(|byte| byte.is_ascii_digit())
            {
                return Err(invalid());
            }
            let port = port.parse::<u16>().map_err(|_| invalid())?;
            if port == 0 {
                return Err(invalid());
            }
            (hostname, Some(port))
        }
        None => (authority, None),
    };
    if hostname.split('.').any(|part| {
        part.is_empty()
            || part.len() > 63
            || part.starts_with('-')
            || part.ends_with('-')
            || !part
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    }) {
        return Err(invalid());
    }
    Ok(format!(
        "https://{}{}",
        hostname.to_ascii_lowercase(),
        port.filter(|port| *port != 443)
            .map(|port| format!(":{port}"))
            .unwrap_or_default()
    ))
}

pub fn plan(home: &Path, https_origin: &str, port: u64) -> Result<Value, ErrorRecord> {
    if !(1..=65535).contains(&port) {
        return Err(crate::config::document::error(
            "invalid_value",
            "port must be between 1 and 65535",
        ));
    }
    Ok(
        json!({"bind":"127.0.0.1","port":port,"https_origin":origin(https_origin)?,"token_file":home.join("mobile.token"),"foreground":true}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn proxy_origin_has_no_credential_path_or_ambiguous_authority()
    -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(
            origin("https://EXAMPLE.test:443/").map_err(|error| error.message)?,
            "https://example.test"
        );
        assert_eq!(
            origin("https://example.test:8443").map_err(|error| error.message)?,
            "https://example.test:8443"
        );
        for value in [
            "http://example.test",
            "https://user@example.test",
            "https://example.test/path",
            "https://example.test?x",
            "https://example.test#x",
            "https://example.test:0",
            "https://example.test:65536",
            "https://example..test",
            "https://-example.test",
            "https://example.test\n",
            "https://[::1]",
            "https://example.test//",
        ] {
            assert!(origin(value).is_err(), "{value}");
        }
        assert!(plan(Path::new("/fixture"), "https://example.test", 0).is_err());
        Ok(())
    }
}

pub fn read_token(home: &Path, uid: u32) -> Result<String, ErrorRecord> {
    use std::{
        fs,
        io::Read,
        os::unix::fs::{MetadataExt, OpenOptionsExt},
    };
    let invalid = || {
        crate::config::document::error(
            "mobile_token_invalid",
            "mobile credential is missing or unsafe",
        )
    };
    let path = home.join("mobile.token");
    let before = fs::symlink_metadata(&path).map_err(|_| invalid())?;
    if !before.is_file()
        || before.file_type().is_symlink()
        || before.uid() != uid
        || before.mode() & 0o777 != 0o600
        || before.nlink() != 1
        || !(64..=65).contains(&before.len())
    {
        return Err(invalid());
    }
    let mut file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(&path)
        .map_err(|_| invalid())?;
    let opened = file.metadata().map_err(|_| invalid())?;
    if opened.dev() != before.dev()
        || opened.ino() != before.ino()
        || opened.uid() != uid
        || opened.mode() & 0o777 != 0o600
        || opened.nlink() != 1
    {
        return Err(invalid());
    }
    let mut bytes = Vec::new();
    (&mut file)
        .take(66)
        .read_to_end(&mut bytes)
        .map_err(|_| invalid())?;
    let after = file.metadata().map_err(|_| invalid())?;
    let named = fs::symlink_metadata(&path).map_err(|_| invalid())?;
    if after.dev() != named.dev()
        || after.ino() != named.ino()
        || after.len() != opened.len()
        || after.mtime() != opened.mtime()
        || after.mtime_nsec() != opened.mtime_nsec()
        || after.ctime() != opened.ctime()
        || after.ctime_nsec() != opened.ctime_nsec()
    {
        return Err(invalid());
    }
    if bytes.len() == 65 && bytes.last() == Some(&b'\n') {
        bytes.pop();
    }
    if bytes.len() != 64
        || !bytes
            .iter()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(byte))
    {
        return Err(invalid());
    }
    String::from_utf8(bytes).map_err(|_| invalid())
}

pub(crate) fn issue_token(
    paths: &super::Paths,
    owner: &super::OwnerLock,
) -> super::storage::Result<Result<Value, ErrorRecord>> {
    use std::{
        fs,
        io::Write,
        os::unix::fs::{MetadataExt, OpenOptionsExt},
    };
    owner.validate()?;
    let path = paths.home().join("mobile.token");
    let uid = fs::metadata(paths.home())?.uid();
    match fs::symlink_metadata(&path) {
        Ok(_) => {
            return Ok(
                read_token(paths.home(), uid).map(|_| serde_json::json!({"token_file":path}))
            );
        }
        Err(failure) if failure.kind() == std::io::ErrorKind::NotFound => {}
        Err(failure) => return Err(failure.into()),
    }
    let temporary = paths.home().join(format!(
        ".mobile-token-{}",
        crate::operations::random_hex(16)?
    ));
    let result = (|| -> super::storage::Result<()> {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        file.write_all(crate::operations::random_hex(32)?.as_bytes())?;
        file.sync_all()?;
        owner.validate()?;
        match fs::hard_link(&temporary, &path) {
            Ok(()) => {}
            Err(failure) if failure.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(failure) => return Err(failure.into()),
        }
        fs::remove_file(&temporary)?;
        fs::File::open(paths.home())?.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result?;
    Ok(read_token(paths.home(), uid).map(|_| serde_json::json!({"token_file":path})))
}

#[cfg(test)]
mod credential_tests {
    use super::*;
    use std::{
        fs,
        os::unix::fs::{MetadataExt, PermissionsExt, symlink},
    };
    #[test]
    fn credentials_are_private_stable_and_revoked_by_removal()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!(
            "airship-mobile-{}",
            crate::operations::random_hex(16)?
        ));
        fs::create_dir(&root)?;
        let outcome = (|| -> Result<(), Box<dyn std::error::Error>> {
            let uid = fs::metadata(&root)?.uid();
            let paths = super::super::Paths::resolve(&root.join("home"), uid)?;
            let owner = paths.acquire_owner()?;
            issue_token(&paths, &owner)?.map_err(|failure| failure.message)?;
            let first = read_token(paths.home(), uid).map_err(|failure| failure.message)?;
            issue_token(&paths, &owner)?.map_err(|failure| failure.message)?;
            assert_eq!(
                read_token(paths.home(), uid).map_err(|failure| failure.message)?,
                first
            );
            let path = paths.home().join("mobile.token");
            fs::set_permissions(&path, fs::Permissions::from_mode(0o644))?;
            assert!(issue_token(&paths, &owner)?.is_err());
            fs::remove_file(&path)?;
            assert!(read_token(paths.home(), uid).is_err());
            issue_token(&paths, &owner)?.map_err(|failure| failure.message)?;
            assert_ne!(
                read_token(paths.home(), uid).map_err(|failure| failure.message)?,
                first
            );
            fs::remove_file(&path)?;
            symlink(root.join("unrelated"), &path)?;
            assert!(issue_token(&paths, &owner)?.is_err());
            assert!(!root.join("unrelated").exists());
            Ok(())
        })();
        fs::remove_dir_all(root)?;
        outcome
    }
}
