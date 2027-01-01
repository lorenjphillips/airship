pub const SCREEN: &str = "resumed session is blocked by a sign-in screen";

pub fn command(runtime: &str, host: &str, account: Option<&str>) -> String {
    match account {
        Some(account) => format!("airship accounts sign-in {account} on {host}"),
        None => format!("airship runtimes sign-in {runtime} --host {host} --account default"),
    }
}

pub fn remedy(runtime: &str, host: &str, account: Option<&str>) -> String {
    format!("Run {}, then move again", command(runtime, host, account))
}
