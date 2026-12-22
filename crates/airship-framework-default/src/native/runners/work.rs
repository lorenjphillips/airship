use super::*;

impl<H: Host> Runner<'_, H> {
    pub(super) fn owner_label(&self) -> Option<String> {
        let name = text(&self.spec, "parent_name", "");
        (!name.is_empty()).then(|| {
            let prefix = text(&self.spec["settings"], "labels.owner_prefix", "airship:");
            format!("{prefix}{name}")
        })
    }

    pub(super) fn default_branch(&mut self) -> Result<String> {
        gates::default_ref(self.host, &self.spec)
            .and_then(|name| {
                name.strip_prefix("refs/heads/")
                    .map(String::from)
                    .ok_or_else(|| format!("{name} is not a branch"))
            })
            .map_err(|failure| {
                format!("cannot determine the default branch; nothing was pushed: {failure}")
            })
    }

    pub(super) fn subject(&mut self, fallback: &str) -> Result<String> {
        let range = format!("{}..HEAD", text(&self.spec, "base", "HEAD~1"));
        let log = ["log", "--reverse", "--no-merges", "--format=%s", &range];
        let mut unpublished = log.to_vec();
        unpublished.extend(["--not", "--remotes=origin"]);
        let mut subject = self.git(&unpublished, true)?;
        if subject.is_empty() {
            subject = self.git(&log, true)?;
        }
        Ok(headline(if subject.is_empty() {
            fallback
        } else {
            &subject
        }))
    }

    pub(super) fn commit_work(&mut self, title: &str, reference: &str, role: &str) -> Result<()> {
        self.require_settled()?;
        if self.git(&["status", "--porcelain"], true)?.is_empty() {
            return Ok(());
        }
        self.git(&["add", "-A"], true)?;
        let suffix = if digits(reference) && role == "build" {
            format!(" (#{reference})")
        } else {
            String::new()
        };
        let message = format!("{}{suffix}", headline(title));
        self.git(&["commit", "-m", &message], true).map(|_| ())
    }

    fn require_settled(&mut self) -> Result<()> {
        let mut args = vec!["rev-parse"];
        for name in [
            "rebase-merge",
            "rebase-apply",
            "MERGE_HEAD",
            "CHERRY_PICK_HEAD",
            "REVERT_HEAD",
        ] {
            args.extend(["--git-path", name]);
        }
        let paths = self.git(&args, true)?;
        let cwd = Path::new(text(&self.spec, "cwd", "."));
        let pending = paths
            .lines()
            .any(|path| !path.is_empty() && cwd.join(path).exists());
        if pending || !self.git(&["ls-files", "--unmerged"], true)?.is_empty() {
            return Err("The agent left a rebase, merge or conflict unfinished; nothing was committed or pushed".into());
        }
        Ok(())
    }

    pub(super) fn keep_work(
        &mut self,
        title: &str,
        reference: &str,
        role: &str,
        failure: String,
    ) -> String {
        let range = format!("{}..HEAD", text(&self.spec, "base", "HEAD~1"));
        let kept = self
            .commit_work(title, reference, role)
            .and_then(|()| self.git(&["rev-list", "--count", &range], true));
        let branch = text(&self.spec, "branch", "the lane branch");
        match kept {
            Ok(count) if count == "0" => failure,
            Ok(_) => format!("{failure}. Unpushed work is committed on {branch}"),
            Err(_) => format!(
                "{failure}. Uncommitted work remains in {}",
                text(&self.spec, "cwd", "the lane worktree")
            ),
        }
    }

    pub(super) fn reconcile_history(
        &mut self,
        remote: &str,
        branch: &str,
        observed: &str,
    ) -> Result<Option<String>> {
        let head = text(&self.spec["worktree"], "head", "").to_owned();
        let args = ["git", "merge-base", "--is-ancestor", &head, "HEAD"];
        let rewritten = !head.is_empty()
            && match self.execute(&args, false)? {
                output if output.code == 0 => false,
                output if output.code == 1 => true,
                output => {
                    return Err(format!(
                        "Cannot compare history with {head}; nothing was pushed: {}",
                        output.stderr.trim()
                    ));
                }
            };
        if rewritten {
            let current = self.git(&["symbolic-ref", "--quiet", "HEAD"], false)?;
            if current != format!("refs/heads/{branch}") {
                return Err(format!(
                    "The rewritten history is not on {branch}; nothing was pushed"
                ));
            }
            return if observed == head {
                Ok(Some(format!(
                    "--force-with-lease=refs/heads/{branch}:{observed}"
                )))
            } else {
                Err(format!(
                    "{branch} moved on the remote while its history was rewritten here; nothing was pushed"
                ))
            };
        }
        self.git(&["pull", "--rebase", remote, branch], true)
            .map(|_| None)
            .map_err(|failure| {
                let _ = self.git(&["rebase", "--abort"], false);
                format!("Cannot rebase onto the updated {branch}; nothing was pushed: {failure}")
            })
    }
}
