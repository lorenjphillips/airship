use super::*;

pub(super) fn key_forms(secret: &str) -> Vec<String> {
    let bytes = secret.as_bytes();
    let hex = bytes
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let percent = bytes
        .iter()
        .map(|byte| format!("%{byte:02X}"))
        .collect::<String>();
    let html = secret
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#x27;");
    let json = serde_json::to_string(secret).unwrap_or_default();
    let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut base64 = String::new();
    for chunk in bytes.chunks(3) {
        let first = chunk[0] as usize;
        let second = chunk.get(1).copied().unwrap_or(0) as usize;
        let third = chunk.get(2).copied().unwrap_or(0) as usize;
        base64.push(alphabet[first >> 2] as char);
        base64.push(alphabet[((first & 3) << 4) | (second >> 4)] as char);
        base64.push(if chunk.len() > 1 {
            alphabet[((second & 15) << 2) | (third >> 6)] as char
        } else {
            '='
        });
        base64.push(if chunk.len() > 2 {
            alphabet[third & 63] as char
        } else {
            '='
        });
    }
    let partial = secret
        .bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
                (byte as char).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect::<String>();
    let mut escaped = String::new();
    for ch in secret.chars() {
        if ch.is_ascii() {
            escaped.push(ch);
        } else {
            for unit in ch.encode_utf16(&mut [0; 2]) {
                escaped.push_str(&format!("\\u{unit:04x}"));
            }
        }
    }
    vec![
        secret.into(),
        hex.clone(),
        hex.to_ascii_uppercase(),
        percent.clone(),
        percent.to_ascii_lowercase(),
        partial.clone(),
        partial.to_ascii_lowercase(),
        html.clone(),
        html.replace("&#x27;", "&#39;"),
        json.trim_matches('"').into(),
        escaped,
        base64.clone(),
        base64
            .trim_end_matches('=')
            .replace('+', "-")
            .replace('/', "_"),
    ]
}
pub(super) fn secret_in_model(value: &str, secret: &str) -> bool {
    key_forms(secret)
        .iter()
        .any(|form| !form.is_empty() && value.contains(form))
}
pub fn redact_output(
    secret: &SecretInput,
    mut reader: impl std::io::Read,
    writer: impl std::io::Write,
) -> std::io::Result<()> {
    use std::io::Write;
    let patterns = key_forms(secret.expose())
        .into_iter()
        .filter(|form| !form.is_empty())
        .map(String::into_bytes)
        .collect::<Vec<_>>();
    let mut pending = Vec::new();
    let mut writer = std::io::BufWriter::new(writer);
    loop {
        let mut chunk = [0; 8192];
        let size = reader.read(&mut chunk)?;
        pending.extend_from_slice(&chunk[..size]);
        let mut consumed = 0;
        while consumed < pending.len() {
            let remaining = &pending[consumed..];
            if size != 0
                && patterns.iter().any(|pattern| {
                    remaining.len() < pattern.len() && pattern.starts_with(remaining)
                })
            {
                break;
            }
            if let Some(pattern) = patterns
                .iter()
                .filter(|pattern| remaining.starts_with(pattern))
                .max_by_key(|pattern| pattern.len())
            {
                writer.write_all(b"[redacted]")?;
                consumed += pattern.len();
            } else {
                writer.write_all(&pending[consumed..consumed + 1])?;
                consumed += 1;
            }
        }
        pending.drain(..consumed);
        writer.flush()?;
        if size == 0 {
            return Ok(());
        }
    }
}
