use crate::application::tool_contracts::SurfaceRelease;
use serde_json::{json, Value};
use unica_navigation::source_navigation::{
    SOURCE_NAVIGATION_LIMIT_DEFAULT, SOURCE_NAVIGATION_LIMIT_MAX,
};

#[derive(Debug)]
pub struct V13ToolContract {
    pub name: &'static str,
    pub description: &'static str,
    pub input_schema: Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FindProjection {
    AddressCandidates,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SearchProjection {
    ContentOrSymbolMatches,
}

/// Semantic limits that cannot be expressed by a shallow input schema, kept
/// alongside it so later handlers must preserve the approved division of work.
#[derive(Debug)]
pub(crate) struct CatalogSemantics {
    pub(crate) find_projection: FindProjection,
    pub(crate) search_projection: SearchProjection,
    pub(crate) check_reads_persisted_state: bool,
    pub(crate) apply_dry_run_uses_validator_registry: bool,
    pub(crate) diff_is_read_only: bool,
    pub(crate) diff_cursor_keeps_the_saved_comparison: bool,
    pub(crate) diff_rejects_incomparable_node_kinds: bool,
    pub(crate) search_scope_is_logical_subtree_address: bool,
    pub(crate) docs_filters_source_kinds_not_provider_identities: bool,
    pub(crate) apply_operations_come_from_node_can_data: bool,
    pub(crate) run_dictionary_is_data_not_command_lines: bool,
    pub(crate) empty_optional_result_slots_are_omitted: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunIntent {
    ExtensionCheck,
    InfobaseCheck,
    Yaxunit,
    InfobaseCreate,
    SourceImport,
    SourceExport,
    SourceReexport,
    SourceFetch,
    SourceFetchDrop,
    SourceFetchAccept,
    ArtifactBuild,
    CfExport,
    CfImport,
    InfobaseExport,
    InfobaseImport,
    ClientRun,
    WebPublish,
    DebugServerStart,
    DebugServerStop,
    StandaloneStart,
    StandaloneStatus,
    StandaloneStop,
    StandaloneRestart,
    ExtensionList,
    ExtensionActivate,
    ConfigurationApply,
    ConfigurationReset,
}

/// Why `upload`, `apply` and `reset` are unavailable with the pinned runner and
/// what remains: the gap issue names the acceptance criteria.
const RUNNER_LOAD_GAP: &str = "unavailable with the pinned v8-runner adapter: the runner has push --no-apply, apply and reset, but the adapter does not run them yet, and the runner's upload of a CF/CFE file still applies the database configuration. Sources go through push, which applies the database configuration. Gap: https://github.com/IngvarConsulting/unica/issues/1246";

#[derive(Debug)]
pub struct RunOperation {
    pub intent: RunIntent,
    pub terminal: bool,
    pub rejects_sessions: bool,
    pub implemented: bool,
}

impl RunOperation {
    pub const fn name(&self) -> &'static str {
        match self.intent {
            RunIntent::ExtensionCheck => "extension.check",
            RunIntent::InfobaseCheck => "infobase.check",
            RunIntent::Yaxunit => "test.yaxunit",
            RunIntent::InfobaseCreate => "infobase.create",
            RunIntent::SourceImport => "push",
            RunIntent::SourceExport => "pull",
            RunIntent::SourceReexport => "source.reexport",
            RunIntent::SourceFetch => "fetch",
            RunIntent::SourceFetchDrop => "fetch.drop",
            RunIntent::SourceFetchAccept => "fetch.accept",
            RunIntent::ArtifactBuild => "make",
            RunIntent::CfExport => "download",
            RunIntent::CfImport => "upload",
            RunIntent::InfobaseExport => "infobase.dump",
            RunIntent::InfobaseImport => "infobase.restore",
            RunIntent::ClientRun => "launch",
            RunIntent::WebPublish => "web.publish",
            RunIntent::DebugServerStart => "debug-server.start",
            RunIntent::DebugServerStop => "debug-server.stop",
            RunIntent::StandaloneStart => "standalone.start",
            RunIntent::StandaloneStatus => "standalone.status",
            RunIntent::StandaloneStop => "standalone.stop",
            RunIntent::StandaloneRestart => "standalone.restart",
            RunIntent::ExtensionList => "extensions.list",
            RunIntent::ExtensionActivate => "extensions.set",
            RunIntent::ConfigurationApply => "apply",
            RunIntent::ConfigurationReset => "reset",
        }
    }

    pub const fn description(&self) -> &'static str {
        match self.intent {
            RunIntent::ExtensionCheck => "Check an external Designer extension directory against a selected main configuration before attaching it.",
            RunIntent::Yaxunit => "Plan preparation or run YAxUnit on a named file infobase and return its full test report.",
            RunIntent::InfobaseCheck => "Check login to the configured origin infobase without exporting sources. Success gives platformVersion of the 1C client used for login.",
            RunIntent::InfobaseCreate => {
                "Create origin. With no arguments a file infobase is initialized from the project's CONFIGURATION source set and a cluster infobase is created empty. For a new file infobase use empty:true or input with a workspace-relative .cf (applied configuration) or .dt (configuration and data). These two forms require no source set and refuse an existing infobase."
            }
            RunIntent::SourceImport => {
                "Push source sets and apply the database configuration, or delete an installed extension. Before loading a set the runner checks the infobase generation and refuses if the infobase moved ahead or this working copy has no memory of it; force:true overwrites the infobase instead. noApply is unavailable."
            }
            RunIntent::SourceExport => {
                "Fully replace a source set from the infobase with explicit force. Local-work protection and merge are unavailable."
            }
            RunIntent::SourceReexport => {
                "Re-export a source set in a writable export format through a temporary file infobase: the set is loaded into it with the platform line of the format and exported back in full, replacing the files of the set. The project infobase and files stay unchanged."
            }
            RunIntent::SourceFetch => {
                "Fetch the working configuration of the infobase into a new snapshot directory of the workspace without touching the sources, the runner's memory of exchanges or the infobase: the snapshot is the comparison base for incoming changes. The answer names the snapshot, its directory, the fingerprint of the source set at the moment of the fetch and the infobase generation when the runner confirms it."
            }
            RunIntent::SourceFetchAccept => {
                "Check a fetch snapshot against the current infobase generation, or adopt its raw state as the exchange baseline after a local merge. It does not change source files or the infobase."
            }
            RunIntent::SourceFetchDrop => {
                "Delete one snapshot of fetch by its snapshotId. It removes neither sources nor the current accepted comparison base. An absent snapshot is already deleted."
            }
            RunIntent::ArtifactBuild => {
                "Build a CF, CFE, EPF or ERF artifact from attached sources. External artifacts require a singleton Designer sourceSet and a declared main configuration."
            }
            RunIntent::CfExport => {
                "Export the working configuration, the database configuration, or an extension out of the infobase to a CF or CFE file."
            }
            RunIntent::CfImport => {
                "Upload a CF or CFE into the working configuration without applying the database configuration."
            }
            RunIntent::InfobaseExport => {
                "Export the complete infobase to a DT transfer file; this is not a backup."
            }
            RunIntent::InfobaseImport => {
                "Import a DT transfer file as the infobase; the mode states whether an absent infobase is created or the data of an existing one is discarded."
            }
            RunIntent::ExtensionList => "Read installed extensions through a previewed platform session. Each namePrefix is the provider-attested value or null when unknown.",
            RunIntent::ExtensionActivate => "Set the named installed extension active or inactive.",
            RunIntent::ConfigurationApply => "Apply the working configuration to the database configuration; unlike unica.apply this changes the infobase.",
            RunIntent::ConfigurationReset => "Discard pending configuration changes in the infobase, restoring its database configuration.",
            RunIntent::ClientRun => "Launch an interactive 1C client session.",
            RunIntent::WebPublish => "Prepare or verify a web publication for HTTP debugging before launching the browser.",
            RunIntent::DebugServerStart => "Get the debugger URL, infobase alias and confirmed debugging scope for origin. The owner identifies who provides the server: runner, cluster, standalone or external. Use the returned release operation for a lease in this session.",
            RunIntent::StandaloneStart => "Start the managed standalone server for origin or report its existing process. Return the verified local web client URL without opening a browser.",
            RunIntent::StandaloneStatus => "Inspect the managed standalone server for origin without starting or stopping anything. Return its state, readiness and verified web client URL when available.",
            RunIntent::StandaloneStop => "Stop only the standalone server owned by this working copy. Active sessions may be interrupted.",
            RunIntent::StandaloneRestart => "Restart this working copy's standalone server and return the current web client URL when available. Active sessions may be interrupted.",
            RunIntent::DebugServerStop => "Release the lease returned by debug-server.start for this working copy.",
        }
    }

    pub const fn support_reason(&self) -> Option<&'static str> {
        match self.intent {
            RunIntent::DebugServerStart | RunIntent::DebugServerStop if !self.implemented => {
                Some("debug-server.start and debug-server.stop require a v8-runner that supports debug-server.start contract version 2")
            }
            RunIntent::StandaloneStart | RunIntent::StandaloneStatus | RunIntent::StandaloneStop | RunIntent::StandaloneRestart => {
                Some(if self.implemented {
                    "Requires origin with standalone.managed.db-path pointing to an existing file infobase."
                } else {
                    "Install a compatible Unica bundle with managed standalone server support and verified web client URLs."
                })
            }
            RunIntent::SourceFetch | RunIntent::SourceFetchAccept if !self.implemented => {
                Some("fetch and fetch.accept require the bundled v8-runner with read-only snapshot support")
            }
            RunIntent::CfImport | RunIntent::ConfigurationApply | RunIntent::ConfigurationReset => {
                Some(RUNNER_LOAD_GAP)
            }
            RunIntent::SourceImport => Some("source push applies the database configuration; ordinary push checks the generation before loading, force:true overwrites the infobase without it, and noApply:true is unavailable"),
            RunIntent::SourceExport => Some("pull exports one source set with the runner; without force the runner chooses a partial or full export by its memory of earlier exchanges, force:true exports in full and replaces uncommitted and untracked files; Unica keeps no copy of the previous sources, and a failed export may leave a partial target"),
            RunIntent::SourceFetch => Some("fetch exports one source set in full into a snapshot directory under .build/unica/fetch; generation is null when the runner cannot confirm it"),
            RunIntent::SourceFetchAccept => Some("fetch.accept requires a snapshot with a provider-confirmed generation"),
            RunIntent::InfobaseCreate => Some("origin only; empty:true and input are file-only creation modes. The answer identifies the chosen mode and input. With no arguments initializesSources reports whether the project's source set was loaded."),
            _ => None,
        }
    }

