pub(super) fn reserved(rows: &[String]) -> Option<(&'static str, Vec<String>)> {
    [
        (
            "login",
            &[
                "select login method:",
                "not logged in",
                "invalid api key",
                "please log in",
                "please sign in",
                "/login",
            ][..],
        ),
        (
            "trust",
            &[
                "do you trust",
                "trust this",
                "trust the",
                "quick safety check:",
                "is this a project you created or one you trust?",
            ],
        ),
        ("picker", &["select a conversation", "resume session"]),
        (
            "bypass_confirm",
            &[
                "enable bypass permissions",
                "bypass permissions",
                "enable dangerous mode",
                "do you want to enable dangerous mode",
                "do you want to use dangerous mode",
            ],
        ),
    ]
    .into_iter()
    .find_map(|(kind, prefixes)| {
        let matching: Vec<_> = rows
            .iter()
            .filter(|row| {
                let row = row.to_lowercase();
                prefixes.iter().any(|prefix| row.starts_with(prefix))
            })
            .cloned()
            .collect();
        (!matching.is_empty()).then_some((kind, matching))
    })
}
