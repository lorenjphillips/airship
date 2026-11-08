use super::*;
use std::{cell::RefCell, io};

struct RedactionReader<'a> {
    steps: std::slice::Iter<'a, (&'a [u8], &'a [u8])>,
    output: &'a RefCell<Vec<u8>>,
}

impl io::Read for RedactionReader<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let Some((chunk, expected)) = self.steps.next() else {
            return Ok(0);
        };
        assert_eq!(self.output.borrow().as_slice(), *expected);
        buffer[..chunk.len()].copy_from_slice(chunk);
        Ok(chunk.len())
    }
}

struct RedactionWriter<'a>(&'a RefCell<Vec<u8>>);

impl io::Write for RedactionWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.borrow_mut().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn assert_redaction(
    steps: &[(&[u8], &[u8])],
    expected: &[u8],
) -> Result<(), Box<dyn std::error::Error>> {
    let key = SecretInput::new("synthetic-private-key".into())?;
    let output = RefCell::new(Vec::new());
    redact_output(
        &key,
        RedactionReader {
            steps: steps.iter(),
            output: &output,
        },
        RedactionWriter(&output),
    )?;
    assert_eq!(output.into_inner(), expected);
    Ok(())
}

#[test]
fn redactor_streams_complete_json_line_before_next_read() -> Result<(), Box<dyn std::error::Error>>
{
    let line = b"{\"type\":\"thread.started\",\"thread_id\":\"session-example\"}\n";
    assert_redaction(&[(line, b""), (b"", line)], line)
}

#[test]
fn redactor_hides_secrets_split_across_two_or_more_chunks() -> Result<(), Box<dyn std::error::Error>>
{
    for form in key_forms("synthetic-private-key") {
        for split in 1..form.len() {
            let first = [b"before ".as_slice(), &form.as_bytes()[..split]].concat();
            assert_redaction(
                &[
                    (&first, b""),
                    (&form.as_bytes()[split..], b"before "),
                    (b"", b"before [redacted]"),
                ],
                b"before [redacted]",
            )?;
        }
        let mut steps = vec![(b"before ".as_slice(), b"".as_slice())];
        steps.extend(
            form.as_bytes()
                .chunks(1)
                .map(|byte| (byte, b"before ".as_slice())),
        );
        steps.push((b"", b"before [redacted]"));
        assert_redaction(&steps, b"before [redacted]")?;
    }
    Ok(())
}

#[test]
fn redactor_flushes_secret_ending_at_chunk_boundary() -> Result<(), Box<dyn std::error::Error>> {
    assert_redaction(
        &[
            (b"before synthetic-private-key", b""),
            (b" after\n", b"before [redacted]"),
            (b"", b"before [redacted] after\n"),
        ],
        b"before [redacted] after\n",
    )
}

#[test]
fn redactor_flushes_unfinished_prefix_at_end_of_stream() -> Result<(), Box<dyn std::error::Error>> {
    assert_redaction(
        &[(b"before synthetic-pri", b""), (b"", b"before ")],
        b"before synthetic-pri",
    )
}

#[test]
fn redactor_releases_mismatched_prefix_on_newline() -> Result<(), Box<dyn std::error::Error>> {
    assert_redaction(
        &[
            (b"before synthetic-pri", b""),
            (b"\n", b"before "),
            (b"", b"before synthetic-pri\n"),
        ],
        b"before synthetic-pri\n",
    )
}

#[test]
fn provider_launches_record_only_ids_and_saved_argv() -> Result<(), Box<dyn std::error::Error>> {
    let mut plan = super::super::LaunchPlan {
        argv: vec![
            "synthetic-runtime".into(),
            "--model".into(),
            "synthetic-model".into(),
        ],
        env: BTreeMap::from([("AIRSHIP_FORWARDED".into(), "removed".into())]),
        files: BTreeMap::new(),
        stdin: None,
        session_id: None,
        notes: Vec::new(),
        secret_env: BTreeMap::from([("AIRSHIP_PROVIDER_KEY".into(), "example".into())]),
    };
    let binding = wrap_launch(&mut plan, Some("sample-step"))?.ok_or("missing binding")?;
    assert_eq!(binding.provider, "example");
    assert_eq!(binding.argv[0], "synthetic-runtime");
    assert!(plan.secret_env.is_empty());
    assert!(!plan.env.contains_key("AIRSHIP_FORWARDED"));
    assert!(
        plan.argv
            .iter()
            .any(|argument| argument == "_provider-exec")
    );
    assert!(plan.argv.iter().any(|argument| argument == "--key"));
    let key = SecretInput::new("a+b<&\"'".into())?;
    for encoded in key_forms(key.expose()) {
        let input = format!("before {encoded} after");
        let mut output = Vec::new();
        redact_output(&key, input.as_bytes(), &mut output)?;
        assert_eq!(String::from_utf8(output)?, "before [redacted] after");
    }
    let config =
        json!({"models":{"synthetic":{"default":{"provider":"example"},"agent":{"provider":""}}}});
    assert_eq!(
        resolve_id(
            &config,
            "local",
            "synthetic",
            "agent",
            None,
            None,
            Some("framework")
        ),
        None
    );
    Ok(())
}
