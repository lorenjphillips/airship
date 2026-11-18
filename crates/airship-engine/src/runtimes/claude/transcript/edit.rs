pub(super) fn edit_diff(path: &str, old: &str, new: &str) -> String {
    if old == new {
        return "\n".into();
    }
    let before: Vec<_> = old.lines().collect();
    let after: Vec<_> = new.lines().collect();
    let range = |len: usize| match len {
        0 => "0,0".into(),
        1 => "1".into(),
        _ => format!("1,{len}"),
    };
    let mut patch = format!(
        "--- a/{path}\n+++ b/{path}\n@@ -{} +{} @@\n",
        range(before.len()),
        range(after.len())
    );
    for line in before {
        patch.push('-');
        patch.push_str(line);
        patch.push('\n');
    }
    for line in after {
        patch.push('+');
        patch.push_str(line);
        patch.push('\n');
    }
    patch
}