    pub const fn execution(&self) -> &'static str {
        if self.terminal {
            "terminal"
        } else {
            "previewApply"
        }
    }

    pub const fn effects(&self) -> &'static [&'static str] {
        match self.intent {
            RunIntent::ExtensionCheck | RunIntent::StandaloneStatus => &[],
            RunIntent::StandaloneStart
            | RunIntent::StandaloneStop
            | RunIntent::StandaloneRestart => &["standaloneServer"],
            RunIntent::ArtifactBuild => &["workspaceFiles"],
            RunIntent::SourceExport | RunIntent::CfExport | RunIntent::InfobaseExport => {
                &["infobaseRead", "workspaceFiles"]
            }
            RunIntent::SourceReexport => &["workspaceFiles"],
            RunIntent::SourceFetch => &["infobaseRead", "workspaceFiles"],
            RunIntent::SourceFetchDrop => &["workspaceFiles"],
            RunIntent::SourceFetchAccept => &["infobaseRead", "workspaceFiles"],
            RunIntent::InfobaseCreate
            | RunIntent::SourceImport
            | RunIntent::CfImport
            | RunIntent::InfobaseImport => &["infobase"],
            RunIntent::ClientRun => &["clientSession"],
            RunIntent::Yaxunit => &["infobase", "clientSession"],
            RunIntent::WebPublish => &["webPublication"],
            RunIntent::DebugServerStart | RunIntent::DebugServerStop => &["debugServerSession"],
            RunIntent::InfobaseCheck | RunIntent::ExtensionList => &["infobaseRead"],
            RunIntent::ExtensionActivate
            | RunIntent::ConfigurationApply
            | RunIntent::ConfigurationReset => &["infobase"],
        }
    }

    pub fn args_schema(&self) -> Option<Value> {
        self.args_schema_for(&PINNED_RUNNER)
    }

    pub fn args_schema_for(&self, runner: &RunnerContract) -> Option<Value> {
        let mut schema = self.base_args_schema(runner)?;
        if runner.linked_launch {
            match self.intent {
                RunIntent::SourceImport => {
                    schema["properties"]["prepareLaunch"] = json!({
                        "type":"boolean", "default":false,
                        "description":"With dryRun:false, verify main on the named file infobase origin and return data.launchReceipt for one direct thin launch within five minutes. Never retry an uncertain push."
                    });
                    schema["allOf"] = json!([{
                        "if":{"required":["prepareLaunch"]},
                        "then":{"not":{"required":["delete"]}}
                    },{
                        "if":{"required":["prepareLaunch"],"properties":{"prepareLaunch":{"const":true}}},
                        "then":{"required":["sourceSet"],"properties":{"sourceSet":{"const":"main"},"force":{"const":false},"full":{"const":false}}}
                    }]);
                }
                RunIntent::ClientRun => {
                    schema["properties"]["afterPush"] = json!({
                        "type":"string","minLength":1,"pattern":r"\S",
                        "description":"Use data.launchReceipt from this workspace and infobase. Preview preserves it. One execution attempt within five minutes. Never retry without it."
                    });
                    schema["allOf"]
                        .as_array_mut()
                        .expect("launch conditions")
                        .push(json!({
                            "if":{"required":["afterPush"]},
                            "then":{"properties":{"clientMode":{"const":"thin"}}}
                        }));
                }
                _ => {}
            }
        }
        Some(schema)
    }

    fn base_args_schema(&self, runner: &RunnerContract) -> Option<Value> {
        match self.intent {
            RunIntent::ExtensionCheck => Some(json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["input", "base"],
                "properties": {
                    "input": {"type": "string", "minLength": 1, "description": "Local Designer export directory outside the project's source sets. Use an absolute path or a path relative to the workspace."},
                    "base": {"type": "string", "minLength": 1, "description": "Logical root address <sourceSet>:Configuration of the selected main configuration."}
                }
            })),
            RunIntent::Yaxunit => Some(json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["infobase", "sourceSet", "scope"],
                "properties": {
                    "infobase": {"type":"string", "minLength":1, "description":"Named file infobase in the workspace."},
                    "sourceSet": {"type":"string", "minLength":1, "description":"Test extension source set."},
                    "debugUrl": {"type":"string", "format":"uri", "description":"Address of the prepared dbgs endpoint."},
                    "scope": {
                        "oneOf": [
                            {"type":"object","additionalProperties":false,"required":["mode"],"properties":{"mode":{"const":"all"}}},
                            {"type":"object","additionalProperties":false,"required":["mode","module"],"properties":{"mode":{"const":"module"},"module":{"type":"string","minLength":1}}},
                            {"type":"object","additionalProperties":false,"required":["mode","module","name"],"properties":{"mode":{"const":"procedure"},"module":{"type":"string","minLength":1},"name":{"type":"string","minLength":1}}},
                            {"type":"object","additionalProperties":false,"required":["mode","tests"],"properties":{"mode":{"const":"rerun"},"tests":{"type":"array","minItems":1,"items":{"type":"string","minLength":1}}}}
                        ]
                    }
                }
            })),
            RunIntent::InfobaseCheck | RunIntent::ExtensionList => {
                Some(json!({"type":"object","additionalProperties":false,"properties":{}}))
            }
            RunIntent::ExtensionActivate => Some(
                json!({"type":"object","additionalProperties":false,"required":["name","active"],"properties":{"name":{"type":"string","description":"Installed extension name, a 1C identifier."},"active":{"type":"boolean","description":"True to activate; false to deactivate without deleting."}}}),
            ),
            RunIntent::ConfigurationApply => Some(
                json!({"type":"object","additionalProperties":false,"properties":{"extension":{"type":"string","description":"1C extension name; omit to target the main configuration."}}}),
            ),
            RunIntent::ConfigurationReset => Some(
                json!({"type":"object","additionalProperties":false,"required":["force"],"properties":{"extension":{"type":"string","description":"1C extension name; omit to target the main configuration."},"force":{"const":true,"description":"Must be true to reset; session management and generation checks are unavailable."}}}),
            ),

            RunIntent::CfExport => Some(json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "state": {"type": "string", "enum": ["working", "database"]},
                    "output": {"type": "string", "description": "Workspace-relative .cf or .cfe output path."},
                    "extension": {"type": "string", "description": "1C extension name; omit for the main configuration."}
                },
                "required": ["state", "output"]
            })),
            RunIntent::InfobaseExport => Some(json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "output": {"type": "string", "description": "Workspace-relative .dt output path."}
                },
                "required": ["output"]
            })),
            RunIntent::InfobaseCreate => Some(json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "empty": {"type":"boolean", "const":true, "description":"Create an empty file infobase."},
                    "input": {"type":"string", "minLength":1, "pattern":"\\.([cC][fF]|[dD][tT])$", "description":"A workspace-relative, readable .cf or .dt for initial creation of a file infobase."}
                },
                "required": [],
                "not": {"required":["empty","input"]}
            })),
            RunIntent::ArtifactBuild => Some(json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "output": {"type": "string", "description": "Workspace-relative .cf, .cfe, .epf or .erf file to build. External builds publish one file and preserve its neighbors."},
                    "sourceSet": {"type": "string", "description": "Name of one source set declared in v8project.yaml; required for .epf/.erf, with exactly one matching external object."},
                    "extension": {"type": "string", "description": "Extension name in the infobase for a .cfe output; required for .cfe and refused for other output kinds."}
                },
                "required": ["output"]
            })),
            RunIntent::SourceReexport => Some(
                json!({"type":"object","additionalProperties":false,"required":["sourceSet","format"],"properties":{"sourceSet":{"type":"string","description":"Declared source set to re-export."},"format":{"type":"string","description":"Writable export format: 2.20 is written by 1C 8.3.27, 2.21 by 8.5.1, 2.22 by 8.5.4; that platform line must be installed. Another value is refused with the list of writable formats."}}}),
            ),
            RunIntent::SourceFetch => Some(
                json!({"type":"object","additionalProperties":false,"properties":{"sourceSet":{"type":"string","description":"Declared source set to fetch from the infobase; omit for the main configuration."},"extension":{"type":"string","description":"1C extension name; required for an extension source set and must match it."}}}),
            ),
            RunIntent::SourceFetchDrop | RunIntent::SourceFetchAccept => Some(
                json!({"type":"object","additionalProperties":false,"required":["snapshotId"],"properties":{"snapshotId":{"type":"string","pattern":"^[0-9a-f]{32}$","description":"snapshotId from the answer of fetch."}}}),
            ),
            RunIntent::SourceExport => Some(
                json!({"type":"object","additionalProperties":false,"properties":{"sourceSet":{"type":"string","description":"Declared source set to export from the infobase; omit for the main configuration."},"extension":{"type":"string","description":"1C extension name; required for an extension source set and must match it."},"force":{"type":"boolean","description":"true exports the whole set and replaces it, including uncommitted and untracked files. Omit to let the runner choose a partial or full export by its memory of earlier exchanges."}}}),
            ),
            RunIntent::SourceImport => Some(
                json!({"type":"object","additionalProperties":false,"properties":{"sourceSet":{"type":"string","description":"Declared source set to push; omit to push all declared sets."},"full":{"type":"boolean","description":"Request a full rebuild instead of letting the runner choose the loading mode."},"force":{"type":"boolean","description":"true overwrites the infobase: every selected set is loaded in full without checking the infobase generation or this working copy's memory of it, and changes made in the infobase are lost. Omit to push with the generation check."},"noApply":{"const":false,"description":"Must be false if supplied; source push always applies the database configuration."},"delete":{"type":"string","description":"Installed extension platform name to delete, including its data. Exclusive with source sending options."}},"oneOf":[{"required":["delete"],"not":{"anyOf":[{"required":["sourceSet"]},{"required":["full"]},{"required":["force"]},{"required":["noApply"]}]}},{"not":{"required":["delete"]}}]}),
            ),
            RunIntent::CfImport => Some(json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "input": {"type": "string", "description": "Workspace-relative .cf file to import as the main configuration, or .cfe file to import as an extension."},
                    "extension": {"type": "string", "description": "Extension name the infobase will know the .cfe by; required for .cfe and refused for .cf."}
                },
                "required": ["input"]
            })),
            RunIntent::InfobaseImport => Some(json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "input": {"type": "string", "description": "Workspace-relative .dt transfer file to load."},
                    "mode": {
                        "type": "string",
                        "enum": ["create", "replace"],
                        "description": "Which irreversible change is allowed: create an absent infobase, or replace the data of an existing one. A mode that does not match the observed target is refused."
                    }
                },
                "required": ["input", "mode"]
            })),
            RunIntent::StandaloneStart | RunIntent::StandaloneRestart => Some(json!({
                "type":"object","additionalProperties":false,
                "properties":{"debug":{"type":"boolean","description":"Enable or disable the debug server. Omit to keep the previous setting."}}
            })),
            RunIntent::StandaloneStatus | RunIntent::StandaloneStop => Some(json!({
                "type":"object","additionalProperties":false,"properties":{}
            })),
            RunIntent::WebPublish => Some(json!({
                "type":"object","additionalProperties":false,"required":["prepareDebug"],
                "properties":{"prepareDebug":{"type":"string","pattern":"^http://(?:127[.]0[.]0[.]1|localhost):[0-9]+/?$","description":"IDE HTTP debugger endpoint with an explicit port. The receipt separately names the address for the web client."}}
            })),
            RunIntent::DebugServerStart => Some(json!({
                "type":"object","additionalProperties":false,"required":["ownerPid"],
                "properties":{"ownerPid":{"type":"integer","minimum":1,"maximum":u32::MAX,
                    "description":"Process ID of the long-lived IDE that owns any local debug server created for this session."}}
            })),
            RunIntent::DebugServerStop => Some(json!({
                "type":"object","additionalProperties":false,"required":["session"],
                "properties":{"session":{"type":"string","pattern":"^[0-9a-f]{32}$","description":"Lease token from the release operation returned by debug-server.start."}}
            })),
            RunIntent::ClientRun => Some(client_run_args_schema(runner.interactive_login)),
        }
    }
}

