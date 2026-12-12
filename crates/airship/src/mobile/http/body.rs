use super::Failure;
use std::collections::BTreeMap;

pub(super) fn flat_object(bytes: &[u8]) -> Result<BTreeMap<String, String>, Failure> {
    fn whitespace(bytes: &[u8], position: &mut usize) {
        while bytes
            .get(*position)
            .is_some_and(|byte| b" \t\r\n".contains(byte))
        {
            *position += 1;
        }
    }
    fn string(bytes: &[u8], position: &mut usize) -> Result<String, Failure> {
        if bytes.get(*position) != Some(&b'"') {
            return Err(Failure::refused(400));
        }
        let start = *position;
        *position += 1;
        let mut escaped = false;
        while let Some(byte) = bytes.get(*position).copied() {
            *position += 1;
            if !escaped && byte == b'"' {
                return serde_json::from_slice(&bytes[start..*position])
                    .map_err(|_| Failure::refused(400));
            }
            escaped = !escaped && byte == b'\\';
        }
        Err(Failure::refused(400))
    }
    let mut position = 0;
    whitespace(bytes, &mut position);
    if bytes.get(position) != Some(&b'{') {
        return Err(Failure::refused(400));
    }
    position += 1;
    whitespace(bytes, &mut position);
    let mut fields = BTreeMap::new();
    if bytes.get(position) == Some(&b'}') {
        position += 1;
    } else {
        loop {
            let key = string(bytes, &mut position)?;
            whitespace(bytes, &mut position);
            if bytes.get(position) != Some(&b':') {
                return Err(Failure::refused(400));
            }
            position += 1;
            whitespace(bytes, &mut position);
            let value = string(bytes, &mut position)?;
            if fields.insert(key, value).is_some() {
                return Err(Failure::refused(400));
            }
            whitespace(bytes, &mut position);
            match bytes.get(position) {
                Some(b',') => {
                    position += 1;
                    whitespace(bytes, &mut position);
                }
                Some(b'}') => {
                    position += 1;
                    break;
                }
                _ => return Err(Failure::refused(400)),
            }
        }
    }
    whitespace(bytes, &mut position);
    if position != bytes.len() {
        return Err(Failure::refused(400));
    }
    Ok(fields)
}
