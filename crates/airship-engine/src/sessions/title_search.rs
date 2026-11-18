use super::{Search, fold, index};
use serde_json::{Value, json};
use std::collections::BTreeSet;

pub(super) fn hits(references: &[index::Reference], request: &Search) -> Vec<Value> {
    let query = fold::fold(&request.query);
    let mut seen = BTreeSet::new();
    references.iter().filter(|reference| seen.insert(reference.key()) && fold::fold(&format!("{} {}", reference.name, reference.title["title"].as_str().unwrap_or_default())).contains(&query)).map(|reference| json!({"title":reference.title["title"],"title_source":reference.title["title_source"],"host":request.host,"unit":reference.name,"runtime":reference.runtime,"session_id":reference.session,"event_id":"","ts":null,"snippet":reference.title["title"].as_str().unwrap_or(&reference.name),"ranges":[]})).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn title_matches_do_not_require_events_or_repeat_per_launch() {
        let reference = index::Reference {
            unit: "unit".into(),
            name: "fixture".into(),
            runtime: "fixture".into(),
            session: "session".into(),
            cwd: "/fixture".into(),
            env: Default::default(),
            path: None,
            title: json!({"title":"Find search results","title_source":"manual"}),
        };
        let request = Search {
            host: "box".into(),
            query: "search".into(),
            unit: String::new(),
            limit: 30,
            before: String::new(),
        };
        let found = hits(&[reference.clone(), reference], &request);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0]["event_id"], "");
        assert_eq!(found[0]["snippet"], "Find search results");
    }
}
