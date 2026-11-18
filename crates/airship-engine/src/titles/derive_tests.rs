use super::*;

#[test]
fn preserves_subjects_and_rejects_scaffolding() {
    for (input, expected) in [
        (
            "Improve internationalization support",
            "Improve internationalization support",
        ),
        (
            "Explain TCP/IP congestion control",
            "Explain TCP/IP congestion control",
        ),
        (
            "Use C++ for the parser implementation",
            "Use C++ for the parser implementation",
        ),
        (
            "Fix C# interop with the native library",
            "Fix C# interop with the native library",
        ),
        (
            "Compare node.js and Deno for scripts",
            "Compare node.js and Deno for scripts",
        ),
        (
            "1. Fix checkout\n2. Add regression coverage",
            "Fix checkout",
        ),
        (
            "[Bug] Search stops after clearing a filter",
            "Search stops after clearing a filter",
        ),
        (
            "Hi, I have a question.\nWhy do requests time out?",
            "Why do requests time out",
        ),
        (
            "git status --short\nExplain these untracked files",
            "Explain these untracked files",
        ),
        (
            "Traceback (most recent call last):\n  File \"fixture.py\", line 8\nValueError: invalid literal\nHelp fix this crash",
            "Help fix this crash",
        ),
        (
            "The token refresh logic fails after sleep",
            "Token refresh logic fails after sleep",
        ),
        ("My recovery code is maple-cedar-elm", "New conversation"),
        ("The PIN is 731; help me change it", "New conversation"),
        ("Use passphrase amber meadow lake", "New conversation"),
        ("Help me", "New conversation"),
        ("Fix this", "New conversation"),
    ] {
        assert_eq!(phrase(input), expected, "{input}");
    }
}

#[test]
fn normalization_and_truncation_are_bounded() {
    for input in [
        "ß".to_owned() + &"a".repeat(39),
        "e\u{301}".repeat(50),
        "文".repeat(50),
    ] {
        let title = phrase(&input);
        assert!(title.chars().count() <= 40);
        assert!(!title.ends_with("e…"));
    }
    assert_eq!(phrase("Fix e\u{301} rendering"), "Fix e\u{301} rendering");
    assert!(candidate("Fix \u{202e}spoofed label text").is_none());
    assert_eq!(
        candidate("Improve navigation and accessibility features").as_deref(),
        Some("Improve navigation and accessibility…")
    );
}

