use super::*;
use airship_engine::{
    runtimes::Runtime,
    units::{Spec, Unit, plain, worktree},
};
use moves::{
    retention,
    workspace::original::{self, Arriving, FOLDER, Left},
};

const LIMIT: Duration = Duration::from_secs(3);

#[derive(Clone)]
pub(super) struct Original {
    pub path: PathBuf,
    pub refused: Option<String>,
    left: Box<Unit>,
    bundle: PathBuf,
    digest: String,
}

pub(super) fn landed(service: &Service, id: &str) -> Result<Option<PathBuf>, ErrorRecord> {
    original::landed(&artifact(service, id, FOLDER)?).map_err(adapter_error)
}

pub(super) async fn find(service: &Service, moving: &Unit) -> Option<Original> {
    let request = Request::List { active_only: false };
    let Ok(Reply::Records(records)) = moves::request(&service.writer, request).await else {
        return None;
    };
    let departures = records.into_iter().filter(|record| {
        record.role == Role::Source
            && record.state == State::Released
            && record.binding.source == service.host
            && record.binding.unit == moving.id
    });
    let record = departures.max_by_key(|record| record.updated)?;
    let left: Box<Unit> = serde_json::from_value(record.spec["unit"].clone()).ok()?;
    let retained = service.home.join("moves/retained");
    let here = moving.host == service.host && moving.spec.cwd == left.spec.cwd;
    (!here).then_some(Original {
        path: PathBuf::from(&left.spec.cwd),
        refused: None,
        left,
        bundle: retained.join(&record.binding.id).join("bundle"),
        digest: record.manifest_sha256?,
    })
}

pub(super) async fn candidate(
    service: &Service,
    moving: &Unit,
    runtime: Option<&(dyn Runtime + Send + Sync)>,
    environment: &BTreeMap<String, String>,
) -> Option<Original> {
    let mut original = find(service, moving).await?;
    let trusted = plain::is_plain(&original.left.spec)
        || runtime.is_some_and(|runtime| original.trusted(runtime, environment));
    let used = match units::snapshot(service).await {
        Ok(units) => retention::occupied(&original.path, retention::others(&units.units, None)),
        Err(_) => true,
    };
    if used {
        original.refused = Some("is used by another session".into());
    } else if !trusted {
        original.refused = Some("is not trusted by the runtime".into());
    }
    Some(original)
}

impl Original {
    fn trusted(&self, runtime: &dyn Runtime, environment: &BTreeMap<String, String>) -> bool {
        let probe = || runtime.move_trust_probe(environment, &self.path, false);
        self.left.spec.launch.move_trust.is_none() && runtime.trusts_at_launch() || probe().is_ok()
    }

    fn as_left(&self) -> Left<'_> {
        Left {
            folder: &self.path,
            bundle: &self.bundle,
            digest: &self.digest,
        }
    }

    pub async fn compared(mut self) -> Self {
        if self.refused.is_none() {
            let copy = self.clone();
            let same = tokio::task::spawn_blocking(move || original::unchanged(&copy.as_left()));
            self.refused = match tokio::time::timeout(LIMIT, same).await {
                Ok(Ok(outcome)) => outcome.err().map(|failure| failure.message),
                _ => Some("could not be compared in time; the move compares it again".into()),
            };
        }
        self
    }

    pub fn land(
        &self,
        moved: &Path,
        prepared: &Path,
        bundle: &Path,
    ) -> Result<Option<String>, ErrorRecord> {
        if self.refused.is_some() {
            return Ok(self.refused.clone());
        }
        let vault = moves::session::directory(moved, Path::new(FOLDER)).map_err(adapter_error)?;
        let arriving = Arriving { prepared, bundle };
        let outcome = original::land(&vault, &self.as_left(), &arriving).map_err(adapter_error)?;
        Ok(outcome.err())
    }

    pub async fn resume(&self, service: &Service, spec: &mut Spec) {
        spec.launch.move_trust = self.left.spec.launch.move_trust;
        spec.worktree = self.left.spec.worktree.clone();
        let (Some(context), Some(_)) = (&service.units, &spec.worktree) else {
            return;
        };
        let (paths, own) = (context.launcher.paths.clone(), spec.clone());
        let valid = tokio::task::spawn_blocking(move || worktree::prepare(&paths, &own).is_ok());
        if !valid.await.unwrap_or_default() {
            spec.worktree = None;
        }
    }

    pub fn check(&self) -> Value {
        let path = self.path.display();
        moves::options::check(
            "dest.path",
            "info",
            format!("The session returns to its original folder: {path}"),
            "Only files that changed are updated and ignored files stay. Use --workspace for another folder",
        )
    }

    pub fn note(&self) -> String {
        let path = self.path.display();
        let refused = self.refused.as_deref().unwrap_or_default();
        format!("; original folder {path} not used: {refused}")
    }
}

pub(super) fn recover(moved: &Path) -> Result<(), ErrorRecord> {
    original::recover(&moved.join(FOLDER)).map_err(adapter_error)
}

pub(super) async fn put_back(
    service: &Service,
    binding: &moves::Binding,
) -> Result<(), ErrorRecord> {
    let vault = move_directory(service, &binding.id, FOLDER)?;
    let (units, own) = (units::snapshot(service).await?, binding.unit.clone());
    tokio::task::spawn_blocking(move || {
        let others = |path: &Path| {
            let others = retention::others(&units.units, Some(&own));
            Ok(retention::occupied(path, others))
        };
        original::undo(&vault, &others).map_err(adapter_error)
    })
    .await
    .map_err(|failure| error("internal", failure.to_string()))?
}