/// Capabilities of the exact provider version verified by the Unica adapter.
pub struct RunnerContract {
    pub version: &'static str,
    pub project_history: bool,
    pub linked_launch: bool,
    pub interactive_login: bool,
    pub debug_server_start_v2: bool,
    pub managed_standalone: bool,
    pub read_only_snapshots: bool,
    pub pinned_dependency_download: bool,
}

pub const DEBUG_SERVER_START_CONTRACT_VERSION: u8 = 2;
pub const YAXUNIT_RUNNER_VERSION: &str = PINNED_RUNNER.version;

pub const PINNED_RUNNER: RunnerContract = RunnerContract {
    version: "0.19.14",
    // The release pinned in tools.lock.json predates the combined CLI stream.
    project_history: false,
    linked_launch: false,
    interactive_login: true,
    debug_server_start_v2: true,
    managed_standalone: false,
    read_only_snapshots: true,
    pinned_dependency_download: true,
};

fn client_run_args_schema(supports_interactive_login: bool) -> Value {
    let mut schema = json!({
        "type": "object",
        "additionalProperties": false,
        "properties": {
            "clientMode": {"type": "string", "enum": ["designer", "thin", "thick", "ordinary", "web"], "description": "1C client to launch."},
            "webDebugUrl": {"type":"string","description":"HTTP debugger address confirmed for the web client by web.publish."},
            "debugUrl": {"type": "string", "format": "uri", "pattern": r"^http://(?:[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?(?:[.][a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?)*|\[[0-9a-f:.]+\]):(?:[1-9][0-9]{0,3}|[1-5][0-9]{4}|6[0-4][0-9]{3}|65[0-4][0-9]{2}|655[0-2][0-9]|6553[0-5])(?![\s\S])", "description": "Exact HTTP address of the running dbgs chosen for DAP attach. Supply a canonical DNS name, IPv4 or bracketed IPv6 and an explicit port. Thin clients only."},
            "execute": {"type": "string", "description": "Workspace-relative .epf or .erf external processor to run with /Execute; enterprise clients only."},
            "applicationParameter": {"type": "string", "description": "Exact /C value for an enterprise client; empty is distinct from omitted, NUL and designer are rejected. May accompany execute."},
            "waitForExit": {"type": "boolean", "default": false, "description": "Wait for thin-client completion; requires execute (.epf) or applicationParameter, and waitTimeoutMs."},
            "waitTimeoutMs": {"type": "integer", "minimum": 1, "maximum": 86400000, "description": "Bound for waitForExit in milliseconds."}
        },
        "required": ["clientMode"],
        "allOf": [{
            "if":{"required":["webDebugUrl"]}, "then":{"properties":{"clientMode":{"const":"web"}}}
        }, {
            "if":{"properties":{"clientMode":{"const":"web"}}},
            "then":{"not":{"anyOf":[{"required":["execute"]},{"required":["applicationParameter"]},{"required":["waitForExit"]},{"required":["waitTimeoutMs"]}]}}
        }, {
            "if": {"required": ["applicationParameter"]},
            "then": {"properties": {"clientMode": {"enum": ["thin", "thick", "ordinary"]}}}
        }, {
            "if": {"required": ["debugUrl"]},
            "then": {"properties": {"clientMode": {"const": "thin"}}}
        }, {
            "if": {"required": ["interactiveLogin"]},
            "then": {"properties": {"clientMode": {"const": "thin"}}}
        }]
    });
    if supports_interactive_login {
        schema["properties"]["interactiveLogin"] = json!({
            "type": "boolean",
            "description": "Use the native 1C login for this thin client, omitting project credentials. Supports debugUrl. True requires launching without waiting for exit."
        });
        let conditions = schema["allOf"].as_array_mut().expect("launch conditions");
        conditions.push(json!({
            "if": {"required": ["interactiveLogin"], "properties": {"interactiveLogin": {"const": true}}},
            "then": {"properties": {"waitForExit": {"const": false}}, "not": {"required": ["waitTimeoutMs"]}}
        }));
    } else {
        // An explicit false is an ordinary thin launch. Only named properties advertise
        // capabilities to Designer, so a provider without native login must not list it.
        schema["patternProperties"] = json!({r"^interactiveLogin(?![\s\S])": {"const": false}});
    }
    schema
}

#[derive(Debug)]
pub struct V13Catalog {
    pub tools: Vec<V13ToolContract>,
    pub(crate) semantics: CatalogSemantics,
    pub run_dictionary: Vec<RunOperation>,
    pub(crate) result_envelope_schema: Value,
}

