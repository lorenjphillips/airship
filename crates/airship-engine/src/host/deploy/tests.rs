use super::*;
use std::{fs, sync::Mutex};

fn elf() -> Vec<u8> {
    let mut bytes = vec![0; 64];
    bytes[..6].copy_from_slice(b"\x7fELF\x02\x01");
    bytes[18] = 62;
    bytes
}

#[test]
fn release_resolution_requires_exact_unique_checksum_and_platform()
-> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::temp_dir().join(format!(
        "airship-artifact-{}",
        crate::operations::random_hex(12)?
    ));
    fs::create_dir(&root)?;
    let result = (|| -> Result<(), Box<dyn std::error::Error>> {
        let bytes = elf();
        fs::write(root.join("airship-linux-x86_64"), &bytes)?;
        assert!(resolve(Platform::LinuxIntel, std::slice::from_ref(&root)).is_err());
        fs::write(
            root.join("SHA256SUMS"),
            format!("{}  airship-linux-x86_64\n", hash(&bytes)),
        )?;
        assert_eq!(
            resolve(Platform::LinuxIntel, std::slice::from_ref(&root))
                .map_err(|e| io::Error::other(e.message))?
                .bytes,
            bytes
        );
        fs::write(root.join("airship-linux-x86_64"), b"changed")?;
        assert!(resolve(Platform::LinuxIntel, std::slice::from_ref(&root)).is_err());
        Ok(())
    })();
    fs::remove_dir_all(&root)?;
    result
}

struct Fixture(Mutex<Vec<(String, Vec<u8>)>>);
impl Runner for Fixture {
    fn run(&self, _: &SshRoute, command: &str, input: &[u8]) -> Result<Vec<u8>, ErrorRecord> {
        self.0
            .lock()
            .map_err(|_| error("internal", "fixture lock"))?
            .push((command.into(), input.into()));
        if input.is_empty() {
            Ok(b"Linux\nx86_64\n/fixture/it's home\n".to_vec())
        } else {
            Ok(Vec::new())
        }
    }
}

#[test]
fn injected_copy_uses_retained_bytes_and_quotes_home() -> Result<(), ErrorRecord> {
    let runner = Fixture(Mutex::new(Vec::new()));
    let route = SshRoute {
        executable: "/fixture/ssh".into(),
        alias: "box-b".into(),
        options: Vec::new(),
        binary: "unused".into(),
    };
    let target = discover(&runner, &route, None)?;
    let artifact = Artifact {
        bytes: elf(),
        sha256: hash(&elf()),
        source: "/fixture/artifact".into(),
    };
    copy(&runner, &route, &target, &artifact)?;
    let calls = runner
        .0
        .lock()
        .map_err(|_| error("internal", "fixture lock"))?;
    assert!(calls[1].0.contains("'/fixture/it'\\''s home'"));
    assert_eq!(calls[1].1, artifact.bytes);
    assert!(calls[1].0.contains(&artifact.sha256));
    Ok(())
}
