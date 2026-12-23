use super::super::tracking::{Refusal, address, current};
use super::*;

const ADDRESS: &str = "https://example.invalid/team/project.git";

fn read(directory: &Path, args: &[&str]) -> Result<String> {
    Ok(String::from_utf8(git(directory, &words(args))?)
        .map_err(error)?
        .trim()
        .into())
}

pub(super) fn followed() -> Result<Fixture> {
    let f = Fixture::new()?;
    f.init()?;
    f.put("file", b"pushed\n")?;
    f.commit()?;
    for args in [
        &["remote", "add", "origin", ADDRESS] as &[&str],
        &["update-ref", "refs/remotes/origin/main", "HEAD"],
        &["update-ref", "refs/remotes/elsewhere/work", "HEAD"],
        &[
            "config",
            "remote.origin.fetch",
            "+refs/heads/main:refs/remotes/origin/main",
        ],
        &[
            "config",
            "--add",
            "remote.origin.fetch",
            "+refs/heads/work:refs/remotes/elsewhere/work",
        ],
        &[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/main",
        ],
        &["config", "branch.work.remote", "origin"],
        &["config", "branch.work.merge", "refs/heads/work"],
        &["config", "branch.work.pushRemote", "copy"],
        &["config", "user.name", "Project Author"],
        &["config", "core.sshCommand", "run"],
    ] {
        git(&f.source, &words(args))?;
    }
    f.put("file", b"not pushed\n")?;
    f.commit()?;
    Ok(f)
}

#[test]
fn branch_upstream_and_remote_survive_two_moves() -> Result<()> {
    let f = followed()?;
    f.land()?;
    let bundle = session::directory(&f.root, Path::new("second-bundle"))?;
    let second = session::directory(&f.root, Path::new("second"))?;
    let manifest = snapshot(&f.destination, &bundle)?;
    prepare(&bundle, &second, &digest(&manifest)?)?;
    for landed in [&f.destination, &second] {
        for (args, expected) in [
            (&["symbolic-ref", "HEAD"] as &[&str], "refs/heads/work"),
            (&["remote", "get-url", "origin"], ADDRESS),
            (
                &["rev-parse", "--abbrev-ref", "work@{upstream}"],
                "origin/work",
            ),
            (&["rev-list", "--count", "work@{upstream}..work"], "1"),
            (
                &["symbolic-ref", "refs/remotes/origin/HEAD"],
                "refs/remotes/origin/main",
            ),
            (&["config", "branch.work.pushRemote"], "copy"),
            (&["config", "user.name"], "Project Author"),
        ] {
            assert_eq!(read(landed, args)?, expected);
        }
        assert!(read(landed, &["config", "core.sshCommand"]).is_err());
    }
    Ok(())
}

#[test]
fn detached_sources_and_older_records_land_without_a_branch() -> Result<()> {
    let f = followed()?;
    git(&f.source, &words(&["checkout", "--quiet", "--detach"]))?;
    f.land()?;
    assert_eq!(current(&f.destination)?, None);
    assert_eq!(read(&f.destination, &["remote"])?, "origin");

    let f = followed()?;
    let mut manifest = snapshot(&f.source, &f.bundle)?;
    manifest
        .delta
        .as_mut()
        .ok_or_else(|| error("missing delta"))?
        .tracking = None;
    fs::write(
        f.bundle.join("workspace.json"),
        serde_json::to_vec(&manifest).map_err(error)?,
    )
    .map_err(error)?;
    prepare(&f.bundle, &f.destination, &digest(&manifest)?)?;
    assert_eq!(current(&f.destination)?, None);
    Ok(())
}

