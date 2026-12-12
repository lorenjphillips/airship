use super::{Failure, flat_object, target};
use serde_json::{Value, json};

pub(super) fn decode(value: &str) -> Result<String, Failure> {
    let mut result = Vec::new();
    let mut input = value.bytes();
    while let Some(byte) = input.next() {
        match byte {
            b'%' => {
                let high = input
                    .next()
                    .and_then(|byte| (byte as char).to_digit(16))
                    .ok_or_else(|| Failure::refused(400))?;
                let low = input
                    .next()
                    .and_then(|byte| (byte as char).to_digit(16))
                    .ok_or_else(|| Failure::refused(400))?;
                result.push((high * 16 + low) as u8);
            }
            byte => result.push(byte),
        }
    }
    String::from_utf8(result).map_err(|_| Failure::refused(400))
}

pub(super) fn target_only(query: &str) -> Result<String, Failure> {
    let value = query
        .strip_prefix("target=")
        .ok_or_else(|| Failure::refused(400))?;
    if value.contains(['&', '#', '?']) {
        return Err(Failure::refused(400));
    }
    let value = decode(value)?;
    target(&value)?;
    Ok(value)
}

fn hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

fn unit_id(value: &str) -> bool {
    value.split_once(":u-").is_some_and(|(_, id)| hex(id, 32))
}

pub(super) fn dialog_read(query: &str) -> Result<Value, Failure> {
    let name = target_only(query)?;
    if !unit_id(&name) {
        return Err(Failure::refused(400));
    }
    Ok(json!({"target":name,"review":"read"}))
}

pub(super) fn dialog_reply(body: &[u8]) -> Result<Value, Failure> {
    let invalid = || Failure::refused(400);
    let mut fields = flat_object(body)?;
    let name = fields.remove("target").ok_or_else(invalid)?;
    target(&name)?;
    let kind = fields.remove("kind").ok_or_else(invalid)?;
    let fingerprint = fields.remove("fingerprint").ok_or_else(invalid)?;
    let choose = fields.remove("choose").ok_or_else(invalid)?;
    let index = choose.parse::<u8>().map_err(|_| invalid())?;
    if !fields.is_empty()
        || !unit_id(&name)
        || !matches!(kind.as_str(), "permission" | "question")
        || !hex(&fingerprint, 40)
        || !(1..=32).contains(&index)
        || index.to_string() != choose
    {
        return Err(invalid());
    }
    Ok(
        json!({"target":name,"review":kind,"fingerprint":fingerprint,"choose":choose,"operator":true}),
    )
}
