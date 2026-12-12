use super::{Model, Roster};
use crate::runtimes::{ReadAdapter, providers};

impl Roster {
    pub fn include_provider(
        &mut self,
        adapter: ReadAdapter,
        provider: &providers::Provider,
        fetched: &[String],
    ) {
        if !providers::supports(adapter, &provider.wire_api) {
            return;
        }
        let mut remaining = 4096usize.saturating_sub(
            self.models
                .iter()
                .filter(|model| model.provider.is_some())
                .count(),
        );
        if remaining == 0 {
            return;
        }
        let mut identities = self
            .models
            .iter()
            .map(|model| (model.provider.clone(), model.id.clone()))
            .collect::<std::collections::BTreeSet<_>>();
        for row in provider.model_rows_with(fetched) {
            if remaining == 0 {
                break;
            }
            let Some(id) = row["id"].as_str() else {
                continue;
            };
            if !identities.insert((Some(provider.id.clone()), id.into())) {
                continue;
            }
            self.models.push(Model {
                provider: Some(provider.id.clone()),
                provider_name: Some(provider.name.clone()),
                id: id.into(),
                label: id.into(),
                window: None,
                max_window: None,
                window_source: None,
                compact_pct: None,
                efforts: Vec::new(),
                default_effort: None,
                hidden: false,
                priority: i64::MAX,
                sources: row["sources"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|source| source.as_str().map(String::from))
                    .collect(),
            });
            remaining -= 1;
        }
    }
}
