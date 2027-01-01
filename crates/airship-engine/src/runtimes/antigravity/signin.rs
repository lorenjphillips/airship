use super::super::accounts::Identity;

pub(in crate::runtimes) fn identity(
    exit: Option<i32>,
    stdout: &[u8],
    stderr: &[u8],
) -> Option<Identity> {
    if stdout.len().saturating_add(stderr.len()) > 65536 {
        return None;
    }
    let output = match (stdout, stderr) {
        (bytes, []) | ([], bytes) => std::str::from_utf8(bytes).ok()?,
        _ => return None,
    };
    if exit == Some(1) && output.trim_end() == "Error: not signed in; run 'agy login' to sign in" {
        return Some(Identity {
            signed_in: Some(false),
            ..Default::default()
        });
    }
    let described = output
        .lines()
        .next()?
        .strip_prefix("Signed in as ")?
        .strip_suffix('.')?;
    if exit != Some(0)
        || described.trim().is_empty()
        || described.len() > 512
        || described.chars().any(char::is_control)
    {
        return None;
    }
    let email = described
        .strip_suffix(')')
        .and_then(|named| named.split_once(" ("))
        .map_or(described, |(email, _)| email);
    Some(Identity {
        signed_in: Some(true),
        email: address(email).then(|| email.to_owned()),
        plan: None,
    })
}

fn address(email: &str) -> bool {
    email.len() <= 256
        && email.split_once('@').is_some_and(|(local, domain)| {
            !local.is_empty() && !domain.is_empty() && !domain.contains('@')
        })
        && !email.contains(['(', ')', '<', '>'])
        && !email.chars().any(char::is_whitespace)
}

pub(in crate::runtimes) fn authorization_url(url: &str) -> bool {
    let Some(query) = url.strip_prefix("https://accounts.google.com/o/oauth2/auth?") else {
        return false;
    };
    let mut names = std::collections::BTreeSet::new();
    for field in query.split('&') {
        let Some((name, value)) = field.split_once('=') else {
            return false;
        };
        if !names.insert(name) || value.is_empty() || value.len() > 2048 {
            return false;
        }
        match name {
            "redirect_uri"
                if matches!(
                    value,
                    "https://antigravity.google/oauth-callback"
                        | "https%3A%2F%2Fantigravity.google%2Foauth-callback"
                        | "https%3a%2f%2fantigravity.google%2foauth-callback"
                ) => {}
            "response_type" if value == "code" => {}
            "client_id"
            | "scope"
            | "state"
            | "code_challenge"
            | "code_challenge_method"
            | "access_type"
            | "prompt"
            | "include_granted_scopes" => {}
            _ => return false,
        }
    }
    names.contains("redirect_uri") && names.contains("response_type")
}