#[test]
fn remote_addresses_carry_only_without_sign_in_details() -> Result<()> {
    for (value, expected) in [
        (ADDRESS, Ok(())),
        ("ssh://git@example.invalid:2222/team/project.git", Ok(())),
        ("git@example.invalid:team/project.git", Ok(())),
        (
            "https://token@example.invalid/project.git",
            Err(Refusal::Credentials),
        ),
        (
            "https://user:word@example.invalid/project.git",
            Err(Refusal::Credentials),
        ),
        (
            "https://example.invalid/project.git?key=word",
            Err(Refusal::Credentials),
        ),
        (
            "ssh://git:word@example.invalid/project.git",
            Err(Refusal::Credentials),
        ),
        (
            "ssh://git@example.invalid/project.git?key=word",
            Err(Refusal::Credentials),
        ),
        (
            "git@example.invalid:project.git?key=word",
            Err(Refusal::Credentials),
        ),
        (
            "http://example.invalid/project.git",
            Err(Refusal::Unsupported),
        ),
        (
            "ssh://-oProxyCommand=run/project",
            Err(Refusal::Unsupported),
        ),
        ("git@-oProxyCommand=run:project", Err(Refusal::Unsupported)),
        (
            "ssh://git@example.invalid$(run)/project.git",
            Err(Refusal::Unsupported),
        ),
        ("git@`run`:project.git", Err(Refusal::Unsupported)),
        ("ext::sh -c run", Err(Refusal::Unsupported)),
        ("helper::address", Err(Refusal::Unsupported)),
        ("file:///srv/project.git", Err(Refusal::Unsupported)),
        ("/srv/project.git", Err(Refusal::Unsupported)),
        ("example:project.git", Err(Refusal::Unsupported)),
        ("", Err(Refusal::Unsupported)),
    ] {
        assert_eq!(address(value), expected, "{value}");
    }

    let f = followed()?;
    git(
        &f.source,
        &words(&[
            "remote",
            "add",
            "mirror",
            "https://user:hidden-word@example.invalid/project.git",
        ]),
    )?;
    let manifest = f.land()?;
    assert_eq!(read(&f.destination, &["remote"])?, "origin");
    let check = remote_check(&f.source);
    assert_eq!(check["level"], "warn");
    assert!(
        check["title"]
            .as_str()
            .is_some_and(|title| title.contains("mirror"))
    );
    for text in [
        serde_json::to_string(&manifest).map_err(error)?,
        check.to_string(),
    ] {
        assert!(!text.contains("hidden-word"));
    }
    Ok(())
}

#[test]
fn altered_branch_or_remote_records_never_populate_the_destination() -> Result<()> {
    let alter: [fn(&mut Delta); 7] = [
        |delta| delta.branch = Some("refs/heads/../escape".into()),
        |delta| {
            if let Some(tracking) = &mut delta.tracking {
                tracking
                    .settings
                    .insert("core.sshCommand".into(), "run".into());
            }
        },
        |delta| {
            if let Some(tracking) = &mut delta.tracking {
                tracking
                    .settings
                    .insert("remote.pushDefault".into(), "ext::run".into());
            }
        },
        |delta| {
            for remote in delta.tracking.iter_mut().flat_map(|t| &mut t.remotes) {
                remote.name = String::new();
            }
        },
        |delta| {
            for remote in delta.tracking.iter_mut().flat_map(|t| &mut t.remotes) {
                remote.fetch = vec!["ext::sh -c run".into()];
            }
        },
        |delta| {
            for tracked in delta.tracking.iter_mut().flat_map(|t| &mut t.refs) {
                tracked.name = "refs/heads/work".into();
            }
        },
        |delta| {
            for tracked in delta.tracking.iter_mut().flat_map(|t| &mut t.refs) {
                tracked.commit = "0".repeat(40);
            }
        },
    ];
    let f = followed()?;
    let original = snapshot(&f.source, &f.bundle)?;
    for change in alter {
        let mut manifest = original.clone();
        change(
            manifest
                .delta
                .as_mut()
                .ok_or_else(|| error("missing delta"))?,
        );
        fs::write(
            f.bundle.join("workspace.json"),
            serde_json::to_vec(&manifest).map_err(error)?,
        )
        .map_err(error)?;
        assert!(prepare(&f.bundle, &f.destination, &digest(&manifest)?).is_err());
        assert_eq!(fs::read_dir(&f.destination).map_err(error)?.count(), 0);
    }
    fs::write(
        f.bundle.join("workspace.json"),
        serde_json::to_vec(&original).map_err(error)?,
    )
    .map_err(error)?;
    prepare(&f.bundle, &f.destination, &digest(&original)?).map(|_| ())
}
