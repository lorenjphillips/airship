use super::{Delta, Result, git, git_output, session::error, words};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::BTreeMap, ffi::OsString, path::Path};

const REMOTES: usize = 16;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tracking {
    pub remotes: Vec<Remote>,
    pub refs: Vec<Tracked>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream: Option<Upstream>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub settings: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Remote {
    pub name: String,
    pub fetch: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub push: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tracked {
    pub name: String,
    pub commit: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Upstream {
    pub remote: String,
    pub branch: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Refusal {
    Credentials,
    Unsupported,
}

pub(crate) fn address(value: &str) -> std::result::Result<(), Refusal> {
    let part = |text: &str| !text.is_empty() && !text.starts_with('-');
    let login = |text: &str| {
        part(text)
            && text
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"._-~+:[]".contains(&byte))
    };
    if value.len() > 2048 || value.contains(|c: char| c.is_control() || c.is_whitespace()) {
        return Err(Refusal::Unsupported);
    }
    if value.contains(['?', '#']) {
        return Err(Refusal::Credentials);
    }
    if let Some((scheme, rest)) = value.split_once("://") {
        let authority = rest.split('/').next().unwrap_or_default();
        let (user, host) = match authority.rsplit_once('@') {
            Some((user, host)) => (Some(user), host),
            None => (None, authority),
        };
        let private = match scheme {
            "https" => user.is_some(),
            "ssh" => user.is_some_and(|user| user.contains(':')),
            _ => return Err(Refusal::Unsupported),
        };
        if private {
            return Err(Refusal::Credentials);
        }
        let path = rest.get(authority.len() + 1..).unwrap_or_default();
        return if login(host) && user.is_none_or(login) && !path.is_empty() {
            Ok(())
        } else {
            Err(Refusal::Unsupported)
        };
    }
    let account = value
        .split_once(':')
        .filter(|(_, path)| part(path) && !path.starts_with(':'))
        .and_then(|(account, _)| account.split_once('@'));
    match account {
        Some((user, host)) if login(user) && login(host) => Ok(()),
        _ => Err(Refusal::Unsupported),
    }
}

fn remote_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 100
        && !name.starts_with(['-', '.', '/'])
        && !name.ends_with(['.', '/'])
        && !name.contains("..")
        && !name.contains("//")
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-/".contains(&byte))
}

fn carried(branch: Option<&str>) -> Vec<String> {
    let push = branch
        .and_then(|branch| branch.strip_prefix("refs/heads/"))
        .map(|short| format!("branch.{short}.pushRemote"));
    [
        "user.name",
        "user.email",
        "remote.pushDefault",
        "core.autocrlf",
        "core.eol",
    ]
    .map(String::from)
    .into_iter()
    .chain(push)
    .collect()
}

fn setting(key: &str, value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 256
        && !value.contains(char::is_control)
        && match key {
            "core.autocrlf" => matches!(value, "true" | "false" | "input"),
            "core.eol" => matches!(value, "lf" | "crlf" | "native"),
            _ => key.starts_with("user.") || remote_name(value),
        }
}

fn conversion(source: &Path, key: &str) -> Result<Option<String>> {
    let value = optional(source, &["config", "--type=bool-or-str", "--get", key])?
        .map(|value| value.to_ascii_lowercase());
    match value {
        Some(value) if !setting(key, &value) => Err(error(format!(
            "The project setting {key} has a value that cannot travel: {}",
            value.escape_default()
        ))),
        value => Ok(value),
    }
}

fn reference(source: &Path, name: &str, prefix: &str) -> Result<bool> {
    Ok(name
        .strip_prefix(prefix)
        .is_some_and(|short| !short.is_empty() && !short.starts_with('-'))
        && git_output(source, &words(&["check-ref-format", name]))?
            .status
            .success())
}

fn optional(source: &Path, args: &[&str]) -> Result<Option<String>> {
    let output = git_output(source, &words(args))?;
    if !output.status.success() {
        return Ok(None);
    }
    Ok(Some(
        String::from_utf8(output.stdout)
            .map_err(error)?
            .trim_end_matches('\n')
            .to_owned(),
    ))
}

fn values(source: &Path, key: &str) -> Result<Vec<String>> {
    Ok(optional(source, &["config", "-z", "--get-all", key])?
        .unwrap_or_default()
        .split('\0')
        .filter(|value| !value.is_empty())
        .map(String::from)
        .collect())
}

pub(super) fn current(source: &Path) -> Result<Option<String>> {
    optional(source, &["symbolic-ref", "--quiet", "HEAD"])
}

fn inspect(source: &Path) -> Result<Vec<(String, std::result::Result<Remote, Refusal>)>> {
    let names = optional(source, &["remote"])?.unwrap_or_default();
    let mut remotes = Vec::new();
    for name in names.lines().filter(|name| !name.is_empty()) {
        if remotes.len() >= REMOTES || !remote_name(name) {
            remotes.push((name.into(), Err(Refusal::Unsupported)));
            continue;
        }
        let fetch = values(source, &format!("remote.{name}.url"))?;
        let push = values(source, &format!("remote.{name}.pushurl"))?;
        let refused = fetch
            .iter()
            .chain(&push)
            .filter_map(|value| address(value).err())
            .max_by_key(|refusal| *refusal == Refusal::Credentials);
        let entry = match refused {
            Some(refusal) => Err(refusal),
            None if fetch.is_empty() => Err(Refusal::Unsupported),
            None => Ok(Remote {
                head: optional(
                    source,
                    &[
                        "symbolic-ref",
                        "--quiet",
                        &format!("refs/remotes/{name}/HEAD"),
                    ],
                )?
                .filter(|head| head.starts_with(&format!("refs/remotes/{name}/"))),
                name: name.into(),
                fetch,
                push,
            }),
        };
        remotes.push((name.into(), entry));
    }
    Ok(remotes)
}

pub(super) struct Followed {
    pub source: String,
    landed: String,
}

pub(super) fn capture(source: &Path, branch: Option<&str>) -> Result<(Tracking, Vec<Followed>)> {
    let remotes: Vec<_> = inspect(source)?
        .into_iter()
        .filter_map(|(_, remote)| remote.ok())
        .collect();
    let mut upstream = None;
    if let Some(short) = branch.and_then(|branch| branch.strip_prefix("refs/heads/")) {
        let remote = values(source, &format!("branch.{short}.remote"))?.pop();
        let branch = values(source, &format!("branch.{short}.merge"))?.pop();
        if let (Some(remote), Some(branch)) = (remote, branch)
            && remotes.iter().any(|known| known.name == remote)
            && reference(source, &branch, "refs/heads/")?
        {
            upstream = Some(Upstream { remote, branch });
        }
    }
    let mut followed: Vec<_> = remotes
        .iter()
        .filter_map(|remote| remote.head.clone())
        .map(|name| Followed {
            source: name.clone(),
            landed: name,
        })
        .collect();
    if let (Some(branch), Some(upstream)) = (branch, &upstream) {
        let tracked = git(
            source,
            &words(&["for-each-ref", "--format=%(upstream)", branch]),
        )?;
        let tracked = String::from_utf8(tracked).map_err(error)?;
        let landed = format!(
            "refs/remotes/{}/{}",
            upstream.remote,
            upstream.branch.trim_start_matches("refs/heads/")
        );
        if !tracked.trim().is_empty() && followed.iter().all(|known| known.landed != landed) {
            followed.push(Followed {
                source: tracked.trim().into(),
                landed,
            });
        }
    }
    let mut present = Vec::new();
    for entry in followed {
        if commit(source, &entry.source)?.is_some() {
            present.push(entry);
        }
    }
    let mut settings = BTreeMap::new();
    for key in carried(branch) {
        let value = if key.starts_with("core.") {
            conversion(source, &key)?
        } else {
            values(source, &key)?.pop()
        };
        if let Some(value) = value.filter(|value| setting(&key, value)) {
            settings.insert(key, value);
        }
    }
    let tracking = Tracking {
        remotes,
        refs: Vec::new(),
        upstream,
        settings,
    };
    Ok((tracking, present))
}

fn commit(source: &Path, name: &str) -> Result<Option<String>> {
    optional(
        source,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{name}^{{commit}}"),
        ],
    )
}

pub(super) fn bundled(
    source: &Path,
    archive: &Path,
    followed: &[Followed],
) -> Result<Vec<Tracked>> {
    let heads = git(
        source,
        &[
            "bundle".into(),
            "list-heads".into(),
            archive.as_os_str().into(),
        ],
    )?;
    let heads = String::from_utf8(heads).map_err(error)?;
    Ok(heads
        .lines()
        .filter_map(|line| line.split_once(' '))
        .filter_map(|(commit, name)| {
            let entry = followed.iter().find(|entry| entry.source == name)?;
            Some(Tracked {
                name: entry.landed.clone(),
                commit: commit.into(),
            })
        })
        .collect())
}

fn validate(destination: &Path, tracking: &Tracking, branch: Option<&str>) -> Result<()> {
    let known = |name: &str| tracking.remotes.iter().any(|remote| remote.name == name);
    let owned = |name: &str| {
        tracking
            .remotes
            .iter()
            .any(|remote| name.starts_with(&format!("refs/remotes/{}/", remote.name)))
    };
    let digits = |text: &str| text.bytes().all(|byte| byte.is_ascii_hexdigit());
    let mut valid = tracking.remotes.len() <= REMOTES
        && tracking.refs.len() <= REMOTES + 1
        && tracking
            .refs
            .iter()
            .all(|tracked| matches!(tracked.commit.len(), 40 | 64) && digits(&tracked.commit))
        && tracking.remotes.iter().all(|remote| {
            remote_name(&remote.name)
                && !remote.fetch.is_empty()
                && remote.fetch.len() + remote.push.len() <= REMOTES
                && remote
                    .fetch
                    .iter()
                    .chain(&remote.push)
                    .all(|value| address(value).is_ok())
                && remote
                    .head
                    .as_ref()
                    .is_none_or(|head| head.starts_with(&format!("refs/remotes/{}/", remote.name)))
        })
        && tracking
            .upstream
            .as_ref()
            .is_none_or(|upstream| known(&upstream.remote))
        && tracking
            .settings
            .iter()
            .all(|(key, value)| carried(branch).contains(key) && setting(key, value));
    for name in tracking.refs.iter().map(|tracked| &tracked.name).chain(
        tracking
            .remotes
            .iter()
            .filter_map(|remote| remote.head.as_ref()),
    ) {
        valid = valid && owned(name) && reference(destination, name, "refs/remotes/")?;
    }
    for name in branch.into_iter().chain(
        tracking
            .upstream
            .as_ref()
            .map(|upstream| upstream.branch.as_str()),
    ) {
        valid = valid && reference(destination, name, "refs/heads/")?;
    }
    valid
        .then_some(())
        .ok_or_else(|| error("workspace branch or remote record is invalid"))
}

pub(super) fn restore(destination: &Path, bundle: &Path, delta: &Delta, head: &str) -> Result<()> {
    let Some(tracking) = &delta.tracking else {
        return Ok(());
    };
    validate(destination, tracking, delta.branch.as_deref())?;
    if !tracking.refs.is_empty() {
        let mut args: Vec<OsString> = vec![
            "fetch".into(),
            "--no-tags".into(),
            bundle.join("history.bundle").into(),
        ];
        args.extend(
            tracking
                .refs
                .iter()
                .map(|tracked| format!("{}:{}", tracked.commit, tracked.name).into()),
        );
        git(destination, &args)?;
        for tracked in &tracking.refs {
            if commit(destination, &tracked.name)?.as_ref() != Some(&tracked.commit) {
                return Err(error("prepared remote branch differs from its record"));
            }
        }
    }
    let set = |key: &str, value: &str| -> Result<()> {
        git(destination, &words(&["config", "--add", key, value])).map(|_| ())
    };
    for remote in &tracking.remotes {
        let name = &remote.name;
        for value in &remote.fetch {
            set(&format!("remote.{name}.url"), value)?;
        }
        for value in &remote.push {
            set(&format!("remote.{name}.pushurl"), value)?;
        }
        set(
            &format!("remote.{name}.fetch"),
            &format!("+refs/heads/*:refs/remotes/{name}/*"),
        )?;
        if let Some(head) = &remote.head
            && tracking.refs.iter().any(|tracked| &tracked.name == head)
        {
            git(
                destination,
                &words(&["symbolic-ref", &format!("refs/remotes/{name}/HEAD"), head]),
            )?;
        }
    }
    for (key, value) in &tracking.settings {
        set(key, value)?;
    }
    if let Some(branch) = &delta.branch {
        git(destination, &words(&["update-ref", branch, head]))?;
        git(destination, &words(&["symbolic-ref", "HEAD", branch]))?;
        if let (Some(short), Some(upstream)) =
            (branch.strip_prefix("refs/heads/"), &tracking.upstream)
        {
            set(&format!("branch.{short}.remote"), &upstream.remote)?;
            set(&format!("branch.{short}.merge"), &upstream.branch)?;
        }
    }
    Ok(())
}

pub(crate) fn remote_check(source: &Path) -> Value {
    use crate::moves::options::check;
    let id = "ws.repo_config";
    let stays = "other repository settings and hooks stay on the source";
    let remotes = match inspect(source) {
        Ok(remotes) => remotes,
        Err(failure) => {
            return check(
                id,
                "warn",
                format!("Remotes could not be read: {}", failure.message),
                "Add the remotes on the destination after the move",
            );
        }
    };
    let left: Vec<_> = remotes
        .iter()
        .filter_map(|(name, remote)| {
            let reason = match remote.as_ref().err()? {
                Refusal::Credentials => "its address contains sign-in details",
                Refusal::Unsupported => "only https and ssh addresses travel",
            };
            Some(format!("{} ({reason})", name.escape_default()))
        })
        .collect();
    if !left.is_empty() {
        return check(
            id,
            "warn",
            format!("Remotes left behind: {}; {stays}", left.join(", ")),
            "Add these remotes on the destination after the move",
        );
    }
    check(
        id,
        "info",
        if remotes.is_empty() {
            format!("The project has no remotes; {stays}")
        } else {
            format!("Remotes and the project's commit author travel; {stays}")
        },
        "",
    )
}
