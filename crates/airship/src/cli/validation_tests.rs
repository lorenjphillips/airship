use super::*;
use airship_protocol::catalog::Effect;

#[test]
fn unsupported_writes_refuse_dry_run_before_dispatch() {
    let home = std::env::temp_dir().join(format!("airship-dry-refusal-{}", std::process::id()));
    assert!(!home.exists());
    let dispatch_tripwire = || Err(ErrorRecord::usage("reached dispatch"));
    for spec in catalog::COMMANDS
        .iter()
        .filter(|spec| matches!(spec.effects, Effect::Write) && !spec.dry_run)
    {
        let mut args: Vec<_> = spec.path.iter().map(|word| (*word).to_owned()).collect();
        for arg in spec.args.iter().filter(|arg| arg.required) {
            args.extend(arg.flags.first().map(|flag| (*flag).to_owned()));
            if arg.kind != ArgType::Bool {
                args.push("sample".into());
            }
        }
        args.extend(["--dry-run".into(), "--json".into()]);
        let reply = execute_at(&args, true, &home, None, dispatch_tripwire);
        assert_eq!(reply.command, spec.id.wire(), "{args:?}");
        assert_eq!(reply.exit_code(), 2, "{args:?}");
        let error = reply.error.as_ref();
        assert_eq!(error.map(|e| e.code.as_str()), Some("bad_args"), "{args:?}");
        assert!(
            error.is_some_and(|e| e.message.ends_with("does not take --dry-run")),
            "{args:?}: {reply:?}"
        );
    }

    let valid = execute_at(&["version".into()], true, &home, None, dispatch_tripwire);
    assert_eq!(
        valid.error.as_ref().map(|e| e.message.as_str()),
        Some("reached dispatch")
    );
    assert!(!home.exists());
}
