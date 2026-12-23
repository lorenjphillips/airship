use super::{
    Manifest, Result, digest, git, landing, load, paths,
    session::{self, error},
    tracked::RULES_LIMIT,
    tracking, verify, words,
};
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::Path,
};

pub fn prepare(bundle: &Path, destination: &Path, manifest_digest: &str) -> Result<Manifest> {
    let manifest = load(bundle)?;
    if digest(&manifest)? != manifest_digest {
        return Err(error("workspace manifest identity mismatch"));
    }
    landing::populate(destination, |staging| {
        prepare_contents(bundle, staging, &manifest)
    })?;
    verify(destination, &manifest)?;
    Ok(manifest)
}

fn prepare_contents(bundle: &Path, destination: &Path, manifest: &Manifest) -> Result<()> {
    if !destination.exists() {
        return Err(error(
            "destination provenance must be persisted before creation",
        ));
    }
    let metadata = fs::symlink_metadata(destination).map_err(error)?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(error("destination workspace changed type"));
    }
    if fs::read_dir(destination).map_err(error)?.next().is_some() {
        return Err(error(
            "destination workspace is not empty; inspect persisted prepare intent",
        ));
    }
    if let Some(head) = &manifest.head {
        git(destination, &words(&["init", "--quiet"]))?;
        git(
            destination,
            &[
                "fetch".into(),
                "--no-tags".into(),
                bundle.join("history.bundle").into_os_string(),
                head.into(),
            ],
        )?;
        let info = session::directory(destination, Path::new(".git/info"))?;
        let exact = info.join("attributes");
        fs::write(&exact, "* -text -ident -filter !working-tree-encoding\n").map_err(error)?;
        git(
            destination,
            &words(&["checkout", "--quiet", "--detach", head]),
        )?;
        match manifest
            .delta
            .as_ref()
            .and_then(|delta| delta.rules.as_ref())
        {
            Some(rules) if rules.len() as u64 > RULES_LIMIT => {
                return Err(error("workspace conversion rules exceed their bound"));
            }
            Some(rules) => fs::write(&exact, rules),
            None => fs::remove_file(&exact),
        }
        .map_err(error)?;
        if let Some(delta) = &manifest.delta {
            tracking::restore(destination, bundle, delta, head)?;
        }
        if !session::read(bundle, Path::new("index.patch"))?.is_empty() {
            git(
                destination,
                &[
                    "apply".into(),
                    "--cached".into(),
                    bundle.join("index.patch").into_os_string(),
                ],
            )?;
        }
        let deleted = if let Some(delta) = &manifest.delta {
            delta.deleted.clone()
        } else {
            paths(&git(
                destination,
                &words(&["ls-tree", "-r", "--name-only", "-z", "HEAD"]),
            )?)
            .filter(|path| !manifest.entries.iter().any(|entry| entry.path == *path))
            .collect()
        };
        for path in deleted {
            let target = destination.join(&path);
            if target.symlink_metadata().is_ok() {
                if let Some(parent) = path.parent().filter(|path| !path.as_os_str().is_empty()) {
                    session::directory(destination, parent)?;
                }
                fs::remove_file(&target).map_err(error)?;
                let mut parent = target.parent();
                while let Some(path) = parent.filter(|path| *path != destination) {
                    if fs::remove_dir(path).is_err() {
                        break;
                    }
                    parent = path.parent();
                }
            }
        }
    }

    for entry in &manifest.entries {
        if let Some(parent) = entry
            .path
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
        {
            session::directory(destination, parent)?;
        }
        let target = destination.join(&entry.path);
        if let Some(link) = &entry.link {
            if target.symlink_metadata().is_ok() {
                fs::remove_file(&target).map_err(error)?;
            }
            symlink(link, &target).map_err(error)?;
        } else {
            let bytes = session::read(bundle, &Path::new("files").join(&entry.path))?;
            if target.symlink_metadata().is_ok() {
                fs::remove_file(&target).map_err(error)?;
            }
            session::put(destination, &entry.path, &bytes)?;
            fs::set_permissions(
                &target,
                fs::Permissions::from_mode(if entry.executable { 0o700 } else { 0o600 }),
            )
            .map_err(error)?;
        }
    }
    if manifest.delta.as_ref().is_some_and(|delta| delta.converted) {
        let tree = git(destination, &words(&["write-tree"]))?;
        let tree = String::from_utf8(tree).map_err(error)?;
        git(destination, &words(&["read-tree", tree.trim()]))?;
    }
    verify(destination, manifest)
}
