use serde_json::{Value, json};

pub(super) fn descriptor(index: usize, payload: Option<&str>) -> Value {
    json!({
        "name": format!("Image {}", index + 1),
        "kind": "image",
        "size": payload.and_then(decoded_size),
    })
}

fn decoded_size(payload: &str) -> Option<usize> {
    let mut symbols = 0usize;
    let mut padding = 0;
    for byte in payload.bytes() {
        match byte {
            b'=' if padding < 2 => padding += 1,
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'+' | b'/' if padding == 0 => symbols += 1,
            whitespace if whitespace.is_ascii_whitespace() => (),
            _ => return None,
        }
    }
    if symbols % 4 == 1 || (padding != 0 && !(symbols + padding).is_multiple_of(4)) {
        return None;
    }
    Some(symbols / 4 * 3 + (symbols % 4).saturating_sub(1))
}
