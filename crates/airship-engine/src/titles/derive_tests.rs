use super::*;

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
            "Explain TCP/IP congestion control",
            "Explain TCP/IP congestion control",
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
            "Почини поиск по истории сообщений",
            "Почини поиск по истории сообщений",
        ),
        (
            "ช่วยแก้ปัญหาการค้นหาที่แสดงผลลัพธ์ซ้ำกันในหน้าประวัติการสนทนา",
            "ช่วยแก้ปัญหาการค้นหาที่แสดงผลลัพธ์ซ้ำกั…",
        ),
        ("FIX SEARCH RESULTS!", "Fix search results"),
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
