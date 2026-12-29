use super::*;

pub(in crate::infrastructure::daemon) fn is_candidate_address(at: &str) -> bool {
    at.strip_prefix("@candidate:")
        .is_some_and(|id| id.len() == 64 && id.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

fn inspect_source_directory(
    root: &std::path::Path,
    path: &str,
    cancellation: &CancellationToken,
) -> std::io::Result<unica_source_designer::directory_inspection::DirectoryInspection> {
    use std::io::{Error, ErrorKind};
    use std::path::Path;
    use unica_source_designer::directory_inspection::DirectoryInventory;
    use unica_workspace::discovery::lexical_contained_source_root;
    use unica_workspace::read::{open_directory_reader, DirectoryCandidateError};

    let checkpoint = || {
        if cancellation.is_cancelled() {
            Err(Error::other("inspection cancelled"))
        } else {
            Ok(())
        }
    };
    let candidate = lexical_contained_source_root(root, path).map_err(Error::other)?;
    let directory = open_directory_reader(&candidate)?;
    for marker in unica_source_designer::inventory::EDT_SOURCE_MARKERS {
        checkpoint()?;
        let mut components = Path::new(marker).iter();
        let file = components.next_back().expect("EDT marker is a file path");
        let exists = (|| {
            let mut parent = directory.try_clone()?;
            for component in components {
                parent = parent.open_directory_child(component)?;
            }
            parent.open_regular_child(file)
        })();
        match exists {
            Ok(_) => {
                return Ok(
                    unica_source_designer::directory_inspection::DirectoryInspection {
                        kind: "unsupported",
                        objects: Vec::new(),
                    },
                )
            }
            Err(error)
                if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {}
            Err(error) => return Err(error),
        }
    }
    let entries = directory.read_names_with_limit(None, checkpoint)?;
    let mut inventory = DirectoryInventory::default();
    let empty = entries.is_empty();
    for name in entries {
        checkpoint()?;
        let descriptor = Path::new(&name);
        if !descriptor
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("xml"))
        {
            continue;
        }
        if directory
            .open_directory_candidate(&name)
            .map_err(|error| match error {
                DirectoryCandidateError::Inspect(error) | DirectoryCandidateError::Open(error) => {
                    error
                }
            })?
            .is_some()
        {
            continue;
        }
        let file = directory.open_regular_child(&name)?;
        if file.hard_link_count()? != 1 {
            return Err(Error::other("descriptor has multiple links"));
        }
        inventory.observe(descriptor, file, checkpoint)?;
    }
    Ok(inventory.finish(empty))
}

impl CanonicalV13ReadService {
    pub(super) fn resolve_candidate(
        &self,
        invocation: &ActorBoundExecution,
        path: &str,
    ) -> Option<DomainResult> {
        let root = &invocation.workspace_context().workspace_root;
        let directory =
            unica_workspace::discovery::lexical_contained_source_root(root, path).ok()?;
        let sources = invocation.layout_sources().ok()?;
        if sources.iter().any(|source| {
            unica_workspace::paths::path_starts_with_host_root(&directory, source.root().path())
        }) {
            return None;
        }
        self.candidates.register_candidate(
            invocation.workspace_identity_hash().as_str(),
            &directory,
            path,
        )
    }
}

#[derive(Default)]
pub(crate) struct CandidateRegistry {
    locations: std::sync::Mutex<BTreeMap<(String, String), String>>,
}

impl CandidateRegistry {
    pub(in crate::infrastructure::daemon) fn register_candidate(
        &self,
        workspace: &str,
        directory: &std::path::Path,
        path: &str,
    ) -> Option<DomainResult> {
        unica_workspace::read::open_directory_reader(directory).ok()?;
        let mut hash = Sha256::new();
        hash.update(workspace.as_bytes());
        hash.update(directory.as_os_str().as_encoded_bytes());
        let at = format!("@candidate:{:x}", hash.finalize());
        self.locations.lock().expect("candidate registry").insert(
            (workspace.to_owned(), at.clone()),
            directory.to_str()?.to_owned(),
        );
        Some(resolve_result(ResolvedSource::new(
            at,
            "SourceSetCandidate",
            path,
            ResolvedLines::NotLineBased,
        )))
    }

    pub(in crate::infrastructure::daemon) fn view_candidate(
        &self,
        root: &std::path::Path,
        pages: &ViewCursorStore,
        workspace: &str,
        at: &str,
        arguments: &Map<String, Value>,
        cancellation: &CancellationToken,
    ) -> DomainResult {
        if arguments
            .keys()
            .any(|key| !matches!(key.as_str(), "at" | "limit" | "cursor"))
        {
            return error_result(
                None,
                RefusalCode::BadValue,
                "candidate view accepts at, limit and cursor",
            );
        }
        let limit = match arguments.get("limit") {
            None => 20,
            Some(value) => match value.as_u64() {
                Some(value @ 1..=50) => value as usize,
                _ => {
                    return error_result(
                        None,
                        RefusalCode::BadValue,
                        "limit must be an integer between 1 and 50",
                    )
                }
            },
        };
        let cursor = match arguments.get("cursor") {
            None => None,
            Some(Value::String(cursor)) => Some(cursor.as_str()),
            _ => return error_result(None, RefusalCode::BadValue, "cursor must be a string"),
        };
        let fresh = if cursor.is_some() {
            None
        } else {
            let Some(path) = self
                .locations
                .lock()
                .expect("candidate registry")
                .get(&(workspace.to_owned(), at.to_owned()))
                .cloned()
            else {
                return error_result(
                    None,
                    RefusalCode::NotFound,
                    "source set candidate is unknown",
                );
            };
            let inspected = inspect_source_directory(root, &path, cancellation);
            if cancellation.is_cancelled() {
                return error_result(None, RefusalCode::Cancelled, "inspection cancelled");
            }
            let Ok(data) = inspected else {
                return error_result(
                    None,
                    RefusalCode::BadValue,
                    "source set candidate cannot be read",
                );
            };
            Some((
                data.kind,
                data.objects
                    .into_iter()
                    .map(|object| json!(object))
                    .collect(),
            ))
        };
        crate::application::v13::view::page_source_directory(
            pages, workspace, at, limit, cursor, fresh,
        )
    }
}
