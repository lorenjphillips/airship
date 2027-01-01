use super::*;
use serde_json::Map;

pub(super) fn parse(
    spec: &CommandSpec,
    tail: Vec<String>,
) -> Result<(ArgMatches, Map<String, Value>), ErrorRecord> {
    let mut flags = Map::new();
    let args = if spec.id == CommandId::Lane || spec.passthrough {
        split(spec, tail, &mut flags)?
    } else {
        tail
    };
    let matches = command_parser(spec)
        .try_get_matches_from(args)
        .map_err(|e| {
            usage(
                "bad_args",
                parse_message(&e),
                Some(&format!("airship help {}", spec.id.wire())),
            )
        })?;
    Ok((matches, flags))
}

fn split(
    spec: &CommandSpec,
    tail: Vec<String>,
    flags: &mut Map<String, Value>,
) -> Result<Vec<String>, ErrorRecord> {
    let mut args = Vec::new();
    let mut tokens = tail.into_iter().peekable();
    let mut has_role = false;
    while let Some(token) = tokens.next() {
        let (option, inline) = token
            .split_once('=')
            .map_or((token.as_str(), None), |(k, v)| (k, Some(v)));
        if let Some(arg) = spec
            .args
            .iter()
            .chain(GLOBAL_FLAGS)
            .find(|arg| arg.flags.contains(&option))
        {
            let takes_value = arg.kind != ArgType::Bool && inline.is_none();
            args.push(token);
            if takes_value {
                args.extend(tokens.next());
            }
        } else if spec.passthrough {
            continue;
        } else if token == "--" {
            args.push(token);
            args.extend(tokens);
            break;
        } else if let Some(name) = option.strip_prefix("--") {
            if !has_role {
                return Err(usage(
                    "bad_args",
                    format!("unexpected option {option} before the role"),
                    Some("Put role flags after the role and reference."),
                ));
            }
            if name.is_empty() || name.starts_with('-') {
                return Err(ErrorRecord::usage(format!("invalid option {option}")));
            }
            let value = inline
                .map(String::from)
                .or_else(|| tokens.next_if(|next| !next.starts_with('-')))
                .map_or(Value::Bool(true), Value::String);
            if flags.insert(name.into(), value).is_some() {
                return Err(ErrorRecord::usage(format!("{option} given twice")));
            }
        } else {
            has_role |= !token.starts_with('-');
            args.push(token);
        }
    }
    Ok(args)
}
