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
