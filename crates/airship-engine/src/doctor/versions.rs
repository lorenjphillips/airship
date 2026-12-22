use super::{Check, Level};
use std::collections::BTreeMap;

type Identifier = (bool, u64, String);
type Order = (Vec<u64>, bool, Vec<Identifier>);

fn order(version: &str) -> Order {
    let version = version.split('+').next().unwrap_or_default();
    let (release, pre) = version.split_once('-').unwrap_or((version, ""));
    let mut release: Vec<u64> = release
        .split('.')
        .map(|part| part.parse().unwrap_or(0))
        .collect();
    while release.last() == Some(&0) {
        release.pop();
    }
    let pre: Vec<Identifier> = pre
        .split('.')
        .filter(|part| !part.is_empty())
        .map(|part| match part.parse() {
            Ok(number) => (false, number, String::new()),
            Err(_) => (true, 0, part.into()),
        })
        .collect();
    (release, pre.is_empty(), pre)
}

#[derive(Default)]
pub struct Versions(BTreeMap<String, BTreeMap<String, String>>);

impl Versions {
    pub fn collect(&mut self, host: &str, checks: &[Check]) {
        for check in checks.iter().filter(|check| check.level == Level::Pass) {
            let Some(runtime) = check
                .id
                .strip_prefix("runtime.")
                .filter(|name| !name.contains('.'))
            else {
                continue;
            };
            if check.detail.starts_with(|ch: char| ch.is_ascii_digit()) {
                self.0
                    .entry(runtime.into())
                    .or_default()
                    .insert(host.into(), check.detail.clone());
            }
        }
    }

    pub fn rows(&self) -> Vec<Check> {
        let mut rows = Vec::new();
        for (runtime, hosts) in &self.0 {
            let Some((latest_host, latest)) =
                hosts.iter().max_by_key(|(_, version)| order(version))
            else {
                continue;
            };
            for (host, version) in hosts {
                let id = format!("mesh.runtime.{runtime}.{host}");
                rows.push(if version == latest {
                    Check::new(&id, Level::Pass, format!("{host}: {runtime} {version}"))
                } else {
                    let relation = if order(version) < order(latest) {
                        "is behind"
                    } else {
                        "differs from"
                    };
                    Check::new(
                        &id,
                        Level::Warn,
                        format!("{host}: {runtime} {version} {relation} {latest} on {latest_host}"),
                    )
                    .remedy(format!("airship runtimes update {runtime} --host {host}"))
                });
            }
        }
        rows
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn installed(version: &str) -> Vec<Check> {
        vec![
            Check::new("runtime.synthetic", Level::Pass, "installed").detail(version),
            Check::new("runtime.synthetic.login", Level::Pass, "signed in").detail("9.9.9"),
            Check::new("runtime.absent", Level::Warn, "unavailable").detail("8.8.8"),
        ]
    }

    #[test]
    fn version_skew_warns_only_for_hosts_behind_the_newest() {
        let mut versions = Versions::default();
        versions.collect("box-a", &installed("2.10.0"));
        versions.collect("box-b", &installed("2.9.12"));
        versions.collect("box-c", &installed("2.10.0-beta.2"));
        versions.collect("box-d", &installed("unreadable"));
        let rows = versions.rows();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].level, Level::Pass);
        assert_eq!(rows[0].title, "box-a: synthetic 2.10.0");
        assert_eq!(rows[1].id, "mesh.runtime.synthetic.box-b");
        assert_eq!(rows[1].level, Level::Warn);
        assert!(rows[1].title.contains("behind 2.10.0 on box-a"));
        assert_eq!(
            rows[1].remedy.as_deref(),
            Some("airship runtimes update synthetic --host box-b")
        );
        assert_eq!(rows[2].level, Level::Warn);
    }

    #[test]
    fn matching_versions_are_reported_without_warnings() {
        let mut versions = Versions::default();
        versions.collect("box-a", &installed("1.2.3"));
        versions.collect("box-b", &installed("1.2.3"));
        assert!(versions.rows().iter().all(|row| row.level == Level::Pass));
        versions.collect("box-b", &installed("1.2.3+build"));
        assert!(
            versions
                .rows()
                .iter()
                .any(|row| row.title.contains("differs from"))
        );
        assert!(order("1.0.0-alpha.10") > order("1.0.0-alpha.9"));
        assert!(order("1.0.0") > order("1.0.0-rc.1"));
    }
}
