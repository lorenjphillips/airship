use super::*;

impl<H: Host> Runner<'_, H> {
    pub(super) fn owner_label(&self) -> Option<String> {
        let name = text(&self.spec, "parent_name", "");
        (!name.is_empty()).then(|| {
            let prefix = text(&self.spec["settings"], "labels.owner_prefix", "airship:");
            format!("{prefix}{name}")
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
        if !head.is_empty() && self.execute(&args, false)?.code != 0 {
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
