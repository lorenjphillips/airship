use super::*;
use crate::{
    decisions::DecisionLimits,
    storage::{DbReply, DbRequest, SystemClock, Writer},
};
use std::{
    os::unix::fs::{PermissionsExt, symlink},
    path::PathBuf,
    sync::Arc,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;
struct Fixture {
    root: PathBuf,
    paths: Paths,
}
impl Fixture {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!("airship-secret-test-{}", random_hex(16)?));
        fs::create_dir(&root)?;
        let paths = Paths::resolve(&root.join("home"), fs::metadata(&root)?.uid())?;
        Ok(Self { root, paths })
    }
    fn writer(&self) -> storage::Result<Writer> {
        Writer::open(
            self.paths.clone(),
            "local".into(),
            Arc::new(SystemClock),
            DecisionLimits::default(),
        )
    }
    fn change(
        &self,
        writer: &Writer,
        value: Option<&str>,
    ) -> Result<Mutation, Box<dyn std::error::Error>> {
        let DbReply::Status(status) = writer.submit_blocking(DbRequest::ReadStatus)? else {
            return Err("status".into());
        };
        Ok(Mutation {
            authorization: Authorization {
                principal_key: "external:fixture".into(),
                asker_key: "fixture".into(),
                policy_revision: 0,
                inspect: InspectionScope::Operator,
            },
            generation: status.cursor.generation,
            key: RequestKey::generate(crate::storage::Clock::now(&SystemClock))?,
            id: "example".into(),
            value: value
                .map(|value| SecretInput::new(value.into()))
                .transpose()?,
            dry_run: false,
        })
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn writer_rotates_replays_and_removes_without_persisting_key_in_database() -> TestResult {
    let fixture = Fixture::new()?;
    let writer = fixture.writer()?;
    let request = fixture.change(&writer, Some("synthetic-private-value"))?;
    let key = request.key.clone();
    writer.submit_blocking(DbRequest::Secrets(Request::Change(request)))?;
    let path = fixture.paths.secrets().join("example.key");
    assert_eq!(fs::metadata(&path)?.mode() & 0o777, 0o600);
    assert_eq!(fs::metadata(fixture.paths.secrets())?.mode() & 0o777, 0o700);
    let mut replay = fixture.change(&writer, Some("different-private-value"))?;
    replay.key = key;
    writer.submit_blocking(DbRequest::Secrets(Request::Change(replay)))?;
    assert_eq!(fs::read_to_string(&path)?, "synthetic-private-value");
    writer.submit_blocking(DbRequest::Secrets(Request::Change(
        fixture.change(&writer, Some("rotated-private-value"))?,
    )))?;
    assert_eq!(fs::read_to_string(&path)?, "rotated-private-value");
    let connection = Connection::open(fixture.paths.database())?;
    let mut statement = connection.prepare("SELECT payload,result FROM operations")?;
    for row in statement.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
    })? {
        let (payload, result) = row?;
        assert!(!payload.contains("private-value"));
        assert!(!result.unwrap_or_default().contains("private-value"));
    }
    writer.submit_blocking(DbRequest::Secrets(Request::Change(
        fixture.change(&writer, None)?,
    )))?;
    assert!(!path.exists());
    Ok(())
}

#[test]
fn dry_run_and_refused_writes_leave_no_key_and_file_substitution_is_rejected() -> TestResult {
    let fixture = Fixture::new()?;
    let writer = fixture.writer()?;
    let mut request = fixture.change(&writer, Some("synthetic"))?;
    request.dry_run = true;
    writer.submit_blocking(DbRequest::Secrets(Request::Change(request)))?;
    assert!(!fixture.paths.secrets().exists());
    let mut request = fixture.change(&writer, Some("synthetic"))?;
    request.authorization.inspect = InspectionScope::Unit("unit-fixture".into());
    assert!(
        writer
            .submit_blocking(DbRequest::Secrets(Request::Change(request)))
            .is_err()
    );
    writer.submit_blocking(DbRequest::Secrets(Request::Change(
        fixture.change(&writer, Some("synthetic"))?,
    )))?;
    let path = fixture.paths.secrets().join("example.key");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644))?;
    assert!(
        writer
            .submit_blocking(DbRequest::Secrets(Request::Present("example".into())))
            .is_err()
    );
    fs::remove_file(&path)?;
    symlink(fixture.root.join("foreign"), &path)?;
    assert!(
        writer
            .submit_blocking(DbRequest::Secrets(Request::Change(
                fixture.change(&writer, Some("synthetic"))?
            )))
            .is_err()
    );
    assert!(!fixture.root.join("foreign").exists());
    assert!(!valid_id("../foreign"));
    Ok(())
}
