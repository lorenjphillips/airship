use crate::runtimes::{InputRender, ReadAdapter, claude};

fn words(prefix: &str, count: usize) -> Vec<String> {
    (0..count).map(|n| format!("{prefix}{n:03}")).collect()
}

fn claude(hidden: usize, rows: &[String]) -> String {
    let rule = "─".repeat(100);
    let label = format!("─── ↑ {hidden} more ");
    format!(
        "\x1b[48;5;236m❯ \x1b[38;5;231mearlier prompt\x1b[0m\n⏺ Done\n{label:─<100}\n  {}\x1b[7m \x1b[0m\n\x1b[38;5;244m{rule}\x1b[39m\n  ⏵⏵ auto mode on (shift+tab to cycle)\n",
        rows.join("\n  ")
    )
}

#[test]
fn scrolled_composer_is_read_without_its_marker() {
    let adapter = ReadAdapter::Claude;
    let words = words("alpha", 200);
    let rows: Vec<_> = words.chunks(10).map(|row| row.join(" ")).collect();
    let text = rows.join(" ");
    let frame = claude(5, &rows[5..]);
    assert!(
        matches!(adapter.input_render(&frame, &text), InputRender::Ready(clean)
        if claude::screen::input_draft(&clean).is_empty() && claude::screen::first_input_ready(&clean))
    );
    assert!(adapter.composer_holds_only(&frame, &text));
    assert!(claude::screen::input_draft(&frame).starts_with("alpha050"));
    assert!(!adapter.composer_holds_only(&claude(6, &rows[5..]), &text));
    for changed in [
        claude(19, &rows[5..]),
        claude(5, &rows[5..]).replace("alpha120", "edited"),
        claude(5, &rows[4..]).replace("alpha199", "alpha199 extra"),
    ] {
        assert_eq!(adapter.input_render(&changed, &text), InputRender::Mismatch);
        assert!(!claude::screen::input_draft(&changed).is_empty());
    }
}

#[test]
fn tall_pane_keeps_a_draft_above_the_last_screen_rows() {
    let frame = format!("❯ unsent\n{}{}\n", "  row\n".repeat(30), "─".repeat(100));
    assert_eq!(claude::screen::input_draft(&frame), "unsent");
}

#[test]
fn suggested_prompt_with_a_cursor_is_not_a_draft() {
    let screen = |input: &str| format!("❯\u{a0}{input}\n{}\n? for shortcuts\n", "─".repeat(40));
    let draft = |input: &str| claude::screen::input_draft(&screen(input));
    assert_eq!(draft("\x1b[7mr\x1b[0;2mun the tests\x1b[0m"), "");
    assert_eq!(draft("\x1b[7m \x1b[0m"), "");
    assert_eq!(draft("\x1b[7mr\x1b[0mun the tests"), "run the tests");
    assert_eq!(draft("run\x1b[7m \x1b[0m"), "run");
    assert!(matches!(
        ReadAdapter::Claude.input_render(&screen("\x1b[7mr\x1b[0;2mun\x1b[0m"), "payload"),
        InputRender::Pending(_)
    ));
}

#[test]
fn bordered_composer_reads_scrolled_text_above_a_wrapped_footer() {
    let adapter = ReadAdapter::Codex;
    let rule = "─".repeat(80);
    let screen = |first: &str| {
        format!(
            "{rule}\n\x1b[1m›\x1b[0m {first}\n  gamma delta\n{rule}\n  fixture-model high · /fixture/a/long/path/\n  {}/work\n  ? for shortcuts\n",
            "w".repeat(48)
        )
    };
    let scrolled = screen("alpha beta      \x1b[2m↑\x1b[0m");
    let text = "hidden words alpha beta gamma delta";
    assert!(matches!(
        adapter.input_render(&scrolled, text),
        InputRender::Ready(_)
    ));
    assert!(!adapter.composer_holds_only(&scrolled, text));
    assert_eq!(
        adapter.input_render(&scrolled, "alpha beta gamma"),
        InputRender::Mismatch
    );
    let whole = screen("alpha beta");
    assert!(adapter.composer_holds_only(&whole, "alpha beta gamma delta"));
}