/// Returns the canonical v0.13 catalog selected by package routing. V12 is
/// retained only as an explicit compatibility/test seam and has no v0.13
/// catalog.
pub fn catalog_for(release: SurfaceRelease) -> Option<V13Catalog> {
    match release {
        SurfaceRelease::V12 => None,
        SurfaceRelease::V13 => Some(V13Catalog {
            tools: vec![
                V13ToolContract {
                    name: "view",
                    description: "Inspect the workspace with no arguments, or read one logical 1C node by address. Collection pages report data.offset and data.total. Root metadata collections keep Configuration.xml registration order. For example, main:Catalog lists catalogs. Each row gives its address (at), kind and name (title). props.synonym is the optional localized name; props.children counts explicitly declared children of all kinds. Zero means none declared; a missing count is unknown. Open the row's at, then the Form branch's returned at to list its forms. For a clipped synonym, follow the address in limits. offset and from start a fresh question; cursor continues its immutable snapshot.",
                    input_schema: schema(
                        json!({
                            "at": logical_address_with("Qualified logical address: <sourceSet>:<Kind>[.<Name>...]. A source set candidate address returned by resolve reads its kind and paged inventory. A node answer lists its operations in can; append .Can.<op> for one operation's argument contract. Omit for the workspace."),
                            // No schema `default` (#1210): form clients send it, and
                            // limit without at is refused.
                            "limit": {"type": "integer", "minimum": 1, "maximum": 50,
                                "description": "Maximum child items per addressed view page, from 1 to 50; valid only with at. Omit for 20. Root metadata object lists target 8 KiB per page; other collections target 64 KiB. A page may stop earlier by size. An indivisible item remains whole."},
                            "cursor": cursor("For the next page, repeat the same at and limit with the cursor from the result. Stop when the result has no cursor."),
                            "offset": {"type":"integer", "minimum":0, "description":"Start a collection page at this zero-based position, without reading prior pages. Exclusive with from and cursor. Positions beyond the end return an empty page with data.offset equal to data.total."},
                            "from": {"type":"string", "description":"Start at the first registered name beginning with this prefix, ignoring Unicode case. Exclusive with offset and cursor. No match returns an empty page with data.offset equal to data.total. Names, not synonyms, are matched."},
                        }),
                        json!([]),
                    ),
                },
                V13ToolContract {
                    name: "apply",
                    description: "Plan typed edits with at and ops without writing; execute that saved plan with executionToken alone. Use data.executionToken from the successful plan response.",
                    input_schema: schema_for_saved_apply_plan(
                        json!({
                            "at": logical_address(),
                            "ops": {
                                "type": "array",
                                "description": "Ordered operations advertised by the target node's can data.",
                                "minItems": 1,
                                "items": {
                                    "type": "object",
                                    "additionalProperties": false,
                                    "properties": {
                                        "op": {"type": "string", "description": "Operation name from the target node's can data."},
                                        "args": data_object("Arguments for this typed operation."),
                                    },
                                    "required": ["op"],
                                },
                            },
                        }),
                        json!(["at", "ops"]),
                    ),
                },
                V13ToolContract {
                    name: "resolve",
                    description: "Bridge between a logical address and the source layout, in both directions. Use it when paths arrived from outside Unica - host grep hits, a diff, a build log, a stack trace - or when a file has to be opened outside Unica: `paths` turns many of them into addresses in one call. To find an object by name use search; to read it use view.",
                    input_schema: schema(
                        json!({
                            "at": logical_address_with("Qualified logical address whose source location is needed."),
                            "path": {"type": "string", "description": "Path to a source file, object directory or undeclared source set inside the workspace. For a source set candidate, pass the returned data.at to view."},
                            "paths": {
                                "type": "array",
                                "minItems": 1,
                                "items": {"type": "string"},
                                "description": "Batch of paths, each optionally `path:line` with a 1-based file line as `grep -n` prints it. Answers `data.items` in input order with `at` and `kind`; with a line, `line` is `inMethod` (`at` is the method holding it), `outsideMethod` (`at` is the module) or `notLineBased` (a tree file; `at` is its object). A failed item carries `code` and `message` instead; the others still resolve.",
                            },
                        }),
                        json!([]),
                    ),
                },
                V13ToolContract {
                    name: "search",
                    description: "Search BSL module text, metadata names and synonyms, or references to a metadata object. Optionally under one logical subtree. Results use pages; `symbol` and `semantic` report whether their finite search window is complete. Names report descriptor-read coverage separately from approximate name matching.",
                    input_schema: search_schema(json!({
                        "query": {"type": "string", "description": "Literal BSL text, symbol, or metadata name to search for."},
                        "at": logical_address_with("Qualified address of a named top-level metadata object for the references corpus."),
                        "match": {"type":"string","enum":["nameContains"],"description":"For names: match a case-insensitive substring of the metadata name only."},
                        "corpus": {"type": "string", "enum": ["text", "names", "references"], "description": "Where to search: `text` matches BSL module content and answers scope, line, column, snippet and the proven module address at; a hit without one carries unaddressed and fileId instead; `names` matches metadata names and synonyms and answers at, kind and title; `references` uses at and answers the referrer address, search area and property or line. Defaults to `text`."},
                        "kind": {"type": "string", "description": "`names` corpus only: narrow the search to one logical node kind."},
                        "role": {"type": "string", "enum": ["symbol", "semantic"], "description": "`text` corpus only: which provider answers. `symbol` uses the symbol index, `semantic` matches by meaning. Omit for the literal search, which pages to the last match; its first page adds `data.totals`, the exact matches and files by kind and the leading modules."},
                        "scope": logical_subtree_address(),
                        "regex": {"type": "boolean", "description": "Literal search without a role: match a regular expression instead of the literal text."},
                        "ignoreCase": {"type": "boolean", "description": "Literal search without a role: ignore letter case. Omit to match case."},
                        "limit": {"type": "integer", "minimum": 1, "maximum": 50,
                            "description": "Maximum matches per page, from 1 to 50. `symbol` and `semantic` may stop after their first 200 retrieved matches and mark the search incomplete."},
                        "cursor": cursor("Continue a previous search page. Bound to the question, source sets and page limit. Text search reads live sources; indexed providers report freshness and the build generation when known."),
                    })),
                },
                V13ToolContract {
                    name: "check",
                    description: "Confirm workspace source-set admission, or validate one logical node: readability plus every validator its kind owns. The workspace inspection runs to its end; capacity and other fixed failures require their reported cause to be resolved. Node findings and workspace diagnostic groups are returned in stable pages; every page repeats the whole verdict.",
                    input_schema: schema(
                        json!({
                            // One type per field and no schema `default` (#1210, #1211):
                            // some clients refuse type arrays, form clients send defaults.
                            // An explicit null is still accepted as an omitted field.
                            "at": logical_address_with("Qualified logical address: <sourceSet>:<Kind>[.<Name>...]. Omit to check workspace source-set admission; null is treated as omitted."),
                            "limit": {"type": "integer", "minimum": 1, "maximum": super::check::MAX_CHECK_LIMIT, "description": format!("Maximum diagnostics in one page, from 1 to {}: node findings, or workspace diagnostic groups without at. Omit for {}; null is treated as omitted. Pages are also bounded by encoded bytes.", super::check::MAX_CHECK_LIMIT, super::check::DEFAULT_CHECK_LIMIT)},
                            "cursor": cursor("Continue the same check with the same limit: the same node with at, or the same workspace verdict without it; later pages read the result saved by the first page. Omit, or pass an empty string or null, for the first page."),
                        }),
                        json!([]),
                    ),
                },
                V13ToolContract {
                    name: "diff",
                    description: "Compare readable logical nodes, or read exact source changes from a saved apply plan before execution.",
                    input_schema: schema_for_plan_diff(),
                },
                V13ToolContract {
                    name: "run",
                    description: "List canonical runtime operations and their invocation contract, or preview/execute one listed operation.",
                    input_schema: schema(
                        json!({
                            "op": {"type": "string", "description": "Runner 1.0 operation name; omit to list the target dictionary and adapter support."},
                            "infobase": {"type":"string", "description":"Named infobase; defaults to origin. The pinned runner adapter supports only origin."},
                            "args": data_object("Typed arguments for the selected operation."),
                            "dryRun": {"type": "boolean", "description": "Required by previewApply operations: true returns a non-mutating preview; false executes with the current arguments without requiring a prior preview."},
                        }),
                        json!([]),
                    ),
                },
                V13ToolContract {
                    name: "docs",
                    description: "Search bundled Unica and safe 1C documentation by topic, or open a document locator. Search hits and long document text use pages; each search source reports whether its retrieved window is complete.",
                    input_schema: schema(
                        json!({
                            "query": {"type": "string", "description": "Documentation question, search phrase, or an exact documentId returned by this tool. Platform-help locators include the installation build: `platform-syntax-help:<platform-build>:<corpus>:<path>`."},
                            "source": {"type": "string", "description": "Optional documented source kind, not a provider identity."},
                            "limit": {"type": "integer", "minimum": 1, "maximum": 50, "default": 20, "description": "Maximum hits per search page or text fragments per long document page, from 1 to 50. A text fragment is one line or at most 16 KiB of a longer line; short documents still arrive whole."},
                            "cursor": cursor("Continue the same documentation search or long document. A document cursor checks its complete text and metadata for changes; concatenate document.text fragments in page order."),
                        }),
                        json!(["query"]),
                    ),
                },
                V13ToolContract {
                    name: "dependencies.install",
                    description: "Install selected pinned dependencies in the managed cache and return their verified versions. Discover project dependencies with unica.view.",
                    input_schema: schema(
                        json!({
                            "components": super::dependencies::components_input(),
                            "version": {"type": "string", "description": "Exact YAxUnit release version on record in this Unica package. Only accepted with components [\"yaxunit\"]. Omit to install the default pinned version."},
                        }),
                        json!(["components"]),
                    ),
                },
            ],
            semantics: CatalogSemantics {
                find_projection: FindProjection::AddressCandidates,
                search_projection: SearchProjection::ContentOrSymbolMatches,
                check_reads_persisted_state: true,
                apply_dry_run_uses_validator_registry: true,
                diff_is_read_only: true,
                diff_cursor_keeps_the_saved_comparison: true,
                diff_rejects_incomparable_node_kinds: true,
                search_scope_is_logical_subtree_address: true,
                docs_filters_source_kinds_not_provider_identities: true,
                apply_operations_come_from_node_can_data: true,
                run_dictionary_is_data_not_command_lines: true,
                empty_optional_result_slots_are_omitted: true,
            },
            run_dictionary: run_dictionary(Some(&PINNED_RUNNER)),
            result_envelope_schema: result_envelope_schema(),
        }),
    }
}

/// Planning and execution are disjoint shapes: execution carries only the saved token.
fn schema_for_saved_apply_plan(properties: Value, required: Value) -> Value {
    let plan = schema(properties.clone(), required);
    let token = json!({"type": "string", "minLength": 1, "description": "data.executionToken returned by a successful plan; executes that saved plan without resending at or ops."});
    let execute = schema(
        json!({"executionToken": token.clone()}),
        json!(["executionToken"]),
    );
    let mut properties = properties;
    properties
        .as_object_mut()
        .unwrap()
        .insert("executionToken".into(), token);
    let mut result = schema(properties, json!([]));
    // Some tool clients reject composition at the schema root. Select by presence so an
    // invalid token can never fall back to planning, even alongside at and ops.
    result["if"] = json!({"required": ["executionToken"]});
    result["then"] = execute;
    result["else"] = plan;
    result
}

fn schema_for_plan_diff() -> Value {
    let limit = json!({"type": "integer", "minimum": 1, "maximum": super::diff::MAX_DIFF_LIMIT,
        "description": format!("Maximum differences on one page; default {}. Pages are also bounded by encoded bytes.", super::diff::DEFAULT_DIFF_LIMIT)});
    let compare = schema(
        json!({"left": logical_address_with("Qualified logical address of the left node."), "right": logical_address_with("Qualified logical address of the right node."), "limit": limit,
            "cursor": cursor("Continue the same left/right pair with the same limit; later pages read the pair saved by the first page. Omit, or pass an empty string or null, for the first page.")}),
        json!(["left", "right"]),
    );
    let saved = schema(
        json!({
            "executionToken": {"type": "string", "minLength": 1, "description": "Token from apply planning; reads stored before/after bytes without executing."},
            "limit": {"type": "integer", "minimum": 1, "maximum": SOURCE_NAVIGATION_LIMIT_MAX,
                "description": format!("Maximum saved source chunks; default {SOURCE_NAVIGATION_LIMIT_DEFAULT}. Pages are also bounded by encoded bytes.")},
            "cursor": cursor("Continue the same saved plan with the same limit.")
        }),
        json!(["executionToken"]),
    );
    let mut properties = compare["properties"].clone();
    properties
        .as_object_mut()
        .unwrap()
        .extend(saved["properties"].as_object().unwrap().clone());
    properties["limit"] = compare["properties"]["limit"].clone();
    properties["cursor"] = cursor("Continue the same left/right pair or saved plan with the same arguments and limit. Omit, or pass an empty string or null, for the first page.");
    let mut result = schema(properties, json!([]));
    result["if"] = json!({"required": ["executionToken"]});
    result["then"] = saved;
    result["else"] = compare;
    result
}

fn search_schema(properties: Value) -> Value {
    let mut result = schema(properties, json!([]));
    result["if"] =
        json!({"required": ["corpus"], "properties": {"corpus": {"const": "references"}}});
    result["then"] = json!({"required": ["at"]});
    result["else"] = json!({"required": ["query"]});
    result
}

fn schema(properties: Value, required: Value) -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "properties": properties,
        "required": required,
    })
}

fn logical_address() -> Value {
    logical_address_with("Qualified logical address: <sourceSet>:<Kind>[.<Name>...]. Omit only for workspace bootstrap where allowed.")
}

fn logical_address_with(description: &'static str) -> Value {
    json!({"type": "string", "description": description})
}

fn logical_subtree_address() -> Value {
    json!({"type": "string", "description": "logical subtree address"})
}

fn data_object(description: &'static str) -> Value {
    json!({"type": "object", "description": description})
}

fn cursor(description: &'static str) -> Value {
    json!({"type": "string", "description": description})
}

