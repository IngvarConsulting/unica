use super::*;
use crate::application::v13::find::FindRequest;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Default, Serialize, Deserialize)]
struct Position {
    source: String,
    directory: String,
    owner: String,
    offered: usize,
    omitted: usize,
}

pub(super) struct LiveNames {
    start: Position,
    current: Position,
    request: FindRequest,
    query: String,
    keep: usize,
    watched: HashMap<String, bool>,
    skip: usize,
    hits: Vec<(String, Value)>,
}

impl LiveNames {
    pub(super) fn before_directory(&self, source: &str, directory: &str) -> bool {
        (source, directory) < (self.start.source.as_str(), self.start.directory.as_str())
    }

    fn enter(&mut self, source: &str, directory: &str, owner: &str, omitted: usize) -> bool {
        let unit = (source, directory, owner);
        let start = (
            self.start.source.as_str(),
            self.start.directory.as_str(),
            self.start.owner.as_str(),
        );
        if unit < start {
            return false;
        }
        self.skip = if unit == start { self.start.offered } else { 0 };
        self.current = Position {
            source: source.into(),
            directory: directory.into(),
            owner: owner.into(),
            omitted,
            ..Default::default()
        };
        true
    }

    pub(super) fn full(&self) -> bool {
        self.hits.len() >= self.keep
    }

    pub(super) fn offer(&mut self, at: &str, kind: &str, name: &str, synonym: Option<&str>) {
        if let Some(seen) = self.watched.get_mut(at) {
            *seen = true;
        }
        self.current.offered += 1;
        if self.current.offered <= self.skip
            || self.full()
            || !name.to_lowercase().contains(&self.query)
            || !self.request.accepts_name_kind(kind, at)
        {
            return;
        }
        let key = serde_json::to_string(&self.current).expect("encodable name search position");
        let title = crate::domain::node_view::compact_title(synonym.unwrap_or(name).to_string());
        self.hits.push((
            key,
            json!({"at":at,"kind":kind,"title":title,"reason":"name"}),
        ));
    }
}

impl DirectoryBuild {
    pub(super) fn enter_live_unit(&mut self, source: &str, directory: &str, owner: &str) -> bool {
        self.live
            .as_mut()
            .is_none_or(|live| live.enter(source, directory, owner, self.omissions.total))
    }
}

pub struct LiveNamePage {
    pub items: Vec<(String, Value)>,
    pub omissions: FindOmissions,
    pub present: HashSet<String>,
}

impl WorkspaceFindDirectoryBuilder {
    #[allow(clippy::too_many_arguments)]
    pub fn live_name_page(
        &self,
        sources: &[LayoutFindSource<'_>],
        request: FindRequest,
        query: &str,
        after: Option<&str>,
        keep: usize,
        watched: Vec<String>,
        deadline: ProviderDeadline,
        cancellation: &CancellationToken,
    ) -> Result<LiveNamePage, FindBuildError> {
        let start: Position = after
            .map(serde_json::from_str)
            .transpose()
            .map_err(|_| FindBuildError::new(RefusalCode::BadValue, "invalid live name position"))?
            .unwrap_or_default();
        let omitted = start.omitted;
        let mut build = DirectoryBuild {
            walks: Vec::new(),
            documents: Vec::new(),
            fact_bytes: 0,
            attempted_entries: 0,
            attempted_fact_bytes: 0,
            omissions: FindOmissions {
                total: omitted,
                details: Vec::new(),
            },
            include_module_aliases: false,
            ranker: None,
            repeated_kind: None,
            live: Some(LiveNames {
                start,
                current: Position::default(),
                request,
                query: query.trim().to_lowercase(),
                keep,
                watched: watched.into_iter().map(|at| (at, false)).collect(),
                skip: 0,
                hits: Vec::new(),
            }),
        };
        let mut ordered: Vec<_> = sources.iter().collect();
        ordered.sort_by_key(|source| source.name);
        for source in ordered {
            if !build.enter_live_unit(source.name, "", "")
                && source.name < build.live.as_ref().unwrap().start.source.as_str()
            {
                continue;
            }
            self.add_source(source, &mut build, deadline, cancellation)?;
            if build.live.as_ref().unwrap().full() {
                break;
            }
        }
        let live = build.live.expect("live name traversal");
        Ok(LiveNamePage {
            items: live.hits,
            present: live
                .watched
                .into_iter()
                .filter_map(|(at, seen)| seen.then_some(at))
                .collect(),
            omissions: build.omissions,
        })
    }
}
