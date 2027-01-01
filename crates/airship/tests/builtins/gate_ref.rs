use super::Checkout;
use airship_framework_default::native::main_gate_runner;
use serde_json::json;

#[test]
fn a_default_branch_ref_launches_and_counts_like_no_ref() -> Result<(), Box<dyn std::error::Error>>
{
    let mut checkout = Checkout::new()?;
    let source = checkout.source.clone();
    let ahead = checkout.commit("ahead")?;
    checkout.git(&source, &["push", "origin", "main~1:refs/heads/trunk"])?;
    let argv = ["airship", "--framework-builtin", "default.gate"].map(String::from);
    let role = json!({"cwd":{"base":"@default"},"resolve":{"builtin":"default.roles"}});
    for (default, other) in [("main", "trunk"), ("trunk", "main")] {
        if default == "trunk" {
            let tracked = "refs/remotes/origin/HEAD";
            let args = ["symbolic-ref", tracked, "refs/remotes/origin/trunk"];
            checkout.git(&source, &args)?;
        }
        let same = [
            String::new(),
            default.to_owned(),
            format!("origin/{default}"),
            format!("refs/heads/{default}"),
        ];
        let different = [
            other.to_owned(),
            format!("origin/{other}"),
            "HEAD".to_owned(),
            ahead.clone(),
        ];
        let cases = same
            .iter()
            .flat_map(|reference| [(reference, false, true), (reference, true, true)])
            .chain(different.iter().map(|reference| (reference, false, false)));
        for (reference, delegated, counts) in cases {
            let resolved = checkout.resolve(reference, delegated)?;
            assert!(resolved["refuse"].is_null(), "{reference}: {resolved}");
            assert_eq!(resolved["cwd"].is_null(), counts, "{reference}: {resolved}");
            let spec = json!({"kind":"lane","role":"gate","ref":reference,"flags":{},
                "vars":resolved["vars"],"base":"tip","worktree":{"detach":true,"head":"tip"}});
            assert_eq!(
                main_gate_runner(&argv, &spec, &role),
                counts,
                "{reference}: {resolved}"
            );
        }
    }
    Ok(())
}