#[test]
fn audit_corpus() {
    for (input, expected) in [
        (
            "Fix the login button on mobile",
            "Fix the login button on mobile",
        ),
        (
            "Hi, please fix the search results.",
            "Fix the search results",
        ),
        (
            "Could you please help me debug why checkout fails after a refresh?",
            "Debug why checkout fails after a refresh",
        ),
        (
            "Can you explain why this query is slow?",
            "Can you explain why this query is slow",
        ),
        (
            "I need you to refactor the payment retry logic.",
            "Refactor the payment retry logic",
        ),
        (
            "Hey there! Can we look at the flaky tests?",
            "Can we look at the flaky tests",
        ),
        (
            "Quick question: how should I shard this table?",
            "How should I shard this table",
        ),
        (
            "Make the sidebar easier to read with very long names",
            "The sidebar easier to read…",
        ),
        (
            "Please add keyboard shortcuts for switching threads",
            "Keyboard shortcuts for switching threads",
        ),
        (
            "Implement OAuth2 login with refresh support",
            "OAuth2 login with refresh support",
        ),
        (
            "Improve internationalization support",
            "Improve internationalization support",
        ),
        (
            "Investigate synchronization failures",
            "Investigate synchronization failures",
        ),
        (
            "Explain TCP/IP congestion control",
            "Explain TCP/IP congestion control",
        ),
        (
            "Compare Rust and Go for a small API",
            "Compare Rust and Go for a small API",
        ),
        (
            "Update README.md with installation steps",
            "Update README.md with installation steps",
        ),
        (
            "Fix src/router.rs to preserve request IDs",
            "Fix src/router.rs to preserve request…",
        ),
        (
            "Review the PR at https://example.invalid/pull/42",
            "Review the PR",
        ),
        (
            "A/B test the new checkout layout",
            "A/B test the new checkout layout",
        ),
        (
            "Reset my password flow is broken",
            "Reset my password flow is broken",
        ),
        (
            "The token refresh logic fails after sleep",
            "Token refresh logic fails after sleep",
        ),
        (
            "Why does ERROR appear during startup?",
            "Why does ERROR appear during startup",
        ),
        (
            "1. Fix checkout\n2. Add regression coverage",
            "Fix checkout",
        ),
        (
            "2026 roadmap for the export feature",
            "2026 roadmap for the export feature",
        ),
        (
            "[Bug] Search stops after clearing a filter",
            "Search stops after clearing a filter",
        ),
        ("## Fix flaky checkout tests", "Fix flaky checkout tests"),
        (
            "Thanks!\nPlease review the cache invalidation plan",
            "Review the cache invalidation plan",
        ),
        (
            "Hello\n\nBuild a CSV export button",
            "Build a CSV export button",
        ),
        (
            "Hi, I have a question.\nWhy do requests time out?",
            "Why do requests time out",
        ),
        (
            "```rust\nfn main() {}\n```\nExplain the borrow checker error",
            "Explain the borrow checker error",
        ),
        (
            "Traceback (most recent call last):\n  File \"fixture.py\", line 8\nValueError: invalid literal\nHelp fix this crash",
            "Help fix this crash",
        ),
        (
            "ERROR database unavailable\nFix the connection retry policy",
            "Fix the connection retry policy",
        ),
        (
            "SELECT email FROM customers WHERE active = true;\nHelp optimize this query",
            "Help optimize this query",
        ),
        (
            "git status --short\nExplain these untracked files",
            "Explain these untracked files",
        ),
        (
            "Attachments:\n/workspace/fixture/chart.png\nSummarize the trend in this chart",
            "Summarize the trend in this chart",
        ),
        (
            "Summarize the attached incident report",
            "Summarize the attached incident report",
        ),
        ("請協助修復搜尋結果排序問題", "請協助修復搜尋結果排序問題"),
        (
            "この検索結果の並び順を修正してください",
            "この検索結果の並び順を修正してください",
        ),
        (
            "¿Cómo puedo mejorar la búsqueda?",
            "Cómo puedo mejorar la búsqueda",
        ),
        (
            "Corriger le classement des résultats",
            "Corriger le classement des résultats",
        ),
        (
            "Почини поиск по истории сообщений",
            "Почини поиск по истории сообщений",
        ),
        (
            "Bitte verbessere die Benutzeroberfläche",
            "Bitte verbessere die Benutzeroberfläche",
        ),
        (
            "ช่วยแก้ปัญหาการค้นหาที่แสดงผลลัพธ์ซ้ำกันในหน้าประวัติการสนทนา",
            "ช่วยแก้ปัญหาการค้นหาที่แสดงผลลัพธ์ซ้ำกั…",
        ),
        ("FIX SEARCH RESULTS!", "Fix search results"),
        (
            "Fix HTTP 500 errors in the API",
            "Fix HTTP 500 errors in the API",
        ),
        ("Add SSO and MFA", "Add SSO and MFA"),
        (
            "Use C++ for the parser implementation",
            "Use C++ for the parser implementation",
        ),
        (
            "Fix C# interop with the native library",
            "Fix C# interop with the native library",
        ),
        (
            "Compare node.js and Deno for scripts",
            "Compare node.js and Deno for scripts",
        ),
        (
            "The build fails with E0599 on this code",
            "The build fails with E0599 on this code",
        ),
        (
            "Make authentication faster on old devices",
            "Authentication faster on old devices",
        ),
        (
            "Help me write a resignation letter",
            "Help me write a resignation letter",
        ),
        (
            "Discuss the confidential acquisition plan",
            "The confidential acquisition plan",
        ),
        ("My recovery code is maple-cedar-elm", "New conversation"),
        ("The PIN is 731; help me change it", "New conversation"),
        ("Use passphrase amber meadow lake", "New conversation"),
        (
            "Email qa@example.invalid about the outage",
            "Email about the outage",
        ),
        (
            "Review /workspace/private/budget.csv for errors",
            "Review file for errors",
        ),
        (
            "password: fixture-value\nFix the sign in screen",
            "Fix the sign in screen",
        ),
        ("sk-fixture-abcdefghijklmnopqrstuvwxyz", "New conversation"),
        (
            "My diagnosis is chronic insomnia",
            "My diagnosis is chronic insomnia",
        ),
        (
            "Please summarize patient record 12345",
            "Summarize patient record",
        ),
        (
            "Do not title this message: private health notes",
            "New conversation",
        ),
        ("/review changes", "New conversation"),
        ("hi", "New conversation"),
        ("Fix this", "New conversation"),
        ("Help me", "New conversation"),
        ("Can you take a look?", "New conversation"),
        (
            "Implement a red black tree with deletion",
            "Implement a red black tree with deletion",
        ),
        (
            "Audit the code for security issues",
            "Audit the code for security issues",
        ),
        (
            "Please help me with an accessibility bug",
            "Help me with an accessibility bug",
        ),
        (
            "Explain why users cannot sign in after upgrading",
            "Users cannot sign in after upgrading",
        ),
        (
            "Fix écran rendering in the terminal",
            "Fix écran rendering in the terminal",
        ),
    ] {
        assert_eq!(phrase(input), expected, "{input}");
        assert!(expected.chars().count() <= 40);
    }
}
