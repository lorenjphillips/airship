use super::ReadAdapter;
use crate::host::probe::{Output, Spec};
use crate::runtimes::accounts::Account;

impl ReadAdapter {
    pub fn sign_out_probe(self, spec: Spec, account: &Account) -> Spec {
        let mut spec = self.account_probe(spec, account, false);
        let named = account.home.is_some();
        spec.argv.truncate(
            spec.argv
                .len()
                .saturating_sub(self.status_arguments(named).len()),
        );
        let args: &[&str] = match self {
            Self::Claude => &["auth", "logout"],
            Self::Codex if named => &["-c", "cli_auth_credentials_store=\"file\"", "logout"],
            Self::Codex | Self::Antigravity => &["logout"],
        };
        spec.argv.extend(args.iter().map(|arg| (*arg).into()));
        spec
    }

    pub fn status_flag(self) -> Option<&'static str> {
        matches!(self, Self::Antigravity).then_some("--status")
    }

    pub fn login_flag(self) -> Option<&'static str> {
        match self {
            Self::Claude => None,
            Self::Codex => Some("--device-auth"),
            Self::Antigravity => Some("--no-browser"),
        }
    }

    pub fn account_probe(self, mut spec: Spec, account: &Account, login: bool) -> Spec {
        let argv = &mut spec.argv;
        argv.truncate(argv.len().saturating_sub(super::status_args(self).len()));
        if let Some(home) = &account.home {
            let value = home.display().to_string();
            spec.environment.insert(self.home_variable().into(), value);
            argv.extend(self.login_home_arguments(home));
        }
        if login {
            argv.extend(self.login_arguments(account.home.is_some()));
            if matches!(self, Self::Antigravity) {
                argv.push("--no-browser".into());
            }
            spec.code_pipe = matches!(self, Self::Antigravity);
            spec.terminal = !spec.code_pipe;
            spec.environment
                .insert("BROWSER".into(), "/usr/bin/true".into());
        } else {
            argv.extend(self.status_arguments(account.home.is_some()));
        }
        spec
    }
}

pub fn supports(output: &Output, flag: &str) -> bool {
    let help = if output.stdout.is_empty() {
        &output.stderr
    } else {
        &output.stdout
    };
    output.exit == Some(0)
        && output.stdout.len().saturating_add(output.stderr.len()) <= 65536
        && has_flag(help, flag)
}

pub(super) fn has_flag(help: &[u8], flag: &str) -> bool {
    help.len() <= 65536
        && std::str::from_utf8(help)
            .is_ok_and(|help| help.split_whitespace().any(|token| token == flag))
}