pub fn run_dictionary(runner: Option<&RunnerContract>) -> Vec<RunOperation> {
    [
        RunIntent::ExtensionCheck,
        RunIntent::InfobaseCheck,
        RunIntent::Yaxunit,
        RunIntent::InfobaseCreate,
        RunIntent::SourceImport,
        RunIntent::SourceExport,
        RunIntent::SourceReexport,
        RunIntent::SourceFetch,
        RunIntent::SourceFetchDrop,
        RunIntent::SourceFetchAccept,
        RunIntent::ArtifactBuild,
        RunIntent::CfExport,
        RunIntent::CfImport,
        RunIntent::InfobaseExport,
        RunIntent::InfobaseImport,
        RunIntent::ClientRun,
        RunIntent::WebPublish,
        RunIntent::DebugServerStart,
        RunIntent::DebugServerStop,
        RunIntent::StandaloneStart,
        RunIntent::StandaloneStatus,
        RunIntent::StandaloneStop,
        RunIntent::StandaloneRestart,
        RunIntent::ExtensionList,
        RunIntent::ExtensionActivate,
        RunIntent::ConfigurationApply,
        RunIntent::ConfigurationReset,
    ]
    .into_iter()
    .map(|intent| {
        let terminal = matches!(
            intent,
            RunIntent::ExtensionCheck
                | RunIntent::ClientRun
                | RunIntent::DebugServerStart
                | RunIntent::DebugServerStop
                | RunIntent::StandaloneStatus
        );
        RunOperation {
            intent,
            terminal,
            rejects_sessions: terminal
                && !matches!(
                    intent,
                    RunIntent::ExtensionCheck | RunIntent::StandaloneStatus
                ),
            implemented: match intent {
                RunIntent::DebugServerStart | RunIntent::DebugServerStop => {
                    runner.is_some_and(|runner| runner.debug_server_start_v2)
                }
                RunIntent::StandaloneStart
                | RunIntent::StandaloneStatus
                | RunIntent::StandaloneStop
                | RunIntent::StandaloneRestart => {
                    runner.is_some_and(|runner| runner.managed_standalone)
                }
                RunIntent::SourceFetch | RunIntent::SourceFetchAccept => {
                    runner.is_some_and(|runner| runner.read_only_snapshots)
                }
                RunIntent::Yaxunit => {
                    runner.is_some_and(|runner| runner.version == YAXUNIT_RUNNER_VERSION)
                }
                RunIntent::CfImport
                | RunIntent::ConfigurationApply
                | RunIntent::ConfigurationReset => false,
                _ => true,
            },
        }
    })
    .collect()
}

