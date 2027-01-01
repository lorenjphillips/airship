use super::*;
use crate::{moves::retention, units::plain};

struct Workspace<'a> {
    executable: &'a Path,
    source: &'a Path,
    path: &'a Path,
    base: &'a str,
    branch: Option<&'a str>,
    resumable: bool,
}

fn workspace(spec: &Spec) -> storage::Result<Option<Workspace<'_>>> {
    if let Some(intent) = &spec.worktree {
        return Ok(Some(Workspace {
            executable: &intent.git,
            source: &intent.source,
            path: &intent.path,
            base: &intent.base,
            branch: (!intent.detach && !intent.existing_branch).then_some(&intent.branch),
            resumable: !intent.disposable,
        }));
    }
    let Some(path) = owned_path(spec).filter(|_| plain::is_plain(spec)) else {
        return Ok(None);
    };
    let runner = spec.runner.as_ref().ok_or(invalid("worktree_spec"))?;
    let tree = &runner.specification["worktree"];
    let field = |key: &str| tree[key].as_str().ok_or(invalid("worktree_spec"));
    Ok(Some(Workspace {
        executable: Path::new(field("git")?),
        source: Path::new(field("source")?),
        path,
        base: field("base")?,
        branch: Some(field("branch")?),
        resumable: false,
    }))
}

pub fn unsaved(home: &Path, unit: &Unit) -> storage::Result<Option<String>> {
    let Some(tree) = workspace(&unit.spec)? else {
        return Ok(None);
    };
    if tree.resumable || !tree.path.try_exists()? {
        return Ok(None);
    }
    unsaved_work(
        tree.executable,
        tree.path,
        tree.base,
        confirmed_push(home, unit).as_deref(),
        unit.spec.worktree.is_none(),
    )
}

pub fn cleanup(paths: &Paths, unit: &Unit, units: &[Unit]) -> storage::Result<Option<String>> {
    let spec = &unit.spec;
    let Some(tree) = workspace(spec)? else {
        return Ok(None);
    };
    let (path, executable, source) = (tree.path, tree.executable, tree.source);
    if retention::occupied(path, retention::others(units, Some(&unit.id))) {
        return Ok(Some(format!(
            "Workspace was kept with its caches because another open unit works in {}.",
            path.display()
        )));
    }
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => Some(metadata),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    let receipt = confirmed_push(paths.home(), unit);
    let pushed = receipt.as_deref();
    if let Some(expected) = &metadata {
        if spec.worktree.is_some() {
            prepare(paths, spec)?;
        } else {
            plain::prepare(paths, spec)?;
        }
        let kept = if tree.resumable {
            let work = unsaved_work(executable, path, tree.base, pushed, false);
            Some(match work {
                Ok(Some(reason)) => reason,
                Ok(None) => format!(
                    "Workspace {} was kept for resume. No unsaved work found.",
                    path.display()
                ),
                Err(error) => format!(
                    "Workspace {} was kept for resume. Unsaved work check failed ({error}).",
                    path.display()
                ),
            })
        } else {
            unsaved_work(executable, path, tree.base, pushed, spec.worktree.is_none())?
        };
        if let Some(reason) = kept {
            let caches = cache::clean(path, executable, expected)
                .unwrap_or_else(|error| format!("Cache cleanup skipped ({error})."));
            return Ok(Some(format!("{reason} {caches}")));
        }
        let current = fs::symlink_metadata(path)?;
        if path.canonicalize()? != path
            || (current.dev(), current.ino()) != (expected.dev(), expected.ino())
        {
            return Err(invalid("worktree_identity"));
        }
    } else if tree.resumable || spec.worktree.is_none() {
        return Ok(None);
    }
    let path = path.to_str().ok_or(invalid("worktree_path"))?;
    let removal = git(executable, source, &["worktree", "remove", "--", path]);
    if metadata.is_some() {
        removal?;
    }
    let Some(branch) = tree.branch else {
        return Ok(None);
    };
    let reference = format!("refs/heads/{branch}");
    let Ok(tip) = git(executable, source, &["rev-parse", "--verify", &reference]) else {
        return Ok(None);
    };
    if !published(executable, source, &tip, tree.base, pushed)? {
        return Ok(Some(format!(
            "Branch {branch} was kept because it has unpushed commits."
        )));
    }
    git(executable, source, &["update-ref", "-d", &reference, &tip])?;
    Ok(None)
}
