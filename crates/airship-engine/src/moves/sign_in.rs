pub const SCREEN: &str = "resumed session is blocked by a sign-in screen";

pub fn remedy(runtime: &str, host: &str, account: Option<&str>) -> String {
    match account {
        Some(account) => {
            format!("Run airship accounts sign-in {account} on {host}, then move again")
        }
        None => {
            format!("Run airship runtimes sign-in {runtime} --host {host}, then move again")
        }
    }
}