fn result_envelope_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "properties": {
            "ok": {"type": "boolean"},
            "at": logical_address(),
            "summary": {"type": "string"},
            "data": {},
            "changed": {"type": "array", "minItems": 1, "items": {}},
            "warnings": {"type": "array", "minItems": 1, "items": {}},
            "diagnostics": {"type": "array", "minItems": 1, "items": {}},
            "artifacts": {"type": "array", "minItems": 1, "items": {}},
            "next": {"type": "array", "minItems": 1, "items": {}},
            "rev": {"type": "string"},
            "cursor": cursor("Opaque continuation cursor issued by this result stream."),
            "page": {"type": "object", "additionalProperties": false,
                "properties": {
                    "stoppedBy": {"type": "string", "enum": ["limit", "bytes", "deadline", "complete"]},
                    "startByte": {"type": "integer", "minimum": 0},
                    "endByte": {"type": "integer", "minimum": 0},
                    "totalBytes": {"type": "integer", "minimum": 0},
                    "fragmentsReturned": {"type": "integer", "minimum": 0}
                },
                "required": ["stoppedBy"]},
        },
        "required": ["ok", "summary"],
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn diff_limits_follow_read_pages_on_both_branches() {
        let schema = super::schema_for_plan_diff();
        assert_eq!(schema["then"]["properties"]["limit"]["maximum"], 50);
        // Form clients may copy defaults without selecting a branch.
        // The runtime default stays 20; its schema annotation is omitted.
        assert!(schema["then"]["properties"]["limit"]
            .get("default")
            .is_none());
        let compare = crate::application::v13::diff::MAX_DIFF_LIMIT;
        assert_eq!(schema["properties"]["limit"]["maximum"], compare);
        assert_eq!(schema["else"]["properties"]["limit"]["maximum"], compare);
    }

    #[test]
    fn target_upload_does_not_advertise_an_implicit_database_apply() {
        let catalog =
            super::catalog_for(crate::application::tool_contracts::SurfaceRelease::V13).unwrap();
        let upload = catalog
            .run_dictionary
            .iter()
            .find(|op| op.name() == "upload")
            .unwrap();
        assert!(!upload.implemented);
        assert!(upload.description().contains("without applying"));
        assert!(upload
            .support_reason()
            .unwrap()
            .contains("https://github.com/IngvarConsulting/unica/issues/1246"));
    }
    /// rule: INV.WIRE.RUN-NAMES-ARE-LAYER-AND-DIRECTION
    #[test]
    fn runner_one_vocabulary_replaces_the_previous_public_dictionary() {
        let catalog =
            super::catalog_for(crate::application::tool_contracts::SurfaceRelease::V13).unwrap();
        let names = catalog
            .run_dictionary
            .iter()
            .map(|op| op.name())
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(
            names,
            [
                "extension.check",
                "infobase.check",
                "test.yaxunit",
                "infobase.create",
                "push",
                "pull",
                "source.reexport",
                "fetch",
                "fetch.drop",
                "fetch.accept",
                "make",
                "download",
                "upload",
                "infobase.dump",
                "infobase.restore",
                "launch",
                "web.publish",
                "debug-server.start",
                "debug-server.stop",
                "standalone.start",
                "standalone.status",
                "standalone.stop",
                "standalone.restart",
                "extensions.list",
                "extensions.set",
                "apply",
                "reset"
            ]
            .into_iter()
            .collect()
        );
        for name in [
            "push",
            "pull",
            "apply",
            "reset",
            "infobase.create",
            "upload",
        ] {
            let op = catalog
                .run_dictionary
                .iter()
                .find(|op| op.name() == name)
                .unwrap();
            assert!(
                op.support_reason().is_some(),
                "{name} must not claim full 1.0 semantics with the pinned runner"
            );
            assert_eq!(
                op.implemented,
                !["upload", "apply", "reset"].contains(&name),
                "{name}: only the proven pinned-runner subset is executable"
            );
        }
    }

    use super::{catalog_for, FindProjection, RunIntent, SearchProjection};
    use crate::application::tool_contracts::SurfaceRelease;
    use serde_json::{json, Value};

    fn contract<'a>(
        catalog: &'a [super::V13ToolContract],
        name: &str,
    ) -> &'a super::V13ToolContract {
        catalog
            .iter()
            .find(|contract| contract.name == name)
            .unwrap_or_else(|| panic!("missing v0.13 contract unica.{name}"))
    }

    fn assert_schema(
        catalog: &[super::V13ToolContract],
        name: &str,
        required: Value,
        properties: &[&str],
    ) {
        let schema = &contract(catalog, name).input_schema;
        assert_eq!(
            schema["type"], "object",
            "unica.{name} must accept an object"
        );
        assert_eq!(
            schema["additionalProperties"], false,
            "unica.{name} must reject unknown top-level arguments"
        );
        assert_eq!(
            schema["required"], required,
            "unica.{name} required arguments drifted"
        );
        assert_eq!(
            schema["properties"]
                .as_object()
                .expect("input properties must be an object")
                .keys()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            properties,
            "unica.{name} argument set drifted"
        );
        // Физический путь на поверхности живёт ровно в одном инструменте.
        // Аварийный мост затем и заведён, чтобы путь не просачивался в
        // частые ответы: приглашение прочитать файл напрямую подрывает
        // адресное пространство, ради которого весь слой и существует.
        let forbidden: &[&str] = if name == "resolve" {
            &["jobId", "provider", "providerId"]
        } else {
            &["jobId", "path", "paths", "provider", "providerId"]
        };
        for forbidden in forbidden {
            assert!(
                schema["properties"].get(forbidden).is_none(),
                "unica.{name} must not expose `{forbidden}`"
            );
        }
    }

    fn input_field<'a>(
        catalog: &'a [super::V13ToolContract],
        tool: &str,
        field: &str,
    ) -> &'a Value {
        &contract(catalog, tool).input_schema["properties"][field]
    }

    fn assert_field_type(
        catalog: &[super::V13ToolContract],
        tool: &str,
        field: &str,
        expected: &str,
    ) {
        assert_eq!(
            input_field(catalog, tool, field)["type"],
            expected,
            "unica.{tool}.{field} type drifted"
        );
    }

    fn assert_data_object(value: &Value, location: &str) {
        assert_eq!(
            value["type"], "object",
            "{location} must remain an unconstrained shallow data object"
        );
        assert!(
            value.get("properties").is_none(),
            "{location} must remain shallow"
        );
    }

    /// Роль объявлена закрытым набором и **без умолчания**: отсутствие роли
    /// означает буквальный поиск, без провайдера индекса и без его цены.
    #[test]
    fn extension_operations_are_previewed_tasks_with_closed_arguments() {
        let catalog = catalog_for(crate::application::tool_contracts::SurfaceRelease::V13).unwrap();
        for name in ["extensions.list", "extensions.set"] {
            let op = catalog
                .run_dictionary
                .iter()
                .find(|op| op.name() == name)
                .expect("extension operation in dictionary");
            assert!(op.implemented);
            assert_eq!(op.execution(), "previewApply");
            assert_eq!(op.args_schema().unwrap()["additionalProperties"], false);
        }
    }

    /// rule: INV.RUNTIME.RUNNER-ONE-CAPABILITIES
    #[test]
    fn debug_server_start_v2_accepts_only_the_session_owner() {
        let catalog = catalog_for(SurfaceRelease::V13).unwrap();
        let op = catalog
            .run_dictionary
            .iter()
            .find(|op| op.intent == RunIntent::DebugServerStart)
            .unwrap();
        assert_eq!(op.execution(), "terminal");
        assert_eq!(op.effects(), &["debugServerSession"]);
        let schema = op.args_schema().unwrap();
        let validator = jsonschema::validator_for(&schema).unwrap();
        for owner in [1, u32::MAX] {
            assert!(validator.is_valid(&json!({"ownerPid": owner})));
        }
        for args in [
            json!({}),
            json!({"ownerPid": 0}),
            json!({"ownerPid": u64::from(u32::MAX) + 1}),
            json!({"ownerPid": "1"}),
            json!({"ownerPid": 1, "mode": "client"}),
            json!({"ownerPid": 1, "debugServerUrl": "http://localhost:1550"}),
            json!({"ownerPid": 1, "port": 1550}),
        ] {
            assert!(!validator.is_valid(&args), "{args}");
        }
    }

    /// rule: INV.WIRE.SEARCH-PROVIDER-ROLES
    #[test]
    fn search_publishes_two_provider_roles_and_stays_literal_without_one() {
        let catalog = catalog_for(SurfaceRelease::V13).expect("canonical catalog");
        let role = input_field(&catalog.tools, "search", "role");
        assert_eq!(role["type"], "string");
        assert_eq!(role["enum"], serde_json::json!(["symbol", "semantic"]));
        assert!(
            role.get("default").is_none(),
            "у роли не должно быть умолчания: {role}"
        );
    }

    /// rule: INV.WIRE.SEARCH-CORPUS
    #[test]
    fn search_publishes_three_corpora_and_requires_the_matching_input() {
        let catalog = catalog_for(SurfaceRelease::V13).expect("canonical catalog");
        let corpus = input_field(&catalog.tools, "search", "corpus");
        assert_eq!(corpus["type"], "string");
        assert_eq!(
            corpus["enum"],
            serde_json::json!(["text", "names", "references"])
        );
        let schema = &contract(&catalog.tools, "search").input_schema;
        assert_eq!(schema["then"]["required"], json!(["at"]));
        assert_eq!(schema["else"]["required"], json!(["query"]));
    }

    /// rule: INV.SURFACE.CHECK-INFERS-VALIDATORS
    /// rule: INV.WIRE.RESOLVE-EXACT-BRIDGE
    /// rule: INV.WIRE.SURFACE-RELEASE-ROUTING
    /// rule: INV.WIRE.V13-CAN-DICTIONARY
    #[test]
    fn v13_catalog_locks_the_eight_domain_contracts_without_publishing_them() {
        let catalog =
            catalog_for(SurfaceRelease::V13).expect("v0.13 catalog must be test-loadable");

        assert_eq!(
            catalog
                .tools
                .iter()
                .map(|contract| contract.name)
                .collect::<Vec<_>>(),
            [
                "view",
                "apply",
                "resolve",
                "search",
                "check",
                "diff",
                "run",
                "docs",
                "dependencies.install"
            ]
        );
        assert_eq!(
            SurfaceRelease::from_package_version(),
            SurfaceRelease::V13,
            "the package-selected release must expose the canonical v0.13 surface"
        );
        assert!(catalog_for(SurfaceRelease::V12).is_none());

        assert_schema(
            &catalog.tools,
            "view",
            json!([]),
            &["at", "limit", "cursor", "offset", "from"],
        );
        assert_schema(
            &catalog.tools,
            "apply",
            json!([]),
            &["at", "ops", "executionToken"],
        );
        assert_schema(
            &catalog.tools,
            "resolve",
            json!([]),
            &["at", "path", "paths"],
        );
        assert_schema(
            &catalog.tools,
            "search",
            json!([]),
            &[
                "query",
                "at",
                "match",
                "corpus",
                "kind",
                "role",
                "scope",
                "regex",
                "ignoreCase",
                "limit",
                "cursor",
            ],
        );
        assert_schema(
            &catalog.tools,
            "check",
            json!([]),
            &["at", "limit", "cursor"],
        );
        let check = catalog
            .tools
            .iter()
            .find(|tool| tool.name == "check")
            .unwrap();
        assert_eq!(check.input_schema["properties"]["limit"]["maximum"], 50);
        for (field, kind) in [("at", "string"), ("limit", "integer"), ("cursor", "string")] {
            assert_eq!(check.input_schema["properties"][field]["type"], kind);
        }
        // Both the comparison and the saved-plan alternative continue.
        assert_schema(
            &catalog.tools,
            "diff",
            json!([]),
            &["left", "right", "limit", "cursor", "executionToken"],
        );
        assert_schema(
            &catalog.tools,
            "run",
            json!([]),
            &["op", "infobase", "args", "dryRun"],
        );
        assert_schema(
            &catalog.tools,
            "docs",
            json!(["query"]),
            &["query", "source", "limit", "cursor"],
        );

        for (tool, field) in [
            ("view", "at"),
            ("apply", "at"),
            ("apply", "executionToken"),
            ("resolve", "at"),
            ("resolve", "path"),
            ("search", "query"),
            ("search", "scope"),
            ("diff", "left"),
            ("diff", "right"),
            ("run", "op"),
            ("docs", "query"),
            ("docs", "source"),
            ("docs", "cursor"),
        ] {
            assert_field_type(&catalog.tools, tool, field, "string");
        }
        let paths = input_field(&catalog.tools, "resolve", "paths");
        assert_eq!(paths["type"], "array");
        assert_eq!(paths["minItems"], 1);
        assert_eq!(paths["items"], json!({"type": "string"}));
        for (tool, field) in [("apply", "ops"), ("run", "args")] {
            assert_field_type(
                &catalog.tools,
                tool,
                field,
                if field == "ops" { "array" } else { "object" },
            );
        }
        for (tool, field) in [("view", "limit"), ("search", "limit"), ("diff", "limit")] {
            let limit = input_field(&catalog.tools, tool, field);
            assert_eq!(limit["type"], "integer");
            assert_eq!(limit["minimum"], 1);
        }
        // A form client sends a schema default, and view or check refuse limit
        // without at: their limit keeps its default in prose only.
        for tool in ["view", "check"] {
            let limit = input_field(&catalog.tools, tool, "limit");
            assert!(
                limit.get("default").is_none(),
                "unica.{tool}.limit must not publish a default: {limit}"
            );
        }
        assert_eq!(input_field(&catalog.tools, "view", "limit")["maximum"], 50);
        assert_eq!(
            input_field(&catalog.tools, "diff", "limit")["maximum"],
            crate::application::v13::diff::MAX_DIFF_LIMIT
        );
        assert_eq!(input_field(&catalog.tools, "docs", "limit")["default"], 20);
        assert_eq!(input_field(&catalog.tools, "docs", "limit")["maximum"], 50);
        assert!(input_field(&catalog.tools, "search", "limit")
            .get("default")
            .is_none());
        assert_eq!(
            input_field(&catalog.tools, "search", "limit")["maximum"],
            50
        );
        assert_field_type(&catalog.tools, "view", "cursor", "string");
        assert_data_object(input_field(&catalog.tools, "run", "args"), "unica.run.args");
        assert_eq!(
            input_field(&catalog.tools, "run", "dryRun")["type"],
            "boolean"
        );
        assert_eq!(
            input_field(&catalog.tools, "search", "regex")["type"],
            "boolean"
        );
        assert!(input_field(&catalog.tools, "search", "regex")
            .get("default")
            .is_none());

        let apply = contract(&catalog.tools, "apply");
        assert_eq!(apply.input_schema["properties"]["ops"]["type"], "array");
        assert_eq!(apply.input_schema["properties"]["ops"]["minItems"], 1);
        assert_eq!(apply.input_schema["else"]["required"], json!(["at", "ops"]));
        assert_eq!(
            apply.input_schema["then"]["required"],
            json!(["executionToken"])
        );
        assert_eq!(
            apply.input_schema["properties"]["ops"]["items"]["type"],
            "object"
        );
        assert_eq!(
            apply.input_schema["properties"]["ops"]["items"]["additionalProperties"],
            false
        );
        assert_eq!(
            apply.input_schema["properties"]["ops"]["items"]["required"],
            json!(["op"])
        );
        assert_eq!(
            apply.input_schema["properties"]["ops"]["items"]["properties"]["op"]["type"],
            "string"
        );
        assert_data_object(
            &apply.input_schema["properties"]["ops"]["items"]["properties"]["args"],
            "unica.apply.ops[].args",
        );
        for keyword in ["enum", "oneOf", "anyOf", "allOf"] {
            assert!(
                apply.input_schema["properties"]["ops"]["items"]["properties"]["op"]
                    .get(keyword)
                    .is_none(),
                "unica.apply.ops[].op must not publish a deep operation union"
            );
            assert!(
                apply.input_schema["properties"]["ops"]["items"]
                    .get(keyword)
                    .is_none(),
                "unica.apply.ops[] must not publish a deep operation union"
            );
        }
        assert_eq!(
            contract(&catalog.tools, "run").input_schema["properties"]["args"]["type"],
            "object"
        );
        assert!(
            contract(&catalog.tools, "run").input_schema["properties"]["op"]
                .get("enum")
                .is_none()
        );

        assert_eq!(
            catalog.semantics.find_projection,
            FindProjection::AddressCandidates
        );
        assert_eq!(
            catalog.semantics.search_projection,
            SearchProjection::ContentOrSymbolMatches
        );
        assert!(catalog.semantics.check_reads_persisted_state);
        assert!(catalog.semantics.apply_dry_run_uses_validator_registry);
        assert!(catalog.semantics.diff_is_read_only);
        assert!(catalog.semantics.diff_cursor_keeps_the_saved_comparison);
        assert!(catalog.semantics.diff_rejects_incomparable_node_kinds);
        assert!(
            catalog
                .semantics
                .docs_filters_source_kinds_not_provider_identities
        );
        assert!(catalog.semantics.apply_operations_come_from_node_can_data);
        assert!(catalog.semantics.run_dictionary_is_data_not_command_lines);
        assert!(catalog.semantics.empty_optional_result_slots_are_omitted);
        assert!(catalog.semantics.search_scope_is_logical_subtree_address);
        assert_eq!(
            input_field(&catalog.tools, "search", "scope")["description"],
            "logical subtree address"
        );

        assert_eq!(
            catalog
                .run_dictionary
                .iter()
                .map(|operation| operation.intent)
                .collect::<Vec<_>>(),
            [
                RunIntent::ExtensionCheck,
                RunIntent::InfobaseCheck,
                RunIntent::Yaxunit,
                RunIntent::InfobaseCreate,
                RunIntent::SourceImport,
                RunIntent::SourceExport,
                RunIntent::SourceReexport,
                RunIntent::SourceFetch,
                RunIntent::SourceFetchDrop,
                RunIntent::SourceFetchAccept,
                RunIntent::ArtifactBuild,
                RunIntent::CfExport,
                RunIntent::CfImport,
                RunIntent::InfobaseExport,
                RunIntent::InfobaseImport,
                RunIntent::ClientRun,
                RunIntent::WebPublish,
                RunIntent::DebugServerStart,
                RunIntent::DebugServerStop,
                RunIntent::StandaloneStart,
                RunIntent::StandaloneStatus,
                RunIntent::StandaloneStop,
                RunIntent::StandaloneRestart,
                RunIntent::ExtensionList,
                RunIntent::ExtensionActivate,
                RunIntent::ConfigurationApply,
                RunIntent::ConfigurationReset,
            ]
        );
        assert!(catalog
            .run_dictionary
            .iter()
            .all(|operation| operation.name() != "tools-download"));
        let client_run = catalog
            .run_dictionary
            .iter()
            .find(|operation| operation.intent == RunIntent::ClientRun)
            .expect("launch belongs to the v0.13 dictionary");
        assert!(client_run.terminal);
        assert!(client_run.rejects_sessions);
        assert_eq!(
            catalog
                .run_dictionary
                .iter()
                .filter(|operation| operation.implemented)
                .map(|operation| operation.name())
                .collect::<Vec<_>>(),
            [
                "extension.check",
                "infobase.check",
                "test.yaxunit",
                "infobase.create",
                "push",
                "pull",
                "source.reexport",
                "fetch",
                "fetch.drop",
                "fetch.accept",
                "make",
                "download",
                "infobase.dump",
                "infobase.restore",
                "launch",
                "web.publish",
                "debug-server.start",
                "debug-server.stop",
                "extensions.list",
                "extensions.set",
            ],
            "only supported native and runner operations are executable"
        );

        let output = &catalog.result_envelope_schema;
        assert_eq!(output["type"], "object");
        assert_eq!(output["additionalProperties"], false);
        assert_eq!(output["required"], json!(["ok", "summary"]));
        for field in ["startByte", "endByte", "totalBytes", "fragmentsReturned"] {
            assert_eq!(
                output["properties"]["page"]["properties"][field]["type"],
                "integer"
            );
            assert_eq!(
                output["properties"]["page"]["properties"][field]["minimum"],
                0
            );
        }
        assert_eq!(
            output["properties"]
                .as_object()
                .expect("result properties must be an object")
                .keys()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            [
                "ok",
                "at",
                "summary",
                "data",
                "changed",
                "warnings",
                "diagnostics",
                "artifacts",
                "next",
                "rev",
                "cursor",
                "page"
            ]
        );
        for forbidden in ["set", "sourceState", "fileExists", "job", "work"] {
            assert!(output["properties"].get(forbidden).is_none());
        }
        for slot in ["changed", "warnings", "diagnostics", "artifacts", "next"] {
            assert_eq!(output["properties"][slot]["type"], "array");
            assert_eq!(
                output["properties"][slot]["minItems"], 1,
                "empty `{slot}` must be omitted rather than serialized"
            );
        }
    }

    /// rule: INV.SURFACE.ARGUMENTS-DESCRIBED
    #[test]
    fn canonical_arguments_are_described_within_wire_budget() {
        fn assert_described(location: &str, schema: &Value) {
            let Some(properties) = schema.get("properties").and_then(Value::as_object) else {
                return;
            };
            for (name, property) in properties {
                let field = format!("{location}.{name}");
                let description = property
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                assert!(
                    !description.trim().is_empty(),
                    "published argument `{field}` has no model-facing description"
                );
                assert_described(&field, property);
                if let Some(items) = property.get("items") {
                    assert_described(&format!("{field}[]"), items);
                }
            }
        }

        let catalog = catalog_for(SurfaceRelease::V13).expect("canonical catalog");
        for tool in &catalog.tools {
            assert_described(&format!("unica.{}", tool.name), &tool.input_schema);
        }
        for operation in &catalog.run_dictionary {
            if operation.support_reason().is_some() {
                assert_described(
                    &format!("unica.run.{}", operation.name()),
                    &operation.args_schema().expect("limited operation schema"),
                );
            }
        }
    }

    #[test]
    // Имя удерживает счёт, которого больше нет: две операции сняты решением
    // DEC.2026-09-09.PROJECT-CONFIG-IS-HANDWRITTEN, третья —
    // DEC.2026-09-15.SOURCE-CONVERT-LEAVES-THE-DICTIONARY. Переименовать нельзя —
    // на это имя ссылаются принятые записи реестра как на доказательство, а
    // переименование там читается как правка обещания. Счёт в имени проверки
    // устаревает так же, как счёт в прозе правила.
    fn v13_run_dictionary_has_twelve_directional_runtime_intents() {
        let catalog =
            catalog_for(SurfaceRelease::V13).expect("v0.13 catalog must be test-loadable");
        let names = catalog
            .run_dictionary
            .iter()
            .map(|operation| operation.name())
            .collect::<Vec<_>>();

        assert_eq!(
            names,
            [
                "extension.check",
                "infobase.check",
                "test.yaxunit",
                "infobase.create",
                "push",
                "pull",
                "source.reexport",
                "fetch",
                "fetch.drop",
                "fetch.accept",
                "make",
                "download",
                "upload",
                "infobase.dump",
                "infobase.restore",
                "launch",
                "web.publish",
                "debug-server.start",
                "debug-server.stop",
                "standalone.start",
                "standalone.status",
                "standalone.stop",
                "standalone.restart",
                "extensions.list",
                "extensions.set",
                "apply",
                "reset",
            ],
            "словарь `run` различает проверку внешнего расширения, сборку исходников, перенос конфигурации и перенос базы целиком"
        );
        for ambiguous_or_deferred in [
            "source.attach",
            "artifact.make",
            "artifact.load",
            "syntax.check",
            "test.run",
            "extension.sync",
            "query.execute",
        ] {
            assert!(
                !names.contains(&ambiguous_or_deferred),
                "v0.13 must not publish `{ambiguous_or_deferred}`: {names:?}"
            );
        }
        assert_eq!(
            catalog
                .run_dictionary
                .iter()
                .filter(|operation| operation.implemented)
                .map(|operation| operation.name())
                .collect::<Vec<_>>(),
            [
                "extension.check",
                "infobase.check",
                "test.yaxunit",
                "infobase.create",
                "push",
                "pull",
                "source.reexport",
                "fetch",
                "fetch.drop",
                "fetch.accept",
                "make",
                "download",
                "infobase.dump",
                "infobase.restore",
                "launch",
                "web.publish",
                "debug-server.start",
                "debug-server.stop",
                "extensions.list",
                "extensions.set",
            ],
            "only supported native and runner operations are executable"
        );
    }

    #[test]
    fn v13_artifact_build_is_implemented_for_cf_and_cfe_inside_the_workspace() {
        let catalog =
            catalog_for(SurfaceRelease::V13).expect("v0.13 catalog must be test-loadable");
        let build = catalog
            .run_dictionary
            .iter()
            .find(|operation| operation.intent == RunIntent::ArtifactBuild)
            .expect("make belongs to the v0.13 dictionary");
        assert!(build.implemented);
        assert_eq!(build.execution(), "previewApply");
        assert_eq!(build.effects(), &["workspaceFiles"]);
        let schema = build.args_schema().expect("make publishes its args");
        assert_eq!(schema["additionalProperties"], false);
        assert_eq!(schema["required"], json!(["output"]));
        assert!(
            catalog
                .run_dictionary
                .iter()
                .filter(|operation| operation.implemented)
                .count()
                == 20,
            "the implemented dictionary includes all snapshot and runtime operations"
        );
    }

    /// rule: INV.RUNTIME.FETCH-LEAVES-THE-WORKING-COPY
    #[test]
    fn v13_fetch_takes_a_set_and_an_extension_and_reads_the_infobase_into_the_workspace() {
        let catalog = catalog_for(SurfaceRelease::V13).unwrap();
        let op = catalog
            .run_dictionary
            .iter()
            .find(|op| op.name() == "fetch")
            .unwrap();
        assert!(op.implemented);
        assert_eq!(op.execution(), "previewApply");
        assert_eq!(op.effects(), &["infobaseRead", "workspaceFiles"]);
        let schema = op.args_schema().unwrap();
        assert_eq!(schema["additionalProperties"], false);
        assert!(schema.get("required").is_none());
        assert_eq!(
            schema["properties"]
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect::<std::collections::BTreeSet<_>>(),
            ["extension", "sourceSet"].into_iter().collect()
        );
        assert!(op.support_reason().unwrap().contains("generation is null"));
    }

    #[test]
    fn v13_source_export_is_implemented_with_a_closed_mode_set_and_extension() {
        let catalog = catalog_for(SurfaceRelease::V13).unwrap();
        let op = catalog
            .run_dictionary
            .iter()
            .find(|op| op.name() == "pull")
            .unwrap();
        assert!(op.implemented);
        assert!(op.support_reason().unwrap().contains("keeps no copy"));
        assert!(op.args_schema().unwrap().get("required").is_none());
        assert_eq!(
            op.args_schema().unwrap()["properties"]["force"]["type"],
            "boolean"
        );
        assert_eq!(op.args_schema().unwrap()["additionalProperties"], false);
        assert!(op.args_schema().unwrap()["properties"]
            .get("mode")
            .is_none());
    }

    #[test]
    fn v13_source_import_is_implemented_with_closed_source_set_and_full_rebuild() {
        let catalog = catalog_for(SurfaceRelease::V13).unwrap();
        let op = catalog
            .run_dictionary
            .iter()
            .find(|op| op.name() == "push")
            .unwrap();
        assert!(op.implemented);
        assert!(op.args_schema().unwrap()["properties"]
            .get("delete")
            .is_some());
        assert!(op.args_schema().unwrap()["properties"]
            .get("fullRebuild")
            .is_none());
    }

    #[test]
    fn v13_infobase_create_publishes_mutually_exclusive_initial_contents() {
        let catalog =
            catalog_for(SurfaceRelease::V13).expect("v0.13 catalog must be test-loadable");
        let create = catalog
            .run_dictionary
            .iter()
            .find(|operation| operation.intent == RunIntent::InfobaseCreate)
            .expect("infobase.create belongs to the v0.13 dictionary");
        assert!(create.implemented);
        assert_eq!(create.execution(), "previewApply");
        assert_eq!(create.effects(), &["infobase"]);
        let schema = create
            .args_schema()
            .expect("infobase.create publishes its args");
        assert_eq!(schema["additionalProperties"], false);
        assert_eq!(schema["properties"]["empty"]["const"], true);
        assert_eq!(schema["properties"]["input"]["type"], "string");
        assert_eq!(schema["not"]["required"], json!(["empty", "input"]));
        assert_eq!(
            schema["required"],
            json!([]),
            "the original source-based call takes an empty argument object"
        );
    }

    #[test]
    fn v13_cf_import_is_unavailable_and_keeps_a_closed_input_and_extension() {
        let catalog =
            catalog_for(SurfaceRelease::V13).expect("v0.13 catalog must be test-loadable");
        let import = catalog
            .run_dictionary
            .iter()
            .find(|operation| operation.intent == RunIntent::CfImport)
            .expect("upload belongs to the v0.13 dictionary");
        assert!(
            !import.implemented,
            "the pinned runner adapter cannot upload without applying (#1246)"
        );
        assert_eq!(import.execution(), "previewApply");
        assert_eq!(import.effects(), &["infobase"]);
        let schema = import.args_schema().expect("upload publishes its args");
        assert_eq!(schema["additionalProperties"], false);
        assert_eq!(schema["required"], json!(["input"]));
        assert_eq!(
            schema["properties"]
                .as_object()
                .map(|properties| properties.keys().cloned().collect::<Vec<_>>()),
            Some(vec!["input".to_string(), "extension".to_string()]),
            "режим один — load; merge с внешним файлом настроек за словарём"
        );
    }

    #[test]
    fn v13_run_names_read_as_layer_and_direction() {
        runner_one_vocabulary_replaces_the_previous_public_dictionary();
        let catalog = catalog_for(SurfaceRelease::V13).unwrap();
        for old in [
            "source.import",
            "source.export",
            "cf.import",
            "cf.export",
            "artifact.build",
            "client.run",
            "extension.list",
            "extension.info",
            "extension.create",
            "extension.delete",
            "extension.activate",
        ] {
            assert!(catalog.run_dictionary.iter().all(|op| op.name() != old));
        }
    }

    /// rule: INV.WIRE.RUN-NAMES-ARE-LAYER-AND-DIRECTION
    #[test]
    fn v13_run_dictionary_names_no_operation_that_needs_edt() {
        // Unica читает и пишет выгрузку Designer; операция, которой нужен EDT
        // или его CLI, в словаре была бы адресом в тупик
        // (DEC.2026-09-15.SOURCE-CONVERT-LEAVES-THE-DICTIONARY).
        let catalog =
            catalog_for(SurfaceRelease::V13).expect("v0.13 catalog must be test-loadable");
        for operation in &catalog.run_dictionary {
            assert!(
                !operation.name().contains("convert"),
                "{} converts between formats, and Unica supports one",
                operation.name()
            );
            let description = operation.description().to_ascii_lowercase();
            assert!(
                !description.contains("edt") && !description.contains("source format"),
                "{} promises a format Unica does not read: {description}",
                operation.name()
            );
        }
        assert!(catalog
            .run_dictionary
            .iter()
            .all(|operation| operation.name() != "source.convert"));
    }

    /// rule: INV.WIRE.RUN-NAMES-ARE-LAYER-AND-DIRECTION
    #[test]
    fn run_schema_accepts_direct_execution_and_rejects_revision_arguments() {
        let catalog =
            catalog_for(SurfaceRelease::V13).expect("v0.13 catalog must be test-loadable");
        let contract = catalog
            .tools
            .iter()
            .find(|tool| tool.name == "run")
            .unwrap();
        let validator = jsonschema::validator_for(&contract.input_schema).unwrap();
        for dry_run in [true, false] {
            let mut arguments = json!({"op":"infobase.create", "args":{}, "dryRun":dry_run});
            assert!(validator.is_valid(&arguments));
            arguments["ifRev"] = json!("old-preview");
            assert!(!validator.is_valid(&arguments));
        }
        assert!(!validator.is_valid(&json!({"op":"infobase.create", "args":{}, "dryRun":"false"})));
    }

    /// rule: INV.WIRE.RUN-NAMES-ARE-LAYER-AND-DIRECTION
    #[test]
    fn v13_run_dictionary_has_twelve_operations_without_query_execution() {
        // The no-query guarantee remains independently active while the
        // directional-intents test above owns the exact operation names.
        v13_run_dictionary_has_twelve_directional_runtime_intents();
    }

    /// rule: INV.WIRE.SOURCE-IMPORT-APPLIES-THE-PREVIEWED-MODES
    /// rule: INV.WIRE.TERMINAL-RUN-HAS-NO-FENCE
    #[test]
    fn linked_schemas_constrain_main_and_thin_without_widening_ordinary_calls() {
        let catalog = catalog_for(SurfaceRelease::V13).unwrap();
        for linked_launch in [false, true] {
            let contract = super::RunnerContract {
                linked_launch,
                ..super::PINNED_RUNNER
            };
            let schema = |name: &str| {
                catalog
                    .run_dictionary
                    .iter()
                    .find(|op| op.name() == name)
                    .unwrap()
                    .args_schema_for(&contract)
                    .unwrap()
            };
            let push = jsonschema::validator_for(&schema("push")).unwrap();
            let launch = jsonschema::validator_for(&schema("launch")).unwrap();
            assert_eq!(
                push.is_valid(&json!({"sourceSet":"main","prepareLaunch":true})),
                linked_launch
            );
            assert_eq!(launch.is_valid(&json!({"clientMode":"thin","afterPush":"u_123","debugUrl":"http://127.0.0.1:4567"})),linked_launch);
            assert!(push.is_valid(&json!({"sourceSet":"other","full":true})));
            assert!(launch.is_valid(&json!({"clientMode":"designer"})));
            for invalid in [
                json!({"prepareLaunch":true}),
                json!({"prepareLaunch":true,"sourceSet":"ext"}),
                json!({"prepareLaunch":true,"sourceSet":"main","force":true}),
                json!({"delete":"test","prepareLaunch":false}),
            ] {
                assert!(!push.is_valid(&invalid));
            }
            for invalid in [
                json!({"clientMode":"thin","afterPush":" "}),
                json!({"clientMode":"web","afterPush":"u_123"}),
                json!({"clientMode":"thin","afterPush":"x","raw":true}),
            ] {
                assert!(!launch.is_valid(&invalid));
            }
        }
    }

    /// rule: INV.WIRE.TERMINAL-RUN-HAS-NO-FENCE
    #[test]
    fn interactive_login_is_discoverable_only_for_the_supported_thin_client() {
        for supported in [false, true] {
            let schema = super::client_run_args_schema(supported);
            let validate = jsonschema::validator_for(&schema).unwrap();
            assert_eq!(
                schema["properties"].get("interactiveLogin").is_some(),
                supported
            );
            assert!(validate.is_valid(&json!({"clientMode":"thin"})));
            for value in [false, true] {
                let args = json!({"clientMode":"thin","debugUrl":"http://127.0.0.1:1561","interactiveLogin":value});
                assert_eq!(validate.is_valid(&args), !value || supported, "{args}");
            }
            for mode in ["designer", "thick", "ordinary", "web"] {
                assert!(!validate.is_valid(&json!({"clientMode":mode,"interactiveLogin":true})));
            }
            for arguments in [
                json!({"clientMode":"thin","interactiveLogin":"true"}),
                json!({"clientMode":"thin","interactiveLogin\n":false}),
                json!({"clientMode":"thin","interactiveLogin":true,"applicationParameter":"","waitForExit":true,"waitTimeoutMs":2000}),
                json!({"clientMode":"thin","interactiveLogin":true,"waitTimeoutMs":2000}),
            ] {
                assert!(!validate.is_valid(&arguments), "{arguments}");
            }
        }
    }

    /// rule: INV.WIRE.TERMINAL-RUN-HAS-NO-FENCE
    #[test]
    fn v13_client_run_is_implemented_as_a_terminal_operation_with_closed_arguments() {
        let catalog = catalog_for(SurfaceRelease::V13).expect("canonical catalog exists");
        let client_run = catalog
            .run_dictionary
            .iter()
            .find(|operation| operation.intent == RunIntent::ClientRun)
            .expect("launch belongs to the dictionary");
        assert!(client_run.implemented);
        assert_eq!(client_run.execution(), "terminal");
        assert_eq!(client_run.effects(), ["clientSession"]);
        let schema = client_run
            .args_schema()
            .expect("implemented operations publish argsSchema");
        assert_eq!(schema["additionalProperties"], false);
        assert_eq!(schema["required"], json!(["clientMode"]));
        let mut expected_args = [
            "applicationParameter",
            "clientMode",
            "debugUrl",
            "execute",
            "waitForExit",
            "waitTimeoutMs",
            "webDebugUrl",
        ]
        .into_iter()
        .collect::<std::collections::BTreeSet<_>>();
        if super::PINNED_RUNNER.interactive_login {
            expected_args.insert("interactiveLogin");
        }
        assert_eq!(
            schema["properties"]
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect::<std::collections::BTreeSet<_>>(),
            expected_args
        );
        assert_eq!(
            schema["properties"]["clientMode"]["enum"],
            json!(["designer", "thin", "thick", "ordinary", "web"])
        );
        let validator = jsonschema::validator_for(&schema).expect("valid launch args schema");
        for url in [
            "http://127.0.0.1:1",
            "http://127.0.0.1:65535",
            "http://dbgs.example.test:80",
            "http://192.0.2.5:1561",
            "http://[2001:db8::1]:1561",
        ] {
            assert!(validator.is_valid(&json!({"clientMode": "thin", "debugUrl": url})));
        }
        for url in [
            "http://127.0.0.1:65536",
            "http://127.0.0.1:1\n",
            "http://dbgs.example.test",
            "http://dbgs.example.test:1/path",
            "http://dbgs.example.test:1#fragment",
            "http://user@dbgs.example.test:1",
        ] {
            assert!(
                !validator.is_valid(&json!({"clientMode": "thin", "debugUrl": url})),
                "{url:?}"
            );
        }
        for mode in ["designer", "thin", "thick", "ordinary", "web"] {
            assert!(validator.is_valid(&json!({"clientMode": mode})));
        }
        for mode in ["thin", "thick", "ordinary"] {
            for value in ["", "Обновить базу \"точно\"", "--execute=ignored"] {
                assert!(validator.is_valid(&json!({
                    "clientMode": mode, "applicationParameter": value
                })));
            }
        }
        for arguments in [
            json!({"clientMode":"web","execute":"x.epf"}),
            json!({"clientMode":"web","debugUrl":"http://127.0.0.1:1561"}),
            json!({"clientMode":"thin","webDebugUrl":"http://host:1561"}),
            json!({"clientMode":"web","applicationParameter":""}),
            json!({"clientMode": "designer", "applicationParameter": ""}),
            json!({"clientMode": "designer", "applicationParameter": "update"}),
            json!({"clientMode": "thin", "applicationParameter": null}),
            json!({"clientMode": "thin", "applicationParameter": 42}),
            json!({"clientMode": "thin", "applicationParameter": false}),
            json!({"clientMode": "thin", "applicationParameter": []}),
            json!({"clientMode": "thin", "applicationParameter": {}}),
        ] {
            assert!(!validator.is_valid(&arguments), "{arguments}");
        }
    }

    /// rule: INV.RUNTIME.V13-INFOBASE-EXPORTS
    #[test]
    fn v13_infobase_exports_are_implemented_with_closed_agent_facing_arguments() {
        let catalog = catalog_for(SurfaceRelease::V13).expect("v0.13 catalog");
        let operation = |intent| {
            catalog
                .run_dictionary
                .iter()
                .find(|operation| operation.intent == intent)
                .expect("runtime operation")
        };

        let configuration = operation(RunIntent::CfExport);
        assert!(configuration.implemented);
        assert_eq!(
            configuration.args_schema(),
            Some(json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "state": {"type": "string", "enum": ["working", "database"]},
                    "output": {"type": "string", "description": "Workspace-relative .cf or .cfe output path."},
                    "extension": {"type": "string", "description": "1C extension name; omit for the main configuration."}
                },
                "required": ["state", "output"]
            }))
        );

        let dump = operation(RunIntent::InfobaseExport);
        assert!(dump.implemented);
        assert_eq!(
            dump.args_schema(),
            Some(json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "output": {"type": "string", "description": "Workspace-relative .dt output path."}
                },
                "required": ["output"]
            }))
        );
    }
}
