pub(crate) fn native_body_v1(text: &str) -> &str {
    let Some(rest) = text.strip_prefix("\n\n<pasted_content id=\"") else {
        return text;
    };
    let Some((id, rest)) = rest.split_once("\">\n") else {
        return text;
    };
    if !paste_id(id) {
        return text;
    }
    let Some((body, closing)) = rest.rsplit_once("\n</pasted_content id=\"") else {
        return text;
    };
    if closing.strip_suffix("\">\n") != Some(id) {
        return text;
    }
    body
}

fn paste_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn holds_two_pastes(text: &str, whole: &str) -> bool {
    let opening = text.trim_start().split_once('\n').map(|(tag, _)| tag);
    opening.is_some_and(|opening| {
        let closing = format!("\n{}", opening.replacen('<', "</", 1));
        whole
            .split_once(&closing)
            .is_some_and(|(_, after)| after.contains(&format!("{opening}\n")))
    })
}

pub(crate) fn submitted_body(text: &str) -> Option<String> {
    let whole = native_body_v1(text);
    if whole != text && !holds_two_pastes(text, whole) {
        return Some(whole.to_owned());
    }
    let mut body = String::new();
    let mut rest = text;
    while let Some((typed, opened)) = rest.split_once("<pasted_content id=\"") {
        let (id, inner) = opened.split_once("\">\n").filter(|(id, _)| paste_id(id))?;
        let (pasted, after) = inner.split_once(&format!("\n</pasted_content id=\"{id}\">"))?;
        body.push_str(typed);
        body.push_str(pasted);
        rest = after;
    }
    body.push_str(rest);
    (body != text).then_some(body)
}
