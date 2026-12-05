use crate::infrastructure::native_operations::meta::predefined::PredefinedResourceReadBinding;
use unica_metadata_designer::usage_scan::{scan_local_enrichment, LocalEnrichment, LocalSection};
use unica_metadata_designer::validation::MetadataValidator;

use crate::application::ports::PreparedMetadataMutation;
use crate::infrastructure::native_operations::meta::{
    prepare_meta_add, prepare_typed_edit, read_typed_meta_info, resolve_typed_edit_object,
    resolve_typed_metadata_object,
};
use unica_metadata::support_state::SupportStateReader;
use unica_metadata::{MetaDiagnostic, MetaDiagnosticCode};
use unica_source_contract::discovery::NamedSourceSetErrorKind;
use unica_source_contract::workspace::WorkspaceContext;
use unica_work_control::cancellation::CancellationToken;
use unica_work_control::provider_deadline::ProviderDeadline;

pub struct MetadataOperations;

impl MetadataOperations {
    pub fn read_local(
        request: &unica_metadata::request::MetaInfoRequest,
        context: &WorkspaceContext,
        cancellation: &CancellationToken,
        support_reader: &dyn SupportStateReader,
    ) -> Result<
        unica_metadata::validation_subject::MetadataRead,
        unica_metadata::request::MetaFailure,
    > {
        let resolved = resolve_typed_metadata_object(
            &request.source_set,
            &request.metadata_path,
            "info",
            context,
            cancellation,
        )?;
        let (mut local, validation_subject) = read_typed_meta_info(
            &resolved,
            &request.source_set,
            &request.metadata_path,
            context,
            // Чтение описания объекта для `check` идёт до конца: срока у него
            // нет, остановить его может только отмена (#1251).
            ProviderDeadline::no_deadline(),
            cancellation,
            support_reader,
        )?;
        // Values the compatibility mode of the set forbids (kind (б)): the
        // mode is read from the registering root, the same check `apply`
        // runs before publishing.
        if let Some(mode) = unica_source_designer::extension_mode::source_set_compatibility_mode(
            &resolved.owner_preimage,
            resolved.handle.source_set_kind(),
        ) {
            let rules = unica_source_contract::compatibility::CompatibilityRules::for_mode(mode);
            local.diagnostics.extend(
                unica_metadata_designer::mode_checks::descriptor_mode_findings(
                    &resolved.descriptor_preimage,
                    rules,
                )
                .into_iter()
                .map(|finding| {
                    unica_metadata::MetaDiagnostic::error(
                        unica_metadata::MetaDiagnosticCode::ValidationFailed,
                        finding.message,
                    )
                    .with_field("type")
                    .with_metadata_path(request.metadata_path.clone())
                }),
            );
        }
        Ok(unica_metadata::validation_subject::MetadataRead {
            local,
            validation_subject,
        })
    }

    /// Enrich a metadata read from the two sources that can answer.
    ///
    /// Roles, subscriptions, functional options and predefined items are read
    /// from the source tree, so they are exact and cannot disagree with the
    /// descriptor beside them. Only "which modules mention this object" needs a
    /// code index, and only it can therefore be stale or unavailable — which is
    /// why it is the one section that still reports index metadata.
    pub(crate) fn read_related(
        request: &unica_metadata::request::MetaInfoRequest,
        local: &unica_metadata::validation_subject::MetaLocalInfo,
        context: &WorkspaceContext,
        cancellation: &CancellationToken,
    ) -> unica_metadata::validation_subject::MetaRelatedData {
        let source = match crate::infrastructure::source_roots::resolve_named_source_set(
            context,
            &request.source_set,
        ) {
            Ok(source) => source,
            Err(error) => {
                return selected_unavailable_sections(
                    request,
                    &logical_source_set_error(&request.source_set, error.kind),
                )
            }
        };

        let local_sections = request
            .sections
            .iter()
            .map(|section| match section {
                unica_metadata::request::MetaInfoSection::Roles => LocalSection::Roles,
                unica_metadata::request::MetaInfoSection::Subscriptions => {
                    LocalSection::Subscriptions
                }
                unica_metadata::request::MetaInfoSection::FunctionalOptions => {
                    LocalSection::FunctionalOptions
                }
                unica_metadata::request::MetaInfoSection::PredefinedItems => {
                    LocalSection::PredefinedItems
                }
            })
            .collect::<Vec<_>>();
        let LocalEnrichment {
            usage,
            predefined_items,
            diagnostics,
        } = if local_sections.is_empty() {
            LocalEnrichment::default()
        } else {
            scan_local_enrichment(
                &unica_workspace::discovery::ProjectDiscoveryReader::new(&context.cwd),
                &PredefinedResourceReadBinding,
                &source.path,
                unica_metadata_designer::usage_scan::MetadataUsageTarget {
                    kind: local.kind,
                    metadata_path: &local.metadata_path,
                    predefined_code_type: local.predefined_code_type.as_deref(),
                },
                &local_sections,
                request.limit,
                cancellation,
            )
        };

        unica_metadata::validation_subject::MetaEnrichment {
            predefined_items,
            usage,
            diagnostics,
        }
    }

    pub fn validate(
        subject: &unica_metadata::validation_subject::MetadataValidationSubject,
        context: &WorkspaceContext,
        _cancellation: &CancellationToken,
    ) -> unica_metadata::validation_subject::MetadataValidationResult {
        MetadataValidator::new(unica_metadata_designer::validation::FormRootValidator(
            unica_forms_designer::root::require_form_root,
        ))
        .validate(subject, context)
    }

    pub(crate) fn validate_read(
        subject: &unica_metadata::validation_subject::MetadataValidationSubject,
        context: &WorkspaceContext,
        cancellation: &CancellationToken,
    ) -> unica_metadata::validation_subject::MetadataValidationResult {
        if cancellation.is_cancelled() {
            return unica_metadata::validation_subject::MetadataValidationResult {
                status: unica_metadata::MetaValidationStatus::Failed,
                diagnostics: vec![MetaDiagnostic::error(
                    MetaDiagnosticCode::ProviderUnavailable,
                    "metadata read validation was cancelled",
                )
                .with_metadata_path(subject.target.clone())],
            };
        }
        MetadataValidator::new(unica_metadata_designer::validation::FormRootValidator(
            unica_forms_designer::root::require_form_root,
        ))
        .validate_complete_read(subject, context)
    }

    pub fn prepare_mutation(
        request: &unica_metadata::request::MetadataRequest,
        context: &WorkspaceContext,
        cancellation: &CancellationToken,
    ) -> Result<Box<dyn PreparedMetadataMutation>, unica_metadata::request::MetaFailure> {
        match request {
            unica_metadata::request::MetadataRequest::Add(request) => {
                prepare_meta_add(request, context, cancellation)
            }
            unica_metadata::request::MetadataRequest::Edit(request) => {
                if request.operations.is_empty() {
                    return Err(MetaDiagnostic::error(
                        MetaDiagnosticCode::InvalidArguments,
                        "metadata edit operations must not be empty",
                    )
                    .with_metadata_path(request.metadata_path.clone())
                    .with_field("operations")
                    .into());
                }
                let resolved = resolve_typed_edit_object(request, context, cancellation)?;
                prepare_typed_edit(request, resolved, context)
            }
            unica_metadata::request::MetadataRequest::Info(_) => Err(capability_unavailable(
                "typed metadata mutation provider is not available yet",
            )),
        }
    }
}

fn logical_source_set_error(source_set: &str, kind: NamedSourceSetErrorKind) -> String {
    match kind {
        NamedSourceSetErrorKind::NotFound => {
            format!("source set `{source_set}` was not found")
        }
        NamedSourceSetErrorKind::Ambiguous => {
            format!("source set `{source_set}` is ambiguous")
        }
        NamedSourceSetErrorKind::Containment => {
            format!("source set `{source_set}` violates the workspace containment boundary")
        }
        NamedSourceSetErrorKind::Discovery => {
            format!("source set `{source_set}` could not be discovered")
        }
    }
}

/// The answer when the source set itself cannot be resolved.
///
/// Nothing can be read, and an empty usage list would claim the object is used
/// nowhere. The sections stay absent instead, and the failure is reported by
/// the read that owns it.
fn selected_unavailable_sections(
    _request: &unica_metadata::request::MetaInfoRequest,
    _message: &str,
) -> unica_metadata::validation_subject::MetaEnrichment {
    unica_metadata::validation_subject::MetaEnrichment::default()
}

fn capability_unavailable(message: &str) -> unica_metadata::request::MetaFailure {
    MetaDiagnostic::error(MetaDiagnosticCode::CapabilityUnavailable, message).into()
}

#[cfg(test)]
pub(crate) mod medium_tests {
    use super::*;

    use crate::application::ports::{
        ApplicationPorts, FormatGuardCheck, FormatGuardError, HandlerOutcome, SupportGuardCheck,
    };
    use crate::application::{InvocationMode, ToolSpec, UnicaApplication};
    use crate::infrastructure::application_ports::InfrastructureApplicationPorts;
    use serde_json::{json, Map};
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use unica_address::source_target::MetadataAddress;
    use unica_metadata::{
        MetaCollection, MetaEditOperation, MetaElementInput, MetaElementUpdateInput,
        MetaEventSource, MetaPosition, MetaPropertyChanges, MetaPropertyInput, MetaPropertyValue,
        MetaPublicationAction, MetaPublicationResource, MetaRelation, MetaRelationTarget,
        MetaScope, MetaValidationStatus, MetadataKind, MetadataReference, RelationEditMode,
    };
    use unica_source_contract::events::DomainEvent;
    use unica_workspace::cache::{CacheAccess, CacheReport};
    use unica_workspace::compile_transaction::{
        with_before_rollback_mutation_hook, with_commit_failpoint, CommitFailpoint,
    };
    use unica_workspace::single_file_publisher::with_before_commit_hook;

    /// Designer keeps a managed form's module one level below the rest of
    /// `Ext`, so a fixture has to create that directory before writing it.
    fn write_form_module(payload_root: &std::path::Path, bytes: &[u8]) -> PathBuf {
        let path = payload_root.join("Ext/Form/Module.bsl");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, bytes).unwrap();
        path
    }

    struct FixedWorkspaceApplicationPorts {
        context: WorkspaceContext,
        inner: InfrastructureApplicationPorts,
    }

    impl ApplicationPorts for FixedWorkspaceApplicationPorts {
        fn discover_workspace(
            &self,
            _requested_cwd: Option<PathBuf>,
        ) -> Result<WorkspaceContext, String> {
            Ok(self.context.clone())
        }

        fn validate_tool_context(
            &self,
            spec: ToolSpec,
            args: &Map<String, serde_json::Value>,
            mode: InvocationMode,
            context: &WorkspaceContext,
        ) -> Result<(), String> {
            self.inner.validate_tool_context(spec, args, mode, context)
        }

        fn prepare_metadata_mutation(
            &self,
            request: &unica_metadata::request::MetadataRequest,
            context: &WorkspaceContext,
            cancellation: &CancellationToken,
        ) -> Result<Box<dyn PreparedMetadataMutation>, unica_metadata::request::MetaFailure>
        {
            self.inner
                .prepare_metadata_mutation(request, context, cancellation)
        }

        fn validate_metadata(
            &self,
            subject: &unica_metadata::validation_subject::MetadataValidationSubject,
            context: &WorkspaceContext,
            cancellation: &CancellationToken,
        ) -> unica_metadata::validation_subject::MetadataValidationResult {
            self.inner.validate_metadata(subject, context, cancellation)
        }

        fn evaluate_format_guard(
            &self,
            spec: ToolSpec,
            args: &Map<String, serde_json::Value>,
            context: &WorkspaceContext,
        ) -> Result<FormatGuardCheck, FormatGuardError> {
            self.inner.evaluate_format_guard(spec, args, context)
        }

        fn evaluate_support_guard(
            &self,
            spec: ToolSpec,
            args: &Map<String, serde_json::Value>,
            context: &WorkspaceContext,
        ) -> Result<SupportGuardCheck, String> {
            self.inner.evaluate_support_guard(spec, args, context)
        }

        fn invoke_handler(
            &self,
            spec: ToolSpec,
            args: &Map<String, serde_json::Value>,
            context: &WorkspaceContext,
            mode: InvocationMode,
            cancellation: &CancellationToken,
        ) -> Result<HandlerOutcome, String> {
            self.inner
                .invoke_handler(spec, args, context, mode, cancellation)
        }

        fn cache_report(
            &self,
            context: &WorkspaceContext,
            events: &[DomainEvent],
            mode: InvocationMode,
            cache_access: CacheAccess,
        ) -> Result<CacheReport, String> {
            self.inner.cache_report(context, events, mode, cache_access)
        }
        fn notify_committed_changes(
            &self,
            context: &WorkspaceContext,
            events: &[unica_source_contract::events::DomainEvent],
            _cancellation: &CancellationToken,
            _deadline: unica_work_control::operation_deadline::OperationDeadline,
        ) {
            self.notify_invalidation(context, events);
        }

        fn notify_invalidation(&self, context: &WorkspaceContext, events: &[DomainEvent]) {
            self.inner.notify_invalidation(context, events);
        }
    }

    fn empty_workspace(label: &str) -> (PathBuf, WorkspaceContext) {
        let root = std::env::temp_dir().join(format!(
            "unica-meta-typed-{label}-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&root).unwrap();
        let context = WorkspaceContext {
            cwd: root.clone(),
            workspace_root: root.clone(),
            cache_root: root.join(".build/unica"),
            workspace_epoch: 0,
        };
        crate::infrastructure::test_fixtures::copy_empty_configuration(&root);
        fs::write(
            root.join("v8project.yaml"),
            concat!(
                "format: DESIGNER\n",
                "source-set:\n",
                "  - name: main\n",
                "    type: CONFIGURATION\n",
                "    path: src\n",
            ),
        )
        .unwrap();
        (root, context)
    }

    fn add_exported_event_handler(root: &std::path::Path, context: &WorkspaceContext) {
        let cancellation = CancellationToken::new();
        MetadataOperations::prepare_mutation(
            &unica_metadata::request::MetadataRequest::Add(
                unica_metadata::request::MetaAddRequest {
                    source_set: "main".into(),
                    kind: MetadataKind::CommonModule,
                    name: "EventHandlers".into(),
                    operations: Vec::new(),
                    dry_run: false,
                },
            ),
            context,
            &cancellation,
        )
        .unwrap()
        .publish(&cancellation)
        .unwrap();
        fs::write(
            root.join("src/CommonModules/EventHandlers/Ext/Module.bsl"),
            "Procedure OnEvent(Source, Cancel) Export\nEndProcedure\n",
        )
        .unwrap();
    }

    fn source_replace(sources: Vec<MetaEventSource>) -> MetaEditOperation {
        MetaEditOperation::edit_relation_targets(
            MetaRelation::Source,
            RelationEditMode::Replace,
            sources
                .into_iter()
                .map(MetaRelationTarget::EventSource)
                .collect(),
        )
        .unwrap()
    }

    fn source_family(source_class: unica_metadata::EventSourceClass) -> MetaEventSource {
        MetaEventSource::Family { source_class }
    }

    fn prepared_event_subscription_source_change(
        label: &str,
    ) -> (PathBuf, Box<dyn PreparedMetadataMutation>, PathBuf, Vec<u8>) {
        let (root, context) = empty_workspace(label);
        add_exported_event_handler(&root, &context);
        let cancellation = CancellationToken::new();
        MetadataOperations::prepare_mutation(
            &unica_metadata::request::MetadataRequest::Add(
                unica_metadata::request::MetaAddRequest {
                    source_set: "main".into(),
                    kind: MetadataKind::EventSubscription,
                    name: "Events".into(),
                    operations: vec![source_replace(vec![source_family(
                        unica_metadata::EventSourceClass::CatalogObject,
                    )])],
                    dry_run: false,
                },
            ),
            &context,
            &cancellation,
        )
        .unwrap()
        .publish(&cancellation)
        .unwrap();
        let descriptor = root.join("src/EventSubscriptions/Events.xml");
        let preimage = fs::read(&descriptor).unwrap();
        let target = MetadataAddress::parse_logical("EventSubscription.Events").unwrap();
        let prepared = MetadataOperations::prepare_mutation(
            &unica_metadata::request::MetadataRequest::Edit(
                unica_metadata::request::MetaEditRequest {
                    source_set: "main".into(),
                    metadata_path: target,
                    operations: vec![source_replace(vec![source_family(
                        unica_metadata::EventSourceClass::DocumentObject,
                    )])],
                    dry_run: false,
                },
            ),
            &context,
            &cancellation,
        )
        .unwrap();
        (root, prepared, descriptor, preimage)
    }

    struct Fixture {
        root: PathBuf,
        context: WorkspaceContext,
        target: MetadataAddress,
        descriptor: PathBuf,
        owner: PathBuf,
    }

    impl Fixture {
        /// Пустая конфигурация 8.3.27 со справочником `Catalog.Editable`.
        fn new(label: &str) -> Self {
            Self::from_snapshot(label, "metadata-editable")
        }

        /// Набор из снимка `crates/unica-coder/tests/fixtures/<snapshot>`:
        /// результат однажды выполненных добавлений писателем, байт в байт.
        fn from_snapshot(label: &str, snapshot: &str) -> Self {
            let root = std::env::temp_dir().join(format!(
                "unica-meta-edit-typed-{label}-{}-{}",
                std::process::id(),
                uuid::Uuid::new_v4()
            ));
            crate::infrastructure::test_fixtures::copy_tree(
                &std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("tests/fixtures")
                    .join(snapshot),
                &root,
            );
            let context = WorkspaceContext {
                cwd: root.clone(),
                workspace_root: root.clone(),
                cache_root: root.join(".build/unica"),
                workspace_epoch: 0,
            };
            Self {
                descriptor: root.join("src/Catalogs/Editable.xml"),
                owner: root.join("src/Configuration.xml"),
                target: MetadataAddress::parse_logical("Catalog.Editable").unwrap(),
                root,
                context,
            }
        }

        fn edit(
            &self,
            property: &str,
            value: MetaPropertyValue,
        ) -> unica_metadata::request::MetadataRequest {
            unica_metadata::request::MetadataRequest::Edit(
                unica_metadata::request::MetaEditRequest {
                    source_set: "main".into(),
                    metadata_path: self.target.clone(),
                    operations: vec![MetaEditOperation::SetProperties {
                        values: MetaPropertyChanges::convert(
                            MetadataKind::Catalog,
                            vec![MetaPropertyInput::new(property, value)],
                        )
                        .unwrap(),
                    }],
                    dry_run: false,
                },
            )
        }

        fn add_object(&self, kind: MetadataKind, name: &str) -> MetadataAddress {
            self.add_object_with_operations(kind, name, Vec::new())
        }

        fn add_object_with_operations(
            &self,
            kind: MetadataKind,
            name: &str,
            operations: Vec<MetaEditOperation>,
        ) -> MetadataAddress {
            let cancellation = CancellationToken::new();
            MetadataOperations::prepare_mutation(
                &unica_metadata::request::MetadataRequest::Add(
                    unica_metadata::request::MetaAddRequest {
                        source_set: "main".into(),
                        kind,
                        name: name.into(),
                        operations,
                        dry_run: false,
                    },
                ),
                &self.context,
                &cancellation,
            )
            .unwrap()
            .publish(&cancellation)
            .unwrap();
            MetadataAddress::parse_logical(&format!("{}.{}", kind.as_str(), name)).unwrap()
        }

        fn owners_request(
            &self,
            mode: RelationEditMode,
            targets: Vec<MetadataAddress>,
        ) -> unica_metadata::request::MetadataRequest {
            unica_metadata::request::MetadataRequest::Edit(
                unica_metadata::request::MetaEditRequest {
                    source_set: "main".into(),
                    metadata_path: self.target.clone(),
                    operations: vec![MetaEditOperation::edit_relations(
                        MetaRelation::Owners,
                        mode,
                        targets
                            .into_iter()
                            .map(|metadata_path| MetadataReference { metadata_path })
                            .collect(),
                    )
                    .unwrap()],
                    dry_run: false,
                },
            )
        }

        fn typed_edit(
            &self,
            operations: Vec<MetaEditOperation>,
        ) -> unica_metadata::request::MetadataRequest {
            unica_metadata::request::MetadataRequest::Edit(
                unica_metadata::request::MetaEditRequest {
                    source_set: "main".into(),
                    metadata_path: self.target.clone(),
                    operations,
                    dry_run: false,
                },
            )
        }

        fn publish_form_add(&self, name: &str) {
            let cancellation = CancellationToken::new();
            MetadataOperations::prepare_mutation(
                &self.typed_edit(vec![MetaEditOperation::add(
                    MetaCollection::Forms,
                    None,
                    vec![MetaElementInput::named(name)],
                )
                .unwrap()]),
                &self.context,
                &cancellation,
            )
            .unwrap()
            .publish(&cancellation)
            .unwrap();
            // #1325: как и макет, форма регистрируется во владельце по имени.
            let owner = fs::read_to_string(&self.descriptor).unwrap();
            assert!(owner.contains(&format!("<Form>{name}</Form>")), "{owner}");
            assert!(!owner.contains("<Form uuid="), "{owner}");
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn related_source_resolution_failure_is_logical_and_path_independent() {
        let root = std::env::temp_dir().join(format!(
            "unica-meta-related-source-error-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&root).unwrap();
        fs::write(
            root.join("v8project.yaml"),
            "format: DESIGNER\nsource-set:\n  unsafe:\n    type: CONFIGURATION\n    path: ../outside\n",
        )
        .unwrap();
        let context = WorkspaceContext {
            cwd: root.clone(),
            workspace_root: root.clone(),
            cache_root: root.join(".build/unica"),
            workspace_epoch: 0,
        };
        let request = unica_metadata::request::MetaInfoRequest {
            source_set: "unsafe".into(),
            metadata_path: MetadataAddress::parse_logical("Catalog.Items").unwrap(),
            sections: vec![unica_metadata::request::MetaInfoSection::Roles],
            limit: 20,
        };

        let related = MetadataOperations::read_related(
            &request,
            &unica_metadata::validation_subject::MetaLocalInfo {
                member_read_profile: None,
                metadata_path: request.metadata_path.clone(),
                kind: MetadataKind::Catalog,
                details: unica_metadata::MetaInfoDetails::empty(MetadataKind::Catalog),
                name: "Items".into(),
                synonym: None,
                support: unica_metadata::MetaSupportStatus::Supported,
                properties: Vec::new(),
                declarations: unica_metadata::MetaInfoDeclarations::default(),
                predefined_code_type: Some("String".to_string()),
                relations: unica_metadata::MetaRelationsData {
                    content: None,
                    owners: Some(Some(Vec::new())),
                    register_records: Some(Some(Vec::new())),
                    based_on: Some(Some(Vec::new())),
                    input_by_string: Some(Some(Vec::new())),
                    data_lock_fields: None,
                    source: Vec::new(),
                    source_type_ids: Vec::new(),
                },
                collections: unica_metadata::MetaCollectionsData {
                    attributes: Vec::new(),
                    columns: Vec::new(),
                    tabular_sections: Vec::new(),
                    dimensions: Vec::new(),
                    resources: Vec::new(),
                    recalculations: None,
                    accounting_flags: None,
                    ext_dimension_accounting_flags: None,
                    addressing_attributes: None,
                    enum_values: Vec::new(),
                    forms: Vec::new(),
                    templates: Vec::new(),
                    commands: Vec::new(),
                },
                diagnostics: Vec::new(),
            },
            &context,
            &CancellationToken::new(),
        );
        // Enrichment reads a source set the local read already resolved, so an
        // unresolvable one leaves every section absent rather than empty: an
        // empty list would claim the object is used nowhere. Nothing is
        // rendered from the failure, so nothing can leak the workspace root.
        assert!(related.usage.roles.is_none());
        assert!(related.usage.subscriptions.is_none());
        assert!(related.usage.functional_options.is_none());
        assert!(related.predefined_items.is_none());
        let rendered = serde_json::to_string(&related.usage).unwrap();
        assert!(
            !rendered.contains(root.to_string_lossy().as_ref()),
            "enrichment leaked workspace root: {rendered}"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn meta_add_event_subscription_source_replace_needs_no_catalog_and_round_trips() {
        let (root, context) = empty_workspace("event-source-add");
        add_exported_event_handler(&root, &context);
        let cancellation = CancellationToken::new();
        let target = MetadataAddress::parse_logical("EventSubscription.AllEvents").unwrap();
        let add = unica_metadata::request::MetadataRequest::Add(
            unica_metadata::request::MetaAddRequest {
                source_set: "main".into(),
                kind: MetadataKind::EventSubscription,
                name: "AllEvents".into(),
                operations: vec![source_replace(vec![source_family(
                    unica_metadata::EventSourceClass::CatalogObject,
                )])],
                dry_run: false,
            },
        );

        let prepared = MetadataOperations::prepare_mutation(&add, &context, &cancellation).unwrap();
        assert!(prepared
            .validation_subject()
            .resources
            .iter()
            .all(|resource| {
                !matches!(
                    &resource.role,
                    unica_metadata::validation_subject::MetadataResourceRole::Dependency { target }
                        if target.as_str().starts_with("Catalog.")
                )
            }));
        let descriptor = prepared
            .validation_subject()
            .resources
            .iter()
            .find(|resource| {
                matches!(
                    resource.role,
                    unica_metadata::validation_subject::MetadataResourceRole::Descriptor
                )
            })
            .unwrap();
        assert!(String::from_utf8_lossy(&descriptor.bytes)
            .contains("<v8:TypeSet>cfg:CatalogObject</v8:TypeSet>"));
        assert_eq!(
            prepared.preview().effects[1].after,
            Some(json!([{
                "kind": "family",
                "sourceClass": "catalogObject",
            }]))
        );
        prepared.publish(&cancellation).unwrap();

        let read = MetadataOperations::read_local(
            &unica_metadata::request::MetaInfoRequest {
                source_set: "main".into(),
                metadata_path: target.clone(),
                sections: Vec::new(),
                limit: 20,
            },
            &context,
            &cancellation,
            &crate::infrastructure::support_state::WorkspaceSupportStateReader::new(&context),
        )
        .unwrap();
        assert_eq!(
            read.local.relations.source,
            vec![source_family(
                unica_metadata::EventSourceClass::CatalogObject,
            )]
        );

        let noop = MetadataOperations::prepare_mutation(
            &unica_metadata::request::MetadataRequest::Edit(
                unica_metadata::request::MetaEditRequest {
                    source_set: "main".into(),
                    metadata_path: target,
                    operations: vec![source_replace(vec![source_family(
                        unica_metadata::EventSourceClass::CatalogObject,
                    )])],
                    dry_run: false,
                },
            ),
            &context,
            &cancellation,
        )
        .unwrap();
        assert!(!noop.preview().changed);
        assert!(noop.preview().publication_plan.is_empty());
        noop.publish(&cancellation).unwrap();
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn meta_add_event_subscription_uses_explicit_final_handler_without_template_arity_gate() {
        let (root, context) = empty_workspace("event-binding-add");
        add_exported_event_handler(&root, &context);
        fs::write(
            root.join("src/CommonModules/EventHandlers/Ext/Module.bsl"),
            "Procedure OnRecordSetEvent(Source, Cancel, Replacing) Export\nEndProcedure\n",
        )
        .unwrap();
        let binding = MetaEditOperation::SetProperties {
            values: MetaPropertyChanges::convert(
                MetadataKind::EventSubscription,
                vec![MetaPropertyInput::new(
                    "Handler",
                    MetaPropertyValue::String(
                        "CommonModule.EventHandlers.OnRecordSetEvent".to_string(),
                    ),
                )],
            )
            .unwrap(),
        };
        let cancellation = CancellationToken::new();
        let prepared = MetadataOperations::prepare_mutation(
            &unica_metadata::request::MetadataRequest::Add(
                unica_metadata::request::MetaAddRequest {
                    source_set: "main".into(),
                    kind: MetadataKind::EventSubscription,
                    name: "RecordSetEvents".into(),
                    operations: vec![
                        source_replace(vec![source_family(
                            unica_metadata::EventSourceClass::InformationRegisterRecordSet,
                        )]),
                        binding,
                    ],
                    dry_run: false,
                },
            ),
            &context,
            &cancellation,
        )
        .unwrap();
        let validation =
            MetadataOperations::validate(prepared.validation_subject(), &context, &cancellation);
        assert_eq!(
            validation.status,
            MetaValidationStatus::Passed,
            "{:?}",
            validation.diagnostics
        );
        prepared.publish(&cancellation).unwrap();
        fs::remove_dir_all(root).unwrap();
    }

    fn add_object_event_subscription(fixture: &Fixture, name: &str) -> MetadataAddress {
        add_exported_event_handler(&fixture.root, &fixture.context);
        let cancellation = CancellationToken::new();
        MetadataOperations::prepare_mutation(
            &unica_metadata::request::MetadataRequest::Add(
                unica_metadata::request::MetaAddRequest {
                    source_set: "main".into(),
                    kind: MetadataKind::EventSubscription,
                    name: name.into(),
                    operations: vec![source_replace(vec![MetaEventSource::Object {
                        metadata_path: fixture.target.clone(),
                    }])],
                    dry_run: false,
                },
            ),
            &fixture.context,
            &cancellation,
        )
        .unwrap()
        .publish(&cancellation)
        .unwrap();
        MetadataAddress::parse_logical(&format!("EventSubscription.{name}")).unwrap()
    }

    #[test]
    fn event_subscription_requires_explicit_non_global_module_fact() {
        let fixture = Fixture::new("event-handler-context-facts");
        let subscription = add_object_event_subscription(&fixture, "CatalogEvents");
        let module_descriptor = fixture.root.join("src/CommonModules/EventHandlers.xml");
        let descriptor = fs::read_to_string(&module_descriptor).unwrap();
        let document = roxmltree::Document::parse(&descriptor).unwrap();
        let global = document
            .descendants()
            .filter(|node| node.has_tag_name(("http://v8.1c.ru/8.3/MDClasses", "Global")))
            .collect::<Vec<_>>();
        assert_eq!(global.len(), 1, "fixture must have exactly one Global fact");
        assert_eq!(global[0].text(), Some("false"));
        let mut malformed = descriptor.clone();
        malformed.replace_range(global[0].range(), "");
        assert_ne!(malformed, descriptor, "fixture must remove Global evidence");
        fs::write(module_descriptor, malformed).unwrap();

        let cancellation = CancellationToken::new();
        let read = MetadataOperations::read_local(
            &unica_metadata::request::MetaInfoRequest {
                source_set: "main".into(),
                metadata_path: subscription,
                sections: Vec::new(),
                limit: 20,
            },
            &fixture.context,
            &cancellation,
            &crate::infrastructure::support_state::WorkspaceSupportStateReader::new(
                &fixture.context,
            ),
        )
        .unwrap();
        let validation = MetadataOperations::validate_read(
            &read.validation_subject,
            &fixture.context,
            &cancellation,
        );
        assert_eq!(validation.status, MetaValidationStatus::Failed);
        assert!(
            validation.diagnostics.iter().any(|diagnostic| {
                diagnostic.field.as_deref() == Some("properties.handler")
                    && diagnostic.message.contains("Global=false")
            }),
            "{:?}",
            validation.diagnostics
        );
    }

    fn copy_fixture_tree(from: &std::path::Path, to: &std::path::Path) {
        fs::create_dir_all(to).unwrap();
        for entry in fs::read_dir(from).unwrap() {
            let entry = entry.unwrap();
            let target = to.join(entry.file_name());
            if entry.file_type().unwrap().is_dir() {
                copy_fixture_tree(&entry.path(), &target);
            } else {
                fs::copy(entry.path(), target).unwrap();
            }
        }
    }

    /// Платформа 8.3.27 выгружает заимствованные форму и макеты
    /// заимствованной обработки без `Form.xml` и `Template.xml`. Валидатор
    /// описания принимает такой след, только когда заимствование доказывают
    /// оба описания — владельца и ребёнка, и рядом нет лишних каталогов.
    /// rule: INV.SOURCE.BORROWED-OBJECT-INHERITED-CONTENT
    #[test]
    fn borrowed_children_of_a_borrowed_owner_validate_without_payload() {
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/acceptance/workspace-borrowed");
        let target = MetadataAddress::parse_logical("DataProcessor.Обработка").unwrap();
        let read = |mutate: &dyn Fn(&Path)| {
            let root = tempfile::tempdir().unwrap();
            copy_fixture_tree(&fixture, root.path());
            mutate(&root.path().join("src/ext/DataProcessors"));
            let context = WorkspaceContext {
                cwd: root.path().to_path_buf(),
                workspace_root: root.path().to_path_buf(),
                cache_root: root.path().join(".build/unica"),
                workspace_epoch: 0,
            };
            let cancellation = CancellationToken::new();
            let read = MetadataOperations::read_local(
                &unica_metadata::request::MetaInfoRequest {
                    source_set: "ext".into(),
                    metadata_path: target.clone(),
                    sections: Vec::new(),
                    limit: 20,
                },
                &context,
                &cancellation,
                &crate::infrastructure::support_state::WorkspaceSupportStateReader::new(&context),
            )
            .unwrap();
            (
                read.validation_subject,
                read.local.diagnostics,
                context,
                root,
            )
        };
        let validate = |mutate: &dyn Fn(&Path)| {
            let (subject, observed, context, _root) = read(mutate);
            (
                MetadataOperations::validate(&subject, &context, &CancellationToken::new()),
                observed,
            )
        };
        let unborrow = |path: &Path| {
            let text = fs::read_to_string(path).unwrap();
            let start = text.find("<ExtendedConfigurationObject>").unwrap();
            let end = text.find("</ExtendedConfigurationObject>").unwrap()
                + "</ExtendedConfigurationObject>".len();
            fs::write(path, format!("{}{}", &text[..start], &text[end..])).unwrap();
        };

        let (platform, _) = validate(&|_| {});
        assert_eq!(
            platform.status,
            MetaValidationStatus::Passed,
            "the platform export must validate"
        );
        for (label, own_child, mutate) in [
            (
                "own owner",
                None,
                &(|root: &Path| unborrow(&root.join("Обработка.xml"))) as &dyn Fn(&Path),
            ),
            (
                "own form",
                Some("DataProcessor.Обработка.Form.Форма"),
                &|root: &Path| unborrow(&root.join("Обработка/Forms/Форма.xml")),
            ),
            (
                "own template",
                Some("DataProcessor.Обработка.Template.СхемаКомпоновки"),
                &|root: &Path| unborrow(&root.join("Обработка/Templates/СхемаКомпоновки.xml")),
            ),
            ("stray payload directory", None, &|root: &Path| {
                fs::create_dir_all(root.join("Обработка/Templates/Макет/Ext")).unwrap()
            }),
        ] {
            let (validation, observed) = validate(mutate);
            // An own child without payload keeps the precise observation
            // diagnostic: its content is missing, not inherited.
            if let Some(child) = own_child {
                assert!(
                    observed.iter().any(|diagnostic| {
                        diagnostic.field.as_deref() == Some("resources.child.payload")
                            && diagnostic.message.contains(child)
                    }),
                    "{label}: an own child names its missing payload"
                );
            }
            assert_eq!(
                validation.status,
                MetaValidationStatus::Failed,
                "{label}: a child without payload passes only as a borrowed child of a borrowed owner"
            );
        }

        // The validator re-derives the borrowing from the descriptors instead
        // of trusting the observed footprint: the same empty footprint beside
        // an own child descriptor or an own owner descriptor is refused.
        let (mut subject, _, context, _root) = read(&|_| {});
        let footprint = subject
            .child_footprints
            .iter_mut()
            .find(|footprint| footprint.child.as_str() == "DataProcessor.Обработка.Form.Форма")
            .unwrap();
        assert!(footprint.directories.is_empty() && footprint.retained.is_empty());
        footprint
            .directories
            .push(unica_metadata::validation_subject::MetadataChildDirectoryKind::Extension);
        let validation =
            MetadataOperations::validate(&subject, &context, &CancellationToken::new());
        assert_eq!(
            validation.status,
            MetaValidationStatus::Failed,
            "an inherited child footprint holds no directory"
        );

        for role in ["owner", "child", "registration"] {
            let (mut subject, _, context, _root) = read(&|_| {});
            let resource = subject
                .resources
                .iter_mut()
                .find(|resource| match (role, &resource.role) {
                    (
                        "owner",
                        unica_metadata::validation_subject::MetadataResourceRole::Descriptor,
                    ) => true,
                    (
                        "child",
                        unica_metadata::validation_subject::MetadataResourceRole::Form {
                            name, ..
                        },
                    ) => name == "Форма",
                    (
                        "registration",
                        unica_metadata::validation_subject::MetadataResourceRole::Registration,
                    ) => true,
                    _ => false,
                })
                .unwrap();
            let text = String::from_utf8(resource.bytes.clone()).unwrap();
            // The registration loses its extension purpose; the descriptors
            // lose their parent.
            let element = if role == "registration" {
                "ConfigurationExtensionPurpose"
            } else {
                "ExtendedConfigurationObject"
            };
            let start = text.find(&format!("<{element}>")).unwrap();
            let end = text.find(&format!("</{element}>")).unwrap() + element.len() + 3;
            resource.bytes = format!("{}{}", &text[..start], &text[end..]).into_bytes();
            let validation =
                MetadataOperations::validate(&subject, &context, &CancellationToken::new());
            assert!(
                validation.diagnostics.iter().any(|diagnostic| diagnostic
                    .message
                    .contains("DataProcessor.Обработка.Form.Форма")),
                "{role}: an empty footprint needs an extension root and both descriptors to prove the borrowing"
            );
        }
    }

    fn replace_defined_type_members(root: &std::path::Path, name: &str, members: &[&str]) {
        let path = root.join(format!("src/DefinedTypes/{name}.xml"));
        let descriptor = fs::read_to_string(&path).unwrap();
        let body = members
            .iter()
            .map(|member| {
                let tag = if member.starts_with("DefinedType.") || !member.contains('.') {
                    "TypeSet"
                } else {
                    "Type"
                };
                format!("\t\t\t\t<v8:{tag}>cfg:{member}</v8:{tag}>\n")
            })
            .collect::<String>();
        let replacement = format!("\t\t\t<Type>\n{body}\t\t\t</Type>");
        let changed = descriptor.replacen("\t\t\t<Type/>", &replacement, 1);
        assert_ne!(changed, descriptor, "fixture must replace DefinedType Type");
        fs::write(path, changed).unwrap();
    }

    #[test]
    fn defined_type_event_source_expands_to_concrete_event_classes_and_dependencies() {
        let fixture = Fixture::new("defined-type-event-source");
        add_exported_event_handler(&fixture.root, &fixture.context);
        let defined_type = fixture.add_object(MetadataKind::DefinedType, "CatalogObjects");
        replace_defined_type_members(
            &fixture.root,
            "CatalogObjects",
            &["CatalogObject.Editable", "CatalogObject"],
        );
        let cancellation = CancellationToken::new();
        let prepared = MetadataOperations::prepare_mutation(
            &unica_metadata::request::MetadataRequest::Add(
                unica_metadata::request::MetaAddRequest {
                    source_set: "main".into(),
                    kind: MetadataKind::EventSubscription,
                    name: "DefinedEvents".into(),
                    operations: vec![source_replace(vec![MetaEventSource::DefinedType {
                        metadata_path: defined_type.clone(),
                    }])],
                    dry_run: false,
                },
            ),
            &fixture.context,
            &cancellation,
        )
        .unwrap();

        for expected in [&defined_type, &fixture.target] {
            assert!(
                prepared
                    .validation_subject()
                    .resources
                    .iter()
                    .any(|resource| {
                        matches!(
                            &resource.role,
                            unica_metadata::validation_subject::MetadataResourceRole::Dependency { target } if target == expected
                        )
                    }),
                "missing dependency evidence for {expected}"
            );
        }
        let validation = MetadataOperations::validate(
            prepared.validation_subject(),
            &fixture.context,
            &cancellation,
        );
        assert_eq!(
            validation.status,
            MetaValidationStatus::Passed,
            "{:?}",
            validation.diagnostics
        );
        prepared.publish(&cancellation).unwrap();
    }

    #[test]
    fn meta_info_surfaces_a_strict_defined_type_member_parse_failure() {
        let fixture = Fixture::new("defined-type-event-source-invalid-member");
        add_exported_event_handler(&fixture.root, &fixture.context);
        let defined_type = fixture.add_object(MetadataKind::DefinedType, "CatalogObjects");
        replace_defined_type_members(&fixture.root, "CatalogObjects", &["CatalogObject.Editable"]);
        let cancellation = CancellationToken::new();
        MetadataOperations::prepare_mutation(
            &unica_metadata::request::MetadataRequest::Add(
                unica_metadata::request::MetaAddRequest {
                    source_set: "main".into(),
                    kind: MetadataKind::EventSubscription,
                    name: "DefinedEvents".into(),
                    operations: vec![source_replace(vec![MetaEventSource::DefinedType {
                        metadata_path: defined_type,
                    }])],
                    dry_run: false,
                },
            ),
            &fixture.context,
            &cancellation,
        )
        .unwrap()
        .publish(&cancellation)
        .unwrap();
        let subscription =
            MetadataAddress::parse_logical("EventSubscription.DefinedEvents").unwrap();
        let defined_type_descriptor = fixture.root.join("src/DefinedTypes/CatalogObjects.xml");
        let descriptor = fs::read_to_string(&defined_type_descriptor).unwrap();
        let malformed = descriptor.replacen("cfg:CatalogObject.Editable", "cfg:String", 1);
        assert_ne!(
            malformed, descriptor,
            "fixture must corrupt DefinedType member"
        );
        fs::write(defined_type_descriptor, malformed).unwrap();

        let read = MetadataOperations::read_local(
            &unica_metadata::request::MetaInfoRequest {
                source_set: "main".into(),
                metadata_path: subscription,
                sections: Vec::new(),
                limit: 20,
            },
            &fixture.context,
            &cancellation,
            &crate::infrastructure::support_state::WorkspaceSupportStateReader::new(
                &fixture.context,
            ),
        )
        .unwrap();
        let validation = MetadataOperations::validate_read(
            &read.validation_subject,
            &fixture.context,
            &cancellation,
        );

        assert_eq!(validation.status, MetaValidationStatus::Failed);
        assert!(
            validation.diagnostics.iter().any(|diagnostic| {
                diagnostic
                    .field
                    .as_deref()
                    .is_some_and(|field| field.starts_with("relations.source"))
                    && diagnostic
                        .message
                        .contains("configuration type cfg:String is malformed")
            }),
            "{:?}",
            validation.diagnostics
        );
    }

    #[test]
    fn defined_type_event_source_cycle_is_rejected_before_publication() {
        let fixture = Fixture::new("defined-type-event-cycle");
        add_exported_event_handler(&fixture.root, &fixture.context);
        let first = fixture.add_object(MetadataKind::DefinedType, "First");
        fixture.add_object(MetadataKind::DefinedType, "Second");
        replace_defined_type_members(&fixture.root, "First", &["DefinedType.Second"]);
        replace_defined_type_members(&fixture.root, "Second", &["DefinedType.First"]);
        let cancellation = CancellationToken::new();
        let failure = match MetadataOperations::prepare_mutation(
            &unica_metadata::request::MetadataRequest::Add(
                unica_metadata::request::MetaAddRequest {
                    source_set: "main".into(),
                    kind: MetadataKind::EventSubscription,
                    name: "CyclicEvents".into(),
                    operations: vec![source_replace(vec![MetaEventSource::DefinedType {
                        metadata_path: first,
                    }])],
                    dry_run: false,
                },
            ),
            &fixture.context,
            &cancellation,
        ) {
            Ok(_) => panic!("cyclic DefinedType event source unexpectedly prepared"),
            Err(failure) => failure,
        };
        assert!(
            failure.diagnostics.iter().any(|diagnostic| {
                diagnostic.field.as_deref() == Some("relations.source")
                    && diagnostic.message.contains("cycle")
            }),
            "{:?}",
            failure.diagnostics
        );
        assert!(!fixture
            .root
            .join("src/EventSubscriptions/CyclicEvents.xml")
            .exists());
    }

    fn assert_event_source_info_validation_fails(
        fixture: &Fixture,
        target: MetadataAddress,
        expected_source: MetadataAddress,
        expected_message: &str,
    ) {
        let cancellation = CancellationToken::new();
        let read = MetadataOperations::read_local(
            &unica_metadata::request::MetaInfoRequest {
                source_set: "main".into(),
                metadata_path: target,
                sections: Vec::new(),
                limit: 20,
            },
            &fixture.context,
            &cancellation,
            &crate::infrastructure::support_state::WorkspaceSupportStateReader::new(
                &fixture.context,
            ),
        )
        .unwrap();
        assert_eq!(
            read.local.relations.source,
            vec![MetaEventSource::Object {
                metadata_path: expected_source,
            }],
            "meta.info must retain typed partial data when dependency proof fails"
        );

        let validation = MetadataOperations::validate_read(
            &read.validation_subject,
            &fixture.context,
            &cancellation,
        );
        assert_eq!(
            validation.status,
            MetaValidationStatus::Failed,
            "{:?}",
            validation.diagnostics
        );
        assert!(validation.diagnostics.iter().any(|diagnostic| {
            diagnostic
                .field
                .as_deref()
                .is_some_and(|field| field.starts_with("relations.source"))
                && diagnostic.message.contains(expected_message)
        }));
    }

    #[test]
    fn meta_info_rejects_missing_event_source_dependency_but_keeps_typed_readback() {
        let fixture = Fixture::new("event-source-info-missing-dependency");
        let subscription = add_object_event_subscription(&fixture, "CatalogEvents");
        let descriptor = fixture
            .root
            .join("src/EventSubscriptions/CatalogEvents.xml");
        let source = String::from_utf8(fs::read(&descriptor).unwrap()).unwrap();
        let missing = source.replacen("cfg:CatalogObject.Editable", "cfg:CatalogObject.Missing", 1);
        assert_ne!(missing, source, "fixture must rewrite the Source QName");
        fs::write(descriptor, missing).unwrap();
        let missing_target = MetadataAddress::parse_logical("Catalog.Missing").unwrap();

        assert_event_source_info_validation_fails(
            &fixture,
            subscription,
            missing_target,
            "unavailable",
        );
    }

    #[test]
    fn meta_info_rejects_event_source_dependency_with_wrong_generated_type() {
        let fixture = Fixture::new("event-source-info-generated-type");
        let subscription = add_object_event_subscription(&fixture, "CatalogEvents");
        let source = String::from_utf8(fs::read(&fixture.descriptor).unwrap()).unwrap();
        let malformed = source.replacen(
            "name=\"CatalogObject.Editable\"",
            "name=\"CatalogObject.Shadow\"",
            1,
        );
        assert_ne!(malformed, source, "fixture must corrupt GeneratedType");
        fs::write(&fixture.descriptor, malformed).unwrap();

        assert_event_source_info_validation_fails(
            &fixture,
            subscription,
            fixture.target.clone(),
            "GeneratedType",
        );
    }

    #[test]
    fn meta_info_event_source_dependency_scan_honors_an_expired_deadline() {
        let fixture = Fixture::new("event-source-info-deadline");
        let subscription = add_object_event_subscription(&fixture, "CatalogEvents");
        let cancellation = CancellationToken::new();
        let resolved = resolve_typed_metadata_object(
            "main",
            &subscription,
            "info",
            &fixture.context,
            &cancellation,
        )
        .unwrap();

        let (local, _) = read_typed_meta_info(
            &resolved,
            "main",
            &subscription,
            &fixture.context,
            ProviderDeadline::new(std::time::Instant::now() - std::time::Duration::from_millis(1)),
            &cancellation,
            &crate::infrastructure::support_state::WorkspaceSupportStateReader::new(
                &fixture.context,
            ),
        )
        .unwrap();

        assert!(local.diagnostics.iter().any(|diagnostic| {
            diagnostic.code == MetaDiagnosticCode::ProviderUnavailable
                && diagnostic.field.as_deref() == Some("relations.source")
                && diagnostic.message.contains("deadline")
        }));
    }

    #[test]
    fn typed_event_source_generated_dependencies_are_aggregated_validated_and_guarded() {
        let fixture = Fixture::new("event-source-dependencies");
        add_exported_event_handler(&fixture.root, &fixture.context);
        let cancellation = CancellationToken::new();
        MetadataOperations::prepare_mutation(
            &unica_metadata::request::MetadataRequest::Add(
                unica_metadata::request::MetaAddRequest {
                    source_set: "main".into(),
                    kind: MetadataKind::EventSubscription,
                    name: "CatalogEvents".into(),
                    operations: Vec::new(),
                    dry_run: false,
                },
            ),
            &fixture.context,
            &cancellation,
        )
        .unwrap()
        .publish(&cancellation)
        .unwrap();
        let subscription =
            MetadataAddress::parse_logical("EventSubscription.CatalogEvents").unwrap();
        let sources = vec![
            MetaEventSource::Object {
                metadata_path: fixture.target.clone(),
            },
            source_family(unica_metadata::EventSourceClass::CatalogObject),
        ];
        let request = unica_metadata::request::MetadataRequest::Edit(
            unica_metadata::request::MetaEditRequest {
                source_set: "main".into(),
                metadata_path: subscription.clone(),
                operations: vec![source_replace(sources.clone())],
                dry_run: false,
            },
        );

        let prepared =
            MetadataOperations::prepare_mutation(&request, &fixture.context, &cancellation)
                .unwrap();
        let dependency_count = prepared
            .validation_subject()
            .resources
            .iter()
            .filter(|resource| {
                matches!(
                    &resource.role,
                    unica_metadata::validation_subject::MetadataResourceRole::Dependency { target } if target == &fixture.target
                )
            })
            .count();
        assert_eq!(dependency_count, 1);
        assert!(prepared
            .validation_subject()
            .resources
            .iter()
            .any(|resource| {
                matches!(
                    &resource.role,
                    unica_metadata::validation_subject::MetadataResourceRole::Module { owner }
                        if owner.as_str() == "CommonModule.EventHandlers"
                )
            }));
        let validation = MetadataOperations::validate(
            prepared.validation_subject(),
            &fixture.context,
            &cancellation,
        );
        assert_eq!(
            validation.status,
            MetaValidationStatus::Passed,
            "{:?}",
            validation.diagnostics
        );
        prepared.publish(&cancellation).unwrap();
        let read = MetadataOperations::read_local(
            &unica_metadata::request::MetaInfoRequest {
                source_set: "main".into(),
                metadata_path: subscription.clone(),
                sections: Vec::new(),
                limit: 20,
            },
            &fixture.context,
            &cancellation,
            &crate::infrastructure::support_state::WorkspaceSupportStateReader::new(
                &fixture.context,
            ),
        )
        .unwrap();
        assert_eq!(read.local.relations.source, sources);
        let read_validation = MetadataOperations::validate_read(
            &read.validation_subject,
            &fixture.context,
            &cancellation,
        );
        assert_eq!(
            read_validation.status,
            MetaValidationStatus::Passed,
            "{:?}",
            read_validation.diagnostics
        );

        let subscription_before = fs::read(
            fixture
                .root
                .join("src/EventSubscriptions/CatalogEvents.xml"),
        )
        .unwrap();
        let noop = MetadataOperations::prepare_mutation(&request, &fixture.context, &cancellation)
            .unwrap();
        assert!(!noop.preview().changed);
        let mut external = fs::read(&fixture.descriptor).unwrap();
        external.extend_from_slice(b"\n");
        fs::write(&fixture.descriptor, &external).unwrap();
        let failure = match noop.publish(&cancellation) {
            Ok(_) => panic!("EventSubscription source dependency drift unexpectedly published"),
            Err(failure) => failure,
        };
        assert_eq!(
            failure.diagnostics[0].code,
            MetaDiagnosticCode::ConcurrentModification
        );
        assert_eq!(fs::read(&fixture.descriptor).unwrap(), external);
        assert_eq!(
            fs::read(
                fixture
                    .root
                    .join("src/EventSubscriptions/CatalogEvents.xml")
            )
            .unwrap(),
            subscription_before
        );
    }

    #[test]
    fn typed_event_source_rejects_collection_membership_drift_after_prepare() {
        let (root, prepared, descriptor, preimage) =
            prepared_event_subscription_source_change("event-source-membership-drift");
        let late = root.join("src/EventSubscriptions/Late.xml");
        let late_bytes = b"<concurrent/>";
        fs::write(&late, late_bytes).unwrap();

        let failure = match prepared.publish(&CancellationToken::new()) {
            Ok(_) => panic!("EventSubscription collection drift unexpectedly published"),
            Err(failure) => failure,
        };

        assert_eq!(
            failure.diagnostics[0].code,
            MetaDiagnosticCode::ConcurrentModification
        );
        assert_eq!(fs::read(descriptor).unwrap(), preimage);
        assert_eq!(fs::read(late).unwrap(), late_bytes);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn typed_event_source_rolls_back_for_collection_drift_during_commit() {
        let (root, prepared, descriptor, preimage) =
            prepared_event_subscription_source_change("event-source-membership-rollback");
        let late = root.join("src/EventSubscriptions/Late.xml");
        let late_for_hook = late.clone();
        let late_bytes = b"<concurrent/>";

        let result = with_before_commit_hook(
            move |_| fs::write(&late_for_hook, late_bytes).unwrap(),
            || prepared.publish(&CancellationToken::new()),
        );
        let failure = match result {
            Ok(_) => panic!("late EventSubscription collection drift unexpectedly published"),
            Err(failure) => failure,
        };

        assert_eq!(
            failure.diagnostics[0].code,
            MetaDiagnosticCode::ConcurrentModification
        );
        assert_eq!(fs::read(descriptor).unwrap(), preimage);
        assert_eq!(fs::read(late).unwrap(), late_bytes);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn typed_event_source_rejects_dependency_ancestor_symlink_after_prepare() {
        let fixture = Fixture::new("event-source-dependency-ancestor-symlink");
        add_exported_event_handler(&fixture.root, &fixture.context);
        let cancellation = CancellationToken::new();
        MetadataOperations::prepare_mutation(
            &unica_metadata::request::MetadataRequest::Add(
                unica_metadata::request::MetaAddRequest {
                    source_set: "main".into(),
                    kind: MetadataKind::EventSubscription,
                    name: "CatalogEvents".into(),
                    operations: Vec::new(),
                    dry_run: false,
                },
            ),
            &fixture.context,
            &cancellation,
        )
        .unwrap()
        .publish(&cancellation)
        .unwrap();
        let subscription =
            MetadataAddress::parse_logical("EventSubscription.CatalogEvents").unwrap();
        let request = unica_metadata::request::MetadataRequest::Edit(
            unica_metadata::request::MetaEditRequest {
                source_set: "main".into(),
                metadata_path: subscription,
                operations: vec![source_replace(vec![MetaEventSource::Object {
                    metadata_path: fixture.target.clone(),
                }])],
                dry_run: false,
            },
        );
        let prepared =
            MetadataOperations::prepare_mutation(&request, &fixture.context, &cancellation)
                .unwrap();
        let subscription_path = fixture
            .root
            .join("src/EventSubscriptions/CatalogEvents.xml");
        let subscription_before = fs::read(&subscription_path).unwrap();
        let dependency_before = fs::read(&fixture.descriptor).unwrap();
        let dependency_directory = fixture.root.join("src/Catalogs");
        let outside_directory = fixture.root.join("outside-catalogs");
        fs::rename(&dependency_directory, &outside_directory).unwrap();
        let link_result = unica_workspace::test_support::create_dir_symlink_for_test(
            &outside_directory,
            &dependency_directory,
        )
        .expect("symlink fixtures exist on Unix and Windows");
        if link_result.is_err() {
            fs::rename(&outside_directory, &dependency_directory).unwrap();
            unica_process::test_support::skip_without_host_capability(
                unica_process::test_support::HostCapability::Symlink,
                "creating a link fixture needs the symlink privilege",
            );
            return;
        }

        let failure = match prepared.publish(&cancellation) {
            Ok(_) => panic!("symlinked EventSubscription source dependency unexpectedly published"),
            Err(failure) => failure,
        };

        assert_eq!(
            failure.diagnostics[0].code,
            MetaDiagnosticCode::ConcurrentModification
        );
        assert_eq!(fs::read(subscription_path).unwrap(), subscription_before);
        assert_eq!(
            fs::read(outside_directory.join("Editable.xml")).unwrap(),
            dependency_before
        );
    }

    #[test]
    fn typed_event_source_rejects_handler_module_ancestor_symlink_after_prepare() {
        let fixture = Fixture::new("event-handler-module-ancestor-symlink");
        add_exported_event_handler(&fixture.root, &fixture.context);
        let cancellation = CancellationToken::new();
        MetadataOperations::prepare_mutation(
            &unica_metadata::request::MetadataRequest::Add(
                unica_metadata::request::MetaAddRequest {
                    source_set: "main".into(),
                    kind: MetadataKind::EventSubscription,
                    name: "Events".into(),
                    operations: Vec::new(),
                    dry_run: false,
                },
            ),
            &fixture.context,
            &cancellation,
        )
        .unwrap()
        .publish(&cancellation)
        .unwrap();
        let subscription = MetadataAddress::parse_logical("EventSubscription.Events").unwrap();
        let request = unica_metadata::request::MetadataRequest::Edit(
            unica_metadata::request::MetaEditRequest {
                source_set: "main".into(),
                metadata_path: subscription,
                operations: vec![source_replace(vec![source_family(
                    unica_metadata::EventSourceClass::CatalogObject,
                )])],
                dry_run: false,
            },
        );
        let prepared =
            MetadataOperations::prepare_mutation(&request, &fixture.context, &cancellation)
                .unwrap();
        let subscription_path = fixture.root.join("src/EventSubscriptions/Events.xml");
        let subscription_before = fs::read(&subscription_path).unwrap();
        let extension_directory = fixture.root.join("src/CommonModules/EventHandlers/Ext");
        let outside_directory = fixture.root.join("outside-handler-ext");
        fs::rename(&extension_directory, &outside_directory).unwrap();
        let link_result = unica_workspace::test_support::create_dir_symlink_for_test(
            &outside_directory,
            &extension_directory,
        )
        .expect("symlink fixtures exist on Unix and Windows");
        if link_result.is_err() {
            fs::rename(&outside_directory, &extension_directory).unwrap();
            unica_process::test_support::skip_without_host_capability(
                unica_process::test_support::HostCapability::Symlink,
                "creating a link fixture needs the symlink privilege",
            );
            return;
        }

        let failure = match prepared.publish(&cancellation) {
            Ok(_) => panic!("symlinked EventSubscription handler module unexpectedly published"),
            Err(failure) => failure,
        };

        assert_eq!(
            failure.diagnostics[0].code,
            MetaDiagnosticCode::ConcurrentModification
        );
        assert_eq!(fs::read(subscription_path).unwrap(), subscription_before);
        assert_eq!(
            fs::read(outside_directory.join("Module.bsl")).unwrap(),
            b"Procedure OnEvent(Source, Cancel) Export\nEndProcedure\n"
        );
    }

    #[test]
    fn typed_event_source_rejects_generated_type_descriptor_mismatch() {
        let fixture = Fixture::new("event-source-generated-type-mismatch");
        add_exported_event_handler(&fixture.root, &fixture.context);
        let cancellation = CancellationToken::new();
        MetadataOperations::prepare_mutation(
            &unica_metadata::request::MetadataRequest::Add(
                unica_metadata::request::MetaAddRequest {
                    source_set: "main".into(),
                    kind: MetadataKind::EventSubscription,
                    name: "CatalogEvents".into(),
                    operations: Vec::new(),
                    dry_run: false,
                },
            ),
            &fixture.context,
            &cancellation,
        )
        .unwrap()
        .publish(&cancellation)
        .unwrap();
        let mut catalog = String::from_utf8(fs::read(&fixture.descriptor).unwrap()).unwrap();
        assert_eq!(
            catalog.matches("name=\"CatalogObject.Editable\"").count(),
            1
        );
        catalog = catalog.replacen(
            "name=\"CatalogObject.Editable\"",
            "name=\"CatalogObject.Shadow\"",
            1,
        );
        fs::write(&fixture.descriptor, catalog.as_bytes()).unwrap();
        let subscription =
            MetadataAddress::parse_logical("EventSubscription.CatalogEvents").unwrap();
        let request = unica_metadata::request::MetadataRequest::Edit(
            unica_metadata::request::MetaEditRequest {
                source_set: "main".into(),
                metadata_path: subscription,
                operations: vec![source_replace(vec![MetaEventSource::Object {
                    metadata_path: fixture.target.clone(),
                }])],
                dry_run: false,
            },
        );

        let failure =
            match MetadataOperations::prepare_mutation(&request, &fixture.context, &cancellation) {
                Ok(_) => panic!("mismatched EventSubscription GeneratedType unexpectedly prepared"),
                Err(failure) => failure,
            };
        assert_eq!(
            failure.diagnostics[0].code,
            MetaDiagnosticCode::ValidationFailed
        );
        assert!(failure.diagnostics[0]
            .message
            .contains("exactly one GeneratedType"));
    }

    #[test]
    fn typed_event_source_obeys_profile_support_and_atomic_rollback_guards() {
        let fixture = Fixture::new("event-source-guards-rollback");
        add_exported_event_handler(&fixture.root, &fixture.context);
        let cancellation = CancellationToken::new();
        MetadataOperations::prepare_mutation(
            &unica_metadata::request::MetadataRequest::Add(
                unica_metadata::request::MetaAddRequest {
                    source_set: "main".into(),
                    kind: MetadataKind::EventSubscription,
                    name: "GuardedEvents".into(),
                    operations: Vec::new(),
                    dry_run: false,
                },
            ),
            &fixture.context,
            &cancellation,
        )
        .unwrap()
        .publish(&cancellation)
        .unwrap();
        let subscription =
            MetadataAddress::parse_logical("EventSubscription.GuardedEvents").unwrap();
        let request = unica_metadata::request::MetadataRequest::Edit(
            unica_metadata::request::MetaEditRequest {
                source_set: "main".into(),
                metadata_path: subscription,
                operations: vec![source_replace(vec![source_family(
                    unica_metadata::EventSourceClass::CatalogObject,
                )])],
                dry_run: false,
            },
        );
        let descriptor = fixture
            .root
            .join("src/EventSubscriptions/GuardedEvents.xml");
        let descriptor_preimage = fs::read(&descriptor).unwrap();

        let unsupported = String::from_utf8(descriptor_preimage.clone())
            .unwrap()
            .replacen("version=\"2.20\"", "version=\"2.19\"", 1);
        fs::write(&descriptor, unsupported.as_bytes()).unwrap();
        let failure =
            match MetadataOperations::prepare_mutation(&request, &fixture.context, &cancellation) {
                Ok(_) => panic!("unsupported EventSubscription source unexpectedly prepared"),
                Err(failure) => failure,
            };
        assert_eq!(
            failure.diagnostics[0].code,
            MetaDiagnosticCode::CapabilityUnavailable
        );
        assert_eq!(fs::read(&descriptor).unwrap(), unsupported.as_bytes());
        fs::write(&descriptor, &descriptor_preimage).unwrap();

        let support = fixture.root.join("src/Ext/ParentConfigurations.bin");
        fs::create_dir_all(support.parent().unwrap()).unwrap();
        fs::write(
            &support,
            concat!(
                "\u{feff}{6,1,1,dddddddd-dddd-dddd-dddd-dddddddddddd,0,",
                "eeeeeeee-eeee-eeee-eeee-eeeeeeeeeeee,\"1.0\",\"Vendor\",",
                "\"VendorConf\",0,0,0}"
            ),
        )
        .unwrap();
        let failure =
            match MetadataOperations::prepare_mutation(&request, &fixture.context, &cancellation) {
                Ok(_) => panic!("support-locked EventSubscription source unexpectedly prepared"),
                Err(failure) => failure,
            };
        assert_eq!(
            failure.diagnostics[0].code,
            MetaDiagnosticCode::SupportLocked
        );
        assert_eq!(fs::read(&descriptor).unwrap(), descriptor_preimage);
        fs::remove_file(support).unwrap();

        let guarded_paths = [
            descriptor.clone(),
            fixture.owner.clone(),
            fixture.root.join("src/CommonModules/EventHandlers.xml"),
            fixture
                .root
                .join("src/CommonModules/EventHandlers/Ext/Module.bsl"),
        ];
        let preimages = guarded_paths
            .iter()
            .map(|path| fs::read(path).unwrap())
            .collect::<Vec<_>>();
        let prepared =
            MetadataOperations::prepare_mutation(&request, &fixture.context, &cancellation)
                .unwrap();
        let failure = match with_commit_failpoint(CommitFailpoint::AfterObjectFiles, || {
            prepared.publish(&cancellation)
        }) {
            Ok(_) => panic!("EventSubscription source rollback failpoint unexpectedly published"),
            Err(failure) => failure,
        };
        assert_eq!(
            failure.diagnostics[0].code,
            MetaDiagnosticCode::ProviderUnavailable
        );
        for (path, preimage) in guarded_paths.iter().zip(preimages) {
            assert_eq!(fs::read(path).unwrap(), preimage, "{}", path.display());
        }
    }

    /// Применённая квитанция называет затронутые файлы, а
    /// предпросмотр несёт те же пути как план — сверка без обхода каталога.
    /// Полнота проверяется по каждому каналу: `changes`, `artifacts` и
    /// типизированный `changedPaths` обязаны нести весь набор путей и в
    /// предпросмотре, и в применении.
    #[test]
    fn typed_add_receipt_names_created_files_and_preview_plans_them() {
        const EXPECTED_PATHS: [&str; 3] = [
            "CommonModules/ReceiptModule.xml",
            "CommonModules/ReceiptModule/Ext/Module.bsl",
            "Configuration.xml",
        ];

        let fixture = Fixture::new("receipt-paths");
        let application = UnicaApplication::with_ports(Arc::new(FixedWorkspaceApplicationPorts {
            context: fixture.context.clone(),
            inner: InfrastructureApplicationPorts::new(),
        }));
        let args = |dry_run: bool| {
            Map::from_iter([
                ("sourceSet".to_string(), json!("main")),
                ("kind".to_string(), json!("CommonModule")),
                ("name".to_string(), json!("ReceiptModule")),
                ("dryRun".to_string(), json!(dry_run)),
            ])
        };
        let assert_receipt_channels = |result: &crate::application::OperationResult,
                                       label: &str| {
            let changes = result.changes.join("\n");
            let data = result.data.as_ref().expect("typed data");
            let changed_paths = serde_json::to_string(&data["changedPaths"]).unwrap();
            for expected in EXPECTED_PATHS {
                assert!(
                    changes.contains(expected),
                    "{label}: changes must name {expected}: {changes}"
                );
                assert!(
                    result
                        .artifacts
                        .iter()
                        .any(|artifact| artifact.contains(expected)),
                    "{label}: artifacts must name {expected}: {:?}",
                    result.artifacts
                );
                assert!(
                    changed_paths.contains(expected),
                    "{label}: changedPaths must name {expected}: {changed_paths}"
                );
            }
            assert!(
                !changes.contains(fixture.root.to_str().unwrap()),
                "{label}: receipt paths must stay workspace-relative: {changes}"
            );
        };

        let preview = application
            .call_tool("unica.meta.add", &args(true))
            .unwrap();
        assert!(preview.ok, "{:?}", preview.errors);
        assert_receipt_channels(&preview, "preview");
        assert!(
            preview
                .changes
                .iter()
                .all(|line| line.starts_with("would ")),
            "preview states a plan: {:?}",
            preview.changes
        );
        assert!(!fixture
            .root
            .join("src/CommonModules/ReceiptModule.xml")
            .exists());

        let applied = application
            .call_tool("unica.meta.add", &args(false))
            .unwrap();
        assert!(applied.ok, "{:?}", applied.errors);
        assert_receipt_channels(&applied, "applied");
        assert!(
            applied
                .changes
                .iter()
                .all(|line| !line.starts_with("would ")),
            "applied receipt states facts: {:?}",
            applied.changes
        );
        assert_eq!(
            preview.artifacts, applied.artifacts,
            "preview plans exactly the paths apply touches"
        );
    }

    #[test]
    fn typed_edit_preview_bytes_equal_the_applied_post_image() {
        let fixture = Fixture::new("preview-apply");
        let cancellation = CancellationToken::new();
        let request = fixture.edit("Comment", MetaPropertyValue::String("typed".into()));
        let prepared =
            MetadataOperations::prepare_mutation(&request, &fixture.context, &cancellation)
                .unwrap();
        let preview = prepared
            .validation_subject()
            .resources
            .iter()
            .find(|resource| {
                matches!(
                    resource.role,
                    unica_metadata::validation_subject::MetadataResourceRole::Descriptor
                )
            })
            .unwrap()
            .bytes
            .clone();
        let validation = MetadataOperations::validate(
            prepared.validation_subject(),
            &fixture.context,
            &cancellation,
        );
        assert_eq!(
            validation.status,
            unica_metadata::MetaValidationStatus::Passed,
            "{:?}",
            validation.diagnostics
        );

        prepared.publish(&cancellation).unwrap();

        assert_eq!(fs::read(&fixture.descriptor).unwrap(), preview);
    }

    /// rule: INV.SOURCE.MUTATION-PREVIEW-VALIDATION
    #[test]
    fn legacy_metadata_edit_refuses_invalid_native_web_service_postimages_in_both_modes() {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path().canonicalize().unwrap();
        let source = root.join("src");
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures");
        crate::infrastructure::test_fixtures::copy_tree(
            &fixtures.join("formats/platform_xml/2.20/all_kinds/src"),
            &source,
        );
        fs::copy(
            fixtures.join("acceptance/workspace-all-kinds/v8project.yaml"),
            root.join("v8project.yaml"),
        )
        .unwrap();
        let application = UnicaApplication::with_ports(Arc::new(FixedWorkspaceApplicationPorts {
            context: WorkspaceContext {
                cwd: root.clone(),
                cache_root: root.join(".build/unica"),
                workspace_root: root,
                workspace_epoch: 0,
            },
            inner: InfrastructureApplicationPorts::new(),
        }));
        let target = "WebService.ОбменДанными";
        let before = unica_workspace::test_support::tree_snapshot(&source);
        let edit = |dry_run, operations| {
            application
                .call_tool(
                    "unica.meta.edit",
                    &Map::from_iter([
                        ("sourceSet".to_string(), json!("main")),
                        ("metadataPath".to_string(), json!(target)),
                        ("operations".to_string(), operations),
                        ("dryRun".to_string(), json!(dry_run)),
                    ]),
                )
                .unwrap()
        };
        let clear_namespace = json!({"op":"setProperties","values":{"Namespace":"   "}});

        for dry_run in [true, false] {
            let refused = edit(dry_run, json!([clear_namespace]));
            assert!(!refused.ok, "{refused:?}");
            assert!(
                refused.changes.is_empty() && refused.artifacts.is_empty(),
                "{refused:?}"
            );
            let diagnostics = refused.diagnostics.unwrap();
            assert_eq!(diagnostics[0]["code"], "validation_failed", "{diagnostics}");
            assert_eq!(diagnostics[0]["metadataPath"], target, "{diagnostics}");
            assert!(
                diagnostics[0]["message"]
                    .as_str()
                    .unwrap()
                    .contains("Empty name space"),
                "{diagnostics}"
            );
            assert_eq!(
                unica_workspace::test_support::tree_snapshot(&source),
                before
            );
        }

        let repaired = edit(
            true,
            json!([
                clear_namespace,
                {"op":"setProperties","values":{"Namespace":"urn:example:exchange:verified"}},
            ]),
        );
        assert!(repaired.ok, "{repaired:?}");
        let preview = repaired.data.unwrap();
        assert_eq!(preview["validation"]["status"], "passed", "{preview}");
        assert_eq!(
            unica_workspace::test_support::tree_snapshot(&source),
            before
        );
    }

    fn help_parity_form_xml() -> Vec<u8> {
        br#"<?xml version="1.0" encoding="UTF-8"?>
<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.20">
  <Form uuid="dddddddd-dddd-dddd-dddd-dddddddddddd">
    <Properties>
      <Name>ItemForm</Name>
      <FormType>Managed</FormType>
    </Properties>
  </Form>
</MetaDataObject>"#
            .to_vec()
    }

    fn add_help_owner(fixture: &Fixture, name: &str) {
        let cancellation = CancellationToken::new();
        MetadataOperations::prepare_mutation(
            &unica_metadata::request::MetadataRequest::Add(
                unica_metadata::request::MetaAddRequest {
                    source_set: "main".into(),
                    kind: MetadataKind::Catalog,
                    name: name.into(),
                    operations: Vec::new(),
                    dry_run: false,
                },
            ),
            &fixture.context,
            &cancellation,
        )
        .unwrap()
        .publish(&cancellation)
        .unwrap();
        let owner_dir = fixture.root.join(format!("src/Catalogs/{name}"));
        fs::create_dir_all(owner_dir.join("Ext")).unwrap();
        fs::create_dir_all(owner_dir.join("Forms")).unwrap();
        fs::write(owner_dir.join("Forms/ItemForm.xml"), help_parity_form_xml()).unwrap();
    }

    fn fixture_application(fixture: &Fixture) -> UnicaApplication {
        UnicaApplication::with_ports(Arc::new(FixedWorkspaceApplicationPorts {
            context: fixture.context.clone(),
            inner: InfrastructureApplicationPorts::new(),
        }))
    }

    fn legacy_exchange_plan_operations(distributed: Option<bool>) -> serde_json::Value {
        let include = json!({
            "op": "setProperties", "values": {"IncludeConfigurationExtensions": true}
        });
        if let Some(distributed) = distributed {
            json!([include, {
                "op": "setProperties", "values": {"DistributedInfoBase": distributed}
            }])
        } else {
            json!([include])
        }
    }

    /// rule: INV.SOURCE.OBJECT-INTEGRITY-AT-PUBLICATION
    /// rule: INV.SOURCE.MUTATION-PREVIEW-VALIDATION
    #[test]
    fn legacy_exchange_plan_add_checks_pair_before_publication() {
        let fixture = Fixture::new("exchange-flags-add");
        let application = fixture_application(&fixture);
        let descriptor = fixture.root.join("src/ExchangePlans/Probe.xml");
        let configuration = fs::read(&fixture.owner).unwrap();
        let args = |dry_run, distributed| {
            Map::from_iter([
                ("sourceSet".to_string(), json!("main")),
                ("kind".to_string(), json!("ExchangePlan")),
                ("name".to_string(), json!("Probe")),
                ("dryRun".to_string(), json!(dry_run)),
                (
                    "operations".to_string(),
                    legacy_exchange_plan_operations(distributed),
                ),
            ])
        };

        for dry_run in [true, false] {
            let result = application
                .call_tool("unica.meta.add", &args(dry_run, None))
                .unwrap();
            assert!(!result.ok, "incompatible pair was accepted: {result:?}");
            assert!(
                format!("{result:?}").contains("can be true only when DistributedInfoBase is true")
            );
            assert!(!descriptor.exists());
            assert_eq!(fs::read(&fixture.owner).unwrap(), configuration);
        }
        let result = application
            .call_tool("unica.meta.add", &args(false, Some(true)))
            .unwrap();
        assert!(result.ok, "{result:?}");
        let image = fs::read_to_string(&descriptor).unwrap();
        assert!(image.contains("<DistributedInfoBase>true</DistributedInfoBase>"));
        assert!(
            image.contains("<IncludeConfigurationExtensions>true</IncludeConfigurationExtensions>")
        );
    }

    /// rule: INV.SOURCE.OBJECT-INTEGRITY-AT-PUBLICATION
    /// rule: INV.SOURCE.MUTATION-PREVIEW-VALIDATION
    #[test]
    fn legacy_exchange_plan_edit_checks_pair_before_publication() {
        let fixture = Fixture::new("exchange-flags-edit");
        fixture.add_object(MetadataKind::ExchangePlan, "Probe");
        let application = fixture_application(&fixture);
        let descriptor = fixture.root.join("src/ExchangePlans/Probe.xml");
        let original = fs::read(&descriptor).unwrap();
        let args = |dry_run, distributed| {
            Map::from_iter([
                ("sourceSet".to_string(), json!("main")),
                ("metadataPath".to_string(), json!("ExchangePlan.Probe")),
                ("dryRun".to_string(), json!(dry_run)),
                (
                    "operations".to_string(),
                    legacy_exchange_plan_operations(distributed),
                ),
            ])
        };

        for dry_run in [true, false] {
            let result = application
                .call_tool("unica.meta.edit", &args(dry_run, None))
                .unwrap();
            assert!(!result.ok, "incompatible pair was accepted: {result:?}");
            assert!(
                format!("{result:?}").contains("can be true only when DistributedInfoBase is true")
            );
            assert_eq!(fs::read(&descriptor).unwrap(), original);
        }
        let result = application
            .call_tool("unica.meta.edit", &args(false, Some(true)))
            .unwrap();
        assert!(result.ok, "{result:?}");
        let image = fs::read_to_string(&descriptor).unwrap();
        assert!(image.contains("<DistributedInfoBase>true</DistributedInfoBase>"));
        assert!(
            image.contains("<IncludeConfigurationExtensions>true</IncludeConfigurationExtensions>")
        );
    }

    /// `addHelp` writes Help.xml and the language page from the help
    /// generators, and the owner's form gains the IncludeHelpInContents flip.
    #[test]
    fn typed_add_help_writes_the_help_files_and_flips_the_form_flag() {
        let fixture = Fixture::new("add-help-parity");
        add_help_owner(&fixture, "Typed");
        let application = fixture_application(&fixture);

        let typed = application
            .call_tool(
                "unica.meta.edit",
                &Map::from_iter([
                    ("sourceSet".to_string(), json!("main")),
                    ("metadataPath".to_string(), json!("Catalog.Typed")),
                    ("operations".to_string(), json!([{"op": "addHelp"}])),
                    ("dryRun".to_string(), json!(false)),
                ]),
            )
            .unwrap();
        assert!(typed.ok, "{:?}", typed.errors);

        let typed_dir = fixture.root.join("src/Catalogs/Typed");
        let expected_help = {
            let mut bytes = b"\xef\xbb\xbf".to_vec();
            bytes.extend_from_slice(
                unica_metadata_designer::help::help_metadata_xml(
                    "ru",
                    unica_source_designer::format_profile::ACTIVE_FORMAT_PROFILE.export_format,
                )
                .as_bytes(),
            );
            bytes
        };
        assert_eq!(
            fs::read(typed_dir.join("Ext/Help.xml")).unwrap(),
            expected_help
        );
        let page = fs::read_to_string(typed_dir.join("Ext/Help/ru.html")).unwrap();
        assert!(page.contains("<h1>Typed</h1>"), "{page}");
        assert!(
            page.contains("v8help://service_book/service_style"),
            "{page}"
        );
        assert!(fs::read_to_string(typed_dir.join("Forms/ItemForm.xml"))
            .unwrap()
            .contains("<IncludeHelpInContents>false</IncludeHelpInContents>"));
    }

    /// ADR-0072: addHelp is create-only — a repeat is that operation's
    /// rejection and no staged byte survives it.
    #[test]
    fn typed_add_help_is_create_only() {
        let fixture = Fixture::new("add-help-create-only");
        add_help_owner(&fixture, "Once");
        let application = fixture_application(&fixture);
        let args = Map::from_iter([
            ("sourceSet".to_string(), json!("main")),
            ("metadataPath".to_string(), json!("Catalog.Once")),
            ("operations".to_string(), json!([{"op": "addHelp"}])),
            ("dryRun".to_string(), json!(false)),
        ]);
        let first = application.call_tool("unica.meta.edit", &args).unwrap();
        assert!(first.ok, "{:?}", first.errors);
        let owner_dir = fixture.root.join("src/Catalogs/Once");
        let help_before = fs::read(owner_dir.join("Ext/Help.xml")).unwrap();
        let form_before = fs::read(owner_dir.join("Forms/ItemForm.xml")).unwrap();

        let second = application.call_tool("unica.meta.edit", &args).unwrap();
        assert!(!second.ok, "{:?}", second);
        assert!(
            format!("{:?}", second).contains("alreadyExists")
                || format!("{:?}", second).contains("already exists"),
            "{:?}",
            second
        );
        assert_eq!(
            fs::read(owner_dir.join("Ext/Help.xml")).unwrap(),
            help_before
        );
        assert_eq!(
            fs::read(owner_dir.join("Forms/ItemForm.xml")).unwrap(),
            form_before
        );
    }

    /// ADR-0072: the default preview plans the facet without writing a byte.
    #[test]
    fn typed_add_help_preview_writes_nothing() {
        let fixture = Fixture::new("add-help-preview");
        add_help_owner(&fixture, "Draft");
        let application = fixture_application(&fixture);
        let preview = application
            .call_tool(
                "unica.meta.edit",
                &Map::from_iter([
                    ("sourceSet".to_string(), json!("main")),
                    ("metadataPath".to_string(), json!("Catalog.Draft")),
                    (
                        "operations".to_string(),
                        json!([{"op": "addHelp", "lang": "en"}]),
                    ),
                ]),
            )
            .unwrap();
        assert!(preview.ok, "{:?}", preview.errors);
        let data = preview.data.as_ref().expect("typed preview data");
        assert_eq!(data["changed"], true);
        assert!(
            serde_json::to_string(&data["publicationPlan"])
                .unwrap()
                .contains("help"),
            "{:?}",
            data["publicationPlan"]
        );
        let owner_dir = fixture.root.join("src/Catalogs/Draft");
        assert!(!owner_dir.join("Ext/Help.xml").exists());
        assert!(!owner_dir.join("Ext/Help/en.html").exists());
        assert!(!fs::read_to_string(owner_dir.join("Forms/ItemForm.xml"))
            .unwrap()
            .contains("IncludeHelpInContents"));
    }

    /// ADR-0072: `meta.edit add templates` покрывает все пять видов
    /// макета, которые принимал снимаемый `template.add`; вид по умолчанию —
    /// прежний SpreadsheetDocument, неизвестный вид отклоняется до записи.
    #[test]
    fn typed_template_add_covers_every_template_kind() {
        let fixture = Fixture::new("template-kinds");
        let application = fixture_application(&fixture);
        let add_template = |element: serde_json::Value| {
            application.call_tool(
                "unica.meta.edit",
                &Map::from_iter([
                    ("sourceSet".to_string(), json!("main")),
                    ("metadataPath".to_string(), json!("Catalog.Editable")),
                    (
                        "operations".to_string(),
                        json!([{
                            "op": "add",
                            "collection": "templates",
                            "elements": [element]
                        }]),
                    ),
                    ("dryRun".to_string(), json!(false)),
                ]),
            )
        };
        let templates_dir = fixture.root.join("src/Catalogs/Editable/Templates");
        for (kind, primary) in [
            ("HTMLDocument", "Ext/Template.xml"),
            ("TextDocument", "Ext/Template.txt"),
            ("SpreadsheetDocument", "Ext/Template.xml"),
            ("BinaryData", "Ext/Template.bin"),
            ("DataCompositionSchema", "Ext/Template.xml"),
        ] {
            let name = format!("Template{kind}");
            let applied = add_template(json!({"name": name, "templateType": kind})).unwrap();
            assert!(applied.ok, "{kind}: {:?}", applied.errors);
            let descriptor = fs::read_to_string(templates_dir.join(format!("{name}.xml"))).unwrap();
            assert!(
                descriptor.contains(&format!("<TemplateType>{kind}</TemplateType>")),
                "{kind}: {descriptor}"
            );
            assert!(
                templates_dir.join(&name).join(primary).exists(),
                "{kind}: primary payload missing"
            );
            let owner = fs::read_to_string(&fixture.descriptor).unwrap();
            assert!(
                owner.contains(&format!("<Template>{name}</Template>")),
                "{kind}: owner must register the template by name: {owner}"
            );
            assert!(
                !owner.contains("<Template uuid="),
                "{kind}: owner must not inline a template descriptor: {owner}"
            );
        }

        let defaulted = add_template(json!({"name": "TemplateDefault"})).unwrap();
        assert!(defaulted.ok, "{:?}", defaulted.errors);
        assert!(
            fs::read_to_string(templates_dir.join("TemplateDefault.xml"))
                .unwrap()
                .contains("<TemplateType>SpreadsheetDocument</TemplateType>"),
        );

        let unknown = add_template(json!({"name": "TemplateBad", "templateType": "Picture"}));
        assert!(
            unknown.is_err() || !unknown.unwrap().ok,
            "unsupported template kind must be rejected"
        );
        assert!(!templates_dir.join("TemplateBad.xml").exists());
    }

    #[test]
    fn typed_resource_append_and_position_after_preserve_the_source_format() {
        let fixture = Fixture::new("resource-preview-apply-source-format");
        let first_resource = MetaEditOperation::add(
            MetaCollection::Resources,
            None,
            vec![MetaElementInput::named("First")],
        )
        .unwrap();
        let target = fixture.add_object_with_operations(
            MetadataKind::InformationRegister,
            "Facts",
            vec![first_resource],
        );
        let descriptor = fixture.root.join("src/InformationRegisters/Facts.xml");
        let generated = fs::read(&descriptor).unwrap();
        let source_without_bom = generated
            .strip_prefix(b"\xef\xbb\xbf")
            .expect("generated descriptor has one UTF-8 BOM");
        assert!(!source_without_bom.starts_with(b"\xef\xbb\xbf"));
        let source = String::from_utf8(source_without_bom.to_vec())
            .unwrap()
            .replacen("<Comment/>", "<Comment>First&#13;Second</Comment>", 1);
        let source = source
            .trim_end_matches(['\r', '\n'])
            .replace("\r\n", "\n")
            .replace('\r', "\n")
            .replace('\n', "\r\n");
        let mut source_bytes = Vec::with_capacity(source.len() + 3);
        source_bytes.extend_from_slice(b"\xef\xbb\xbf");
        source_bytes.extend_from_slice(source.as_bytes());
        fs::write(&descriptor, &source_bytes).unwrap();

        let application = UnicaApplication::with_ports(Arc::new(FixedWorkspaceApplicationPorts {
            context: fixture.context.clone(),
            inner: InfrastructureApplicationPorts::new(),
        }));
        let dry_run_args = Map::from_iter([
            ("sourceSet".to_string(), json!("main")),
            ("metadataPath".to_string(), json!(target.as_str())),
            (
                "operations".to_string(),
                json!([{
                    "op": "add",
                    "collection": "resources",
                    "elements": [{"name": "Last"}]
                }, {
                    "op": "add",
                    "collection": "resources",
                    "elements": [{
                        "name": "Second",
                        "position": {"after": "First"}
                    }]
                }]),
            ),
            ("dryRun".to_string(), json!(true)),
        ]);
        let dry_run = application
            .call_tool("unica.meta.edit", &dry_run_args)
            .unwrap();
        assert!(dry_run.ok, "{:?}", dry_run.errors);
        let dry_run_data = dry_run.data.as_ref().expect("typed preview data");
        assert_eq!(dry_run_data["changed"], true);
        assert_eq!(dry_run_data["validation"]["status"], "passed");
        assert_eq!(fs::read(&descriptor).unwrap(), source_bytes);

        let mut apply_args = dry_run_args;
        apply_args.insert("dryRun".to_string(), json!(false));
        let applied = application
            .call_tool("unica.meta.edit", &apply_args)
            .unwrap();
        assert!(applied.ok, "{:?}", applied.errors);
        assert_eq!(applied.data.as_ref().unwrap()["changed"], true);

        let updated = fs::read(&descriptor).unwrap();
        assert!(updated.starts_with(b"\xef\xbb\xbf"));
        assert!(!updated[3..].starts_with(b"\xef\xbb\xbf"));
        assert!(!updated.ends_with(b"\r\n"));
        let updated_text = std::str::from_utf8(&updated[3..]).unwrap();
        let without_crlf = updated_text.replace("\r\n", "");
        assert!(!without_crlf.contains(['\r', '\n']), "{updated_text}");
        assert!(
            updated_text.contains("<Comment>First&#13;Second</Comment>"),
            "{updated_text}"
        );
        assert!(!updated_text.contains("</Resource>&#13;"), "{updated_text}");
        let first = updated_text.find("<Name>First</Name>").unwrap();
        let second = updated_text.find("<Name>Second</Name>").unwrap();
        let last = updated_text.find("<Name>Last</Name>").unwrap();
        assert!(first < second && second < last, "{updated_text}");
    }

    #[test]
    fn typed_edit_rejects_both_mixed_eol_orders_before_preview_or_apply_side_effects() {
        fn mixed_eol_source(source: &[u8], first: &str, remaining: &str) -> Vec<u8> {
            let normalized = String::from_utf8(source.to_vec())
                .unwrap()
                .replace("\r\n", "\n")
                .replace('\r', "\n");
            let mut output = String::with_capacity(normalized.len() + 64);
            let mut line_ending_index = 0;
            for segment in normalized.split_inclusive('\n') {
                if let Some(body) = segment.strip_suffix('\n') {
                    output.push_str(body);
                    output.push_str(if line_ending_index == 0 {
                        first
                    } else {
                        remaining
                    });
                    line_ending_index += 1;
                } else {
                    output.push_str(segment);
                }
            }
            assert!(line_ending_index > 1, "fixture must contain multiple lines");
            output.into_bytes()
        }

        for (label, first, remaining) in [
            ("lf-then-crlf", "\n", "\r\n"),
            ("crlf-then-lf", "\r\n", "\n"),
        ] {
            let fixture = Fixture::new(label);
            let original = fs::read(&fixture.descriptor).unwrap();
            let mixed = mixed_eol_source(&original, first, remaining);
            let _cwd =
                unica_workspace::test_support::ProcessCwdGuard::enter(&fixture.root).unwrap();
            let application = crate::composition::testing::application();
            let mut observations = Vec::new();

            for dry_run in [true, false] {
                fs::write(&fixture.descriptor, &mixed).unwrap();
                let before = unica_workspace::test_support::tree_snapshot(&fixture.root);
                let result = application
                    .call_tool(
                        "unica.meta.edit",
                        &Map::from_iter([
                            ("sourceSet".to_string(), json!("main")),
                            ("metadataPath".to_string(), json!(fixture.target.as_str())),
                            (
                                "operations".to_string(),
                                json!([{
                                    "op": "setProperties",
                                    "values": {"Comment": "must not publish"}
                                }]),
                            ),
                            ("dryRun".to_string(), json!(dry_run)),
                        ]),
                    )
                    .expect("public typed meta.edit call");
                let after = unica_workspace::test_support::tree_snapshot(&fixture.root);
                observations.push((dry_run, result, before, after));
            }

            for (dry_run, result, before, after) in observations {
                assert!(
                    !result.ok,
                    "{label} dryRun={dry_run} unexpectedly succeeded"
                );
                assert_eq!(
                    result
                        .diagnostics
                        .as_ref()
                        .and_then(serde_json::Value::as_array)
                        .and_then(|items| items.first())
                        .and_then(|item| item.get("code"))
                        .and_then(serde_json::Value::as_str),
                    Some("validation_failed"),
                    "{label} dryRun={dry_run}: {:?}",
                    result.diagnostics
                );
                let message = result
                    .diagnostics
                    .as_ref()
                    .and_then(serde_json::Value::as_array)
                    .and_then(|items| items.first())
                    .and_then(|item| item.get("message"))
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default();
                assert!(
                    message.contains("metadata descriptor EOL policy failed")
                        && message.contains("mixed line endings"),
                    "{label} dryRun={dry_run}: {message}"
                );
                assert!(result.cache.events.is_empty(), "{label} dryRun={dry_run}");
                assert!(
                    result.cache.invalidated.is_empty(),
                    "{label} dryRun={dry_run}"
                );
                assert!(
                    result.cache.refreshed.is_empty(),
                    "{label} dryRun={dry_run}"
                );
                assert_eq!(after, before, "{label} dryRun={dry_run}");
            }
        }
    }

    #[test]
    fn typed_edit_preserves_uniform_eol_bom_and_terminal_newline_profiles() {
        fn uniform_source(
            source: &[u8],
            eol: &str,
            has_bom: bool,
            terminal_newline: bool,
        ) -> Vec<u8> {
            let normalized = String::from_utf8(source.to_vec())
                .unwrap()
                .trim_start_matches('\u{feff}')
                .replace("\r\n", "\n")
                .replace('\r', "\n");
            let normalized = normalized.trim_end_matches('\n').replace('\n', eol);
            let mut output = Vec::new();
            if has_bom {
                output.extend_from_slice(b"\xef\xbb\xbf");
            }
            output.extend_from_slice(normalized.as_bytes());
            if terminal_newline {
                output.extend_from_slice(eol.as_bytes());
            }
            output
        }

        for (eol_label, eol) in [("lf", "\n"), ("crlf", "\r\n"), ("cr", "\r")] {
            for (has_bom, terminal_newline) in
                [(false, false), (false, true), (true, false), (true, true)]
            {
                let label = format!(
                    "{eol_label}-{}-{}",
                    if has_bom { "bom" } else { "no-bom" },
                    if terminal_newline {
                        "terminal"
                    } else {
                        "no-terminal"
                    }
                );
                let fixture = Fixture::new(&label);
                let source = uniform_source(
                    &fs::read(&fixture.descriptor).unwrap(),
                    eol,
                    has_bom,
                    terminal_newline,
                );
                fs::write(&fixture.descriptor, &source).unwrap();
                let request = fixture.edit(
                    "Comment",
                    MetaPropertyValue::String("uniform source edit".into()),
                );
                let cancellation = CancellationToken::new();

                let prepared =
                    MetadataOperations::prepare_mutation(&request, &fixture.context, &cancellation)
                        .unwrap();
                let post_image = prepared
                    .validation_subject()
                    .resources
                    .iter()
                    .find(|resource| {
                        matches!(
                            resource.role,
                            unica_metadata::validation_subject::MetadataResourceRole::Descriptor
                        )
                    })
                    .unwrap()
                    .bytes
                    .clone();
                let body = if has_bom {
                    assert!(post_image.starts_with(b"\xef\xbb\xbf"), "{label}");
                    &post_image[3..]
                } else {
                    assert!(!post_image.starts_with(b"\xef\xbb\xbf"), "{label}");
                    post_image.as_slice()
                };
                let without_eol = body
                    .split(|byte| *byte == b'\n' || *byte == b'\r')
                    .collect::<Vec<_>>();
                assert!(without_eol.len() > 1, "{label}");
                match eol {
                    "\n" => assert!(!body.contains(&b'\r'), "{label}"),
                    "\r\n" => {
                        let stripped = body.windows(2).filter(|pair| *pair == b"\r\n").count();
                        assert_eq!(stripped, body.iter().filter(|byte| **byte == b'\n').count());
                        assert_eq!(stripped, body.iter().filter(|byte| **byte == b'\r').count());
                    }
                    "\r" => assert!(!body.contains(&b'\n'), "{label}"),
                    _ => unreachable!(),
                }
                assert_eq!(body.ends_with(eol.as_bytes()), terminal_newline, "{label}");

                prepared.publish(&cancellation).unwrap();
                assert_eq!(
                    fs::read(&fixture.descriptor).unwrap(),
                    post_image,
                    "{label}"
                );
            }
        }
    }

    #[test]
    fn typed_edit_uses_explicit_lf_policy_when_source_has_no_line_endings() {
        let synonym = regex::Regex::new("<Synonym>.*?</Synonym>").unwrap();
        for has_bom in [false, true] {
            let label = if has_bom {
                "no-eol-explicit-lf-bom"
            } else {
                "no-eol-explicit-lf-no-bom"
            };
            let fixture = Fixture::new(label);
            let normalized = String::from_utf8(fs::read(&fixture.descriptor).unwrap())
                .unwrap()
                .trim_start_matches('\u{feff}')
                .replace("\r\n", "")
                .replace(['\r', '\n'], "");
            // An existing synonym is edited in place; an empty one makes the
            // edit insert a multi-line block, whose line endings the explicit
            // policy decides.
            let normalized = synonym.replace(&normalized, "<Synonym/>").into_owned();
            let mut source = Vec::new();
            if has_bom {
                source.extend_from_slice(b"\xef\xbb\xbf");
            }
            source.extend_from_slice(normalized.as_bytes());
            fs::write(&fixture.descriptor, source).unwrap();
            let request = fixture.edit(
                "Synonym",
                MetaPropertyValue::String("explicit LF policy".into()),
            );
            let cancellation = CancellationToken::new();

            let prepared =
                MetadataOperations::prepare_mutation(&request, &fixture.context, &cancellation)
                    .unwrap();
            let post_image = prepared
                .validation_subject()
                .resources
                .iter()
                .find(|resource| {
                    matches!(
                        resource.role,
                        unica_metadata::validation_subject::MetadataResourceRole::Descriptor
                    )
                })
                .unwrap()
                .bytes
                .clone();

            assert_eq!(post_image.starts_with(b"\xef\xbb\xbf"), has_bom);
            let body = if has_bom {
                &post_image[3..]
            } else {
                post_image.as_slice()
            };
            assert!(body.contains(&b'\n'));
            assert!(!body.contains(&b'\r'));
            assert!(!body.ends_with(b"\n"));
            prepared.publish(&cancellation).unwrap();
            assert_eq!(fs::read(&fixture.descriptor).unwrap(), post_image);
        }
    }

    #[test]
    fn typed_edit_republishes_double_bom_preamble_as_single_bom() {
        // Патологическая двойная преамбула чинится до одной, и больше ничего
        // не сдвигается: пост-образ от двух-BOM источника побайтово равен
        // пост-образу той же правки над одно-BOM источником.
        let fixture = Fixture::new("double-bom");
        let body = String::from_utf8(fs::read(&fixture.descriptor).unwrap())
            .unwrap()
            .trim_start_matches('\u{feff}')
            .to_string();
        let cancellation = CancellationToken::new();

        let mut post_images = Vec::new();
        let mut prepared_double = None;
        for bom_count in [1usize, 2] {
            let mut source = Vec::new();
            for _ in 0..bom_count {
                source.extend_from_slice(b"\xef\xbb\xbf");
            }
            source.extend_from_slice(body.as_bytes());
            fs::write(&fixture.descriptor, source).unwrap();
            let request = fixture.edit(
                "Comment",
                MetaPropertyValue::String("single bom preamble".into()),
            );
            let prepared =
                MetadataOperations::prepare_mutation(&request, &fixture.context, &cancellation)
                    .unwrap();
            post_images.push(
                prepared
                    .validation_subject()
                    .resources
                    .iter()
                    .find(|resource| {
                        matches!(
                            resource.role,
                            unica_metadata::validation_subject::MetadataResourceRole::Descriptor
                        )
                    })
                    .unwrap()
                    .bytes
                    .clone(),
            );
            prepared_double = Some(prepared);
        }

        assert_eq!(post_images[0], post_images[1]);
        assert!(post_images[1].starts_with(b"\xef\xbb\xbf"));
        assert!(!post_images[1].starts_with(b"\xef\xbb\xbf\xef\xbb\xbf"));
        prepared_double.unwrap().publish(&cancellation).unwrap();
        assert_eq!(fs::read(&fixture.descriptor).unwrap(), post_images[1]);
    }

    #[test]
    fn typed_edit_semantic_noop_has_no_publication_plan_and_writes_nothing() {
        let fixture = Fixture::new("noop");
        let cancellation = CancellationToken::new();
        let before = fs::read(&fixture.descriptor).unwrap();
        let request = fixture.edit("Comment", MetaPropertyValue::String(String::new()));
        let prepared =
            MetadataOperations::prepare_mutation(&request, &fixture.context, &cancellation)
                .unwrap();

        assert!(!prepared.preview().changed);
        assert!(prepared.preview().publication_plan.is_empty());
        prepared.publish(&cancellation).unwrap();
        assert_eq!(fs::read(&fixture.descriptor).unwrap(), before);
    }

    #[test]
    fn ordinary_edit_validates_the_complete_unchanged_final_child_graph() {
        let fixture = Fixture::new("ordinary-edit-complete-child-graph");
        let cancellation = CancellationToken::new();
        // The add already registers the form by name, as the platform does.
        fixture.publish_form_add("Existing");
        let child_descriptor = fixture
            .root
            .join("src/Catalogs/Editable/Forms/Existing.xml");
        let child_content = fixture
            .root
            .join("src/Catalogs/Editable/Forms/Existing/Ext/Form.xml");
        let child_descriptor_before = fs::read(&child_descriptor).unwrap();
        let child_content_before = fs::read(&child_content).unwrap();
        let request = fixture.edit("Comment", MetaPropertyValue::String("changed".into()));

        let prepared =
            MetadataOperations::prepare_mutation(&request, &fixture.context, &cancellation)
                .unwrap();
        let validation = MetadataOperations::validate(
            prepared.validation_subject(),
            &fixture.context,
            &cancellation,
        );

        assert_eq!(
            validation.status,
            MetaValidationStatus::Passed,
            "{:?}",
            validation.diagnostics
        );
        assert!(prepared
            .validation_subject()
            .child_footprints
            .iter()
            .any(|footprint| {
                footprint.child.as_str() == "Catalog.Editable.Form.Existing"
                    && footprint.profile
                        == unica_metadata::validation_subject::MetadataChildProfile::Form
            }));
        assert!(prepared
            .preview()
            .publication_plan
            .iter()
            .all(|entry| entry.resource == MetaPublicationResource::Descriptor));

        prepared.publish(&cancellation).unwrap();

        assert_eq!(fs::read(child_descriptor).unwrap(), child_descriptor_before);
        assert_eq!(fs::read(child_content).unwrap(), child_content_before);
    }

    #[test]
    fn transient_typed_child_add_remove_preserves_preexisting_empty_collection_directory() {
        for (label, collection, directory) in [
            ("forms", MetaCollection::Forms, "Forms"),
            ("templates", MetaCollection::Templates, "Templates"),
            ("commands", MetaCollection::Commands, "Commands"),
        ] {
            let fixture = Fixture::new(&format!("empty-{label}-add-remove-noop"));
            let cancellation = CancellationToken::new();
            let collection_dir = fixture
                .root
                .join(format!("src/Catalogs/Editable/{directory}"));
            fs::create_dir_all(&collection_dir).unwrap();
            let owner_before = fs::read(&fixture.descriptor).unwrap();
            let request = fixture.typed_edit(vec![
                MetaEditOperation::add(
                    collection,
                    None,
                    vec![MetaElementInput::named("Transient")],
                )
                .unwrap(),
                MetaEditOperation::remove(collection, None, vec!["Transient".into()]).unwrap(),
            ]);

            let prepared =
                MetadataOperations::prepare_mutation(&request, &fixture.context, &cancellation)
                    .unwrap();

            assert!(!prepared.preview().changed, "{label}");
            assert!(prepared.preview().publication_plan.is_empty(), "{label}");
            assert!(
                prepared.validation_subject().child_footprints.is_empty(),
                "{label}"
            );
            let report = prepared.publish(&cancellation).unwrap();
            assert!(!report.data.changed, "{label}");
            assert!(report.data.publication_plan.is_empty(), "{label}");
            assert_eq!(
                fs::read(&fixture.descriptor).unwrap(),
                owner_before,
                "{label}"
            );
            assert!(collection_dir.is_dir(), "{label}");
            assert_eq!(fs::read_dir(&collection_dir).unwrap().count(), 0, "{label}");
        }
    }

    #[test]
    fn net_zero_child_sequences_restore_every_empty_childobjects_spelling_byte_exactly() {
        for (spelling_label, spelling) in [
            ("self-closing", "<ChildObjects/>"),
            ("expanded", "<ChildObjects></ChildObjects>"),
            ("whitespace-expanded", "<ChildObjects>\n\t\t</ChildObjects>"),
            (
                "comment-expanded",
                "<ChildObjects><!-- preserve me -->\n\t\t</ChildObjects>",
            ),
        ] {
            for (collection_label, collection, directory) in [
                ("forms", MetaCollection::Forms, "Forms"),
                ("templates", MetaCollection::Templates, "Templates"),
                ("commands", MetaCollection::Commands, "Commands"),
            ] {
                let fixture =
                    Fixture::new(&format!("net-zero-{spelling_label}-{collection_label}"));
                let cancellation = CancellationToken::new();
                // These authored spellings exercise an existing LF document.
                let source = String::from_utf8(fs::read(&fixture.descriptor).unwrap())
                    .unwrap()
                    .replace("\r\n", "\n");
                let source = source.replacen("<ChildObjects/>", spelling, 1);
                fs::write(&fixture.descriptor, source.as_bytes()).unwrap();
                let collection_dir = fixture
                    .root
                    .join(format!("src/Catalogs/Editable/{directory}"));
                fs::create_dir_all(&collection_dir).unwrap();
                let owner_before = fs::read(&fixture.descriptor).unwrap();
                let request = fixture.typed_edit(vec![
                    MetaEditOperation::add(
                        collection,
                        None,
                        vec![MetaElementInput::named("Transient")],
                    )
                    .unwrap(),
                    MetaEditOperation::update(
                        collection,
                        None,
                        vec![MetaElementUpdateInput {
                            name: "Transient".into(),
                            new_name: Some("Renamed".into()),
                            ..MetaElementUpdateInput::default()
                        }],
                    )
                    .unwrap(),
                    MetaEditOperation::remove(collection, None, vec!["Renamed".into()]).unwrap(),
                ]);

                let prepared =
                    MetadataOperations::prepare_mutation(&request, &fixture.context, &cancellation)
                        .unwrap();

                assert!(
                    !prepared.preview().changed,
                    "{spelling_label}/{collection_label}"
                );
                assert!(
                    prepared.preview().publication_plan.is_empty(),
                    "{spelling_label}/{collection_label}"
                );
                assert!(
                    prepared.validation_subject().child_footprints.is_empty(),
                    "{spelling_label}/{collection_label}"
                );
                let report = prepared.publish(&cancellation).unwrap();
                assert!(!report.data.changed, "{spelling_label}/{collection_label}");
                assert_eq!(
                    fs::read(&fixture.descriptor).unwrap(),
                    owner_before,
                    "{spelling_label}/{collection_label}"
                );
                assert!(collection_dir.is_dir());
                assert_eq!(fs::read_dir(collection_dir).unwrap().count(), 0);
            }
        }
    }

    #[test]
    fn empty_fragment_restoration_does_not_erase_property_or_unrelated_child_edits() {
        let fixture = Fixture::new("net-zero-child-with-property-edit");
        let cancellation = CancellationToken::new();
        // The literal source comment below belongs to an authored LF fixture.
        let source = String::from_utf8(fs::read(&fixture.descriptor).unwrap())
            .unwrap()
            .replace("\r\n", "\n")
            .replacen(
                "<ChildObjects/>",
                "<ChildObjects><!-- exact source comment -->\n\t\t</ChildObjects>",
                1,
            );
        fs::write(&fixture.descriptor, source.as_bytes()).unwrap();
        let request = fixture.typed_edit(vec![
            MetaEditOperation::SetProperties {
                values: MetaPropertyChanges::convert(
                    MetadataKind::Catalog,
                    vec![MetaPropertyInput::new(
                        "Comment",
                        MetaPropertyValue::String("real property edit".into()),
                    )],
                )
                .unwrap(),
            },
            MetaEditOperation::add(
                MetaCollection::Forms,
                None,
                vec![MetaElementInput::named("Transient")],
            )
            .unwrap(),
            MetaEditOperation::remove(MetaCollection::Forms, None, vec!["Transient".into()])
                .unwrap(),
        ]);
        let prepared =
            MetadataOperations::prepare_mutation(&request, &fixture.context, &cancellation)
                .unwrap();
        let descriptor_post_image = prepared
            .validation_subject()
            .resources
            .iter()
            .find(|resource| {
                matches!(
                    resource.role,
                    unica_metadata::validation_subject::MetadataResourceRole::Descriptor
                )
            })
            .unwrap()
            .bytes
            .clone();
        let post_image = String::from_utf8(descriptor_post_image.clone()).unwrap();
        assert!(prepared.preview().changed);
        assert!(post_image.contains("<Comment>real property edit</Comment>"));
        assert!(
            post_image.contains("<ChildObjects><!-- exact source comment -->\n\t\t</ChildObjects>")
        );
        assert!(prepared
            .preview()
            .publication_plan
            .iter()
            .all(|entry| entry.resource == MetaPublicationResource::Descriptor));
        prepared.publish(&cancellation).unwrap();
        assert_eq!(
            fs::read(&fixture.descriptor).unwrap(),
            descriptor_post_image
        );

        let retained = Fixture::new("net-zero-child-with-retained-child-edit");
        retained.publish_form_add("Stable");
        let request = retained.typed_edit(vec![
            MetaEditOperation::add(
                MetaCollection::Forms,
                None,
                vec![MetaElementInput::named("Transient")],
            )
            .unwrap(),
            MetaEditOperation::update(
                MetaCollection::Forms,
                None,
                vec![MetaElementUpdateInput {
                    name: "Stable".into(),
                    comment: Some("real child edit".into()),
                    ..MetaElementUpdateInput::default()
                }],
            )
            .unwrap(),
            MetaEditOperation::remove(MetaCollection::Forms, None, vec!["Transient".into()])
                .unwrap(),
        ]);
        let prepared =
            MetadataOperations::prepare_mutation(&request, &retained.context, &cancellation)
                .unwrap();
        assert!(prepared.preview().changed);
        assert!(prepared.preview().publication_plan.iter().any(|entry| {
            entry.resource == MetaPublicationResource::Form
                && entry.action == MetaPublicationAction::Update
                && entry
                    .metadata_path
                    .as_ref()
                    .is_some_and(|path| path.as_str() == "Catalog.Editable.Form.Stable")
        }));
        assert!(!prepared.preview().publication_plan.iter().any(|entry| {
            entry
                .metadata_path
                .as_ref()
                .is_some_and(|path| path.as_str().contains("Transient"))
        }));
        prepared.publish(&cancellation).unwrap();
        assert!(String::from_utf8(
            fs::read(retained.root.join("src/Catalogs/Editable/Forms/Stable.xml")).unwrap()
        )
        .unwrap()
        .contains("real child edit"));
    }

    #[test]
    pub(crate) fn typed_edit_concurrency_and_rollback_preserve_exact_external_or_preimage_bytes() {
        let fixture = Fixture::new("concurrency-rollback");
        let cancellation = CancellationToken::new();
        let request = fixture.edit("Comment", MetaPropertyValue::String("changed".into()));
        let prepared =
            MetadataOperations::prepare_mutation(&request, &fixture.context, &cancellation)
                .unwrap();
        let mut external = fs::read(&fixture.descriptor).unwrap();
        external.extend_from_slice(b"\n");
        fs::write(&fixture.descriptor, &external).unwrap();
        let failure = match prepared.publish(&cancellation) {
            Ok(_) => panic!("concurrent metadata edit unexpectedly published"),
            Err(failure) => failure,
        };
        assert_eq!(
            failure.diagnostics[0].code,
            MetaDiagnosticCode::ConcurrentModification
        );
        assert_eq!(fs::read(&fixture.descriptor).unwrap(), external);

        fs::write(&fixture.descriptor, &external[..external.len() - 1]).unwrap();
        let before = fs::read(&fixture.descriptor).unwrap();
        let prepared =
            MetadataOperations::prepare_mutation(&request, &fixture.context, &cancellation)
                .unwrap();
        let failure = match with_commit_failpoint(CommitFailpoint::AfterObjectFiles, || {
            prepared.publish(&cancellation)
        }) {
            Ok(_) => panic!("metadata edit failpoint unexpectedly published"),
            Err(failure) => failure,
        };
        assert_eq!(
            failure.diagnostics[0].code,
            MetaDiagnosticCode::ProviderUnavailable
        );
        assert_eq!(fs::read(&fixture.descriptor).unwrap(), before);

        let owner_before = fs::read(&fixture.owner).unwrap();
        let prepared =
            MetadataOperations::prepare_mutation(&request, &fixture.context, &cancellation)
                .unwrap();
        let mut owner_external = owner_before.clone();
        owner_external.extend_from_slice(b"\n");
        fs::write(&fixture.owner, &owner_external).unwrap();
        let failure = match prepared.publish(&cancellation) {
            Ok(_) => panic!("concurrent owner edit unexpectedly published"),
            Err(failure) => failure,
        };
        assert_eq!(
            failure.diagnostics[0].code,
            MetaDiagnosticCode::ConcurrentModification
        );
        assert_eq!(fs::read(&fixture.owner).unwrap(), owner_external);
        assert_eq!(fs::read(&fixture.descriptor).unwrap(), before);
    }

    #[test]
    fn typed_form_resource_creation_rolls_back_with_the_owner_descriptor() {
        let fixture = Fixture::new("form-resource-rollback");
        let cancellation = CancellationToken::new();
        let descriptor_before = fs::read(&fixture.descriptor).unwrap();
        let request = unica_metadata::request::MetadataRequest::Edit(
            unica_metadata::request::MetaEditRequest {
                source_set: "main".into(),
                metadata_path: fixture.target.clone(),
                operations: vec![MetaEditOperation::add(
                    MetaCollection::Forms,
                    None,
                    vec![MetaElementInput::named("ObjectForm")],
                )
                .unwrap()],
                dry_run: false,
            },
        );
        let prepared =
            MetadataOperations::prepare_mutation(&request, &fixture.context, &cancellation)
                .unwrap();

        let failure = match with_commit_failpoint(CommitFailpoint::AfterObjectFiles, || {
            prepared.publish(&cancellation)
        }) {
            Ok(_) => panic!("form child failpoint unexpectedly published"),
            Err(failure) => failure,
        };

        assert_eq!(
            failure.diagnostics[0].code,
            MetaDiagnosticCode::ProviderUnavailable
        );
        assert_eq!(fs::read(&fixture.descriptor).unwrap(), descriptor_before);
        assert!(!fixture
            .root
            .join("src/Catalogs/Editable/Forms/ObjectForm.xml")
            .exists());
        assert!(!fixture
            .root
            .join("src/Catalogs/Editable/Forms/ObjectForm")
            .exists());
    }

    fn ordinary_form_read_fixture() -> Fixture {
        // Управляемые формы `Ordinary` и `ManagedSibling`, добавленные писателем.
        let fixture = Fixture::from_snapshot("ordinary-form-read", "metadata-editable-forms");
        let forms = fixture.root.join("src/Catalogs/Editable/Forms");
        let descriptor = forms.join("Ordinary.xml");
        let text = fs::read_to_string(&descriptor).unwrap();
        let changed = text.replace(
            "<FormType>Managed</FormType>",
            "<FormType>Ordinary</FormType>",
        );
        assert_ne!(
            text, changed,
            "fixture starts from a managed form descriptor"
        );
        fs::write(descriptor, changed).unwrap();
        fs::remove_file(forms.join("Ordinary/Ext/Form.xml")).unwrap();
        fs::write(
            forms.join("Ordinary/Ext/Form.bin"),
            [0xff, 0x00, 0xfe, 0x80],
        )
        .unwrap();
        fixture
    }

    fn validate_form_read(
        fixture: &Fixture,
    ) -> unica_metadata::validation_subject::MetadataValidationResult {
        let cancellation = CancellationToken::new();
        let read = MetadataOperations::read_local(
            &unica_metadata::request::MetaInfoRequest {
                source_set: "main".into(),
                metadata_path: fixture.target.clone(),
                sections: vec![
                    unica_metadata::request::MetaInfoSection::Subscriptions,
                    unica_metadata::request::MetaInfoSection::FunctionalOptions,
                ],
                limit: 20,
            },
            &fixture.context,
            &cancellation,
            &crate::infrastructure::support_state::WorkspaceSupportStateReader::new(
                &fixture.context,
            ),
        )
        .expect("ordinary binary must not hide the parent metadata");
        MetadataOperations::validate_read(&read.validation_subject, &fixture.context, &cancellation)
    }

    #[test]
    fn ordinary_form_binary_is_valid_opaque_parent_read_evidence() {
        let fixture = ordinary_form_read_fixture();
        let before = unica_workspace::test_support::tree_snapshot(&fixture.root.join("src"));
        let validation = validate_form_read(&fixture);
        assert_eq!(
            validation.status,
            MetaValidationStatus::Passed,
            "{:?}",
            validation.diagnostics
        );
        assert_eq!(
            unica_workspace::test_support::tree_snapshot(&fixture.root.join("src")),
            before,
            "reading the ordinary form must preserve binary and managed sibling bytes"
        );
    }

    #[test]
    fn ordinary_and_managed_form_read_require_their_exact_payload_kind() {
        for (form_type, payload, expected) in [
            ("Ordinary", "binary", MetaValidationStatus::Passed),
            ("Ordinary", "missing", MetaValidationStatus::Failed),
            ("Ordinary", "xml", MetaValidationStatus::Failed),
            ("Ordinary", "mixed", MetaValidationStatus::Failed),
            ("Ordinary", "extra", MetaValidationStatus::Failed),
            ("Managed", "xml", MetaValidationStatus::Passed),
            ("Managed", "binary", MetaValidationStatus::Failed),
            ("Managed", "missing", MetaValidationStatus::Failed),
            ("Managed", "mixed", MetaValidationStatus::Failed),
        ] {
            let fixture = ordinary_form_read_fixture();
            let forms = fixture.root.join("src/Catalogs/Editable/Forms");
            let descriptor = forms.join("Ordinary.xml");
            let original = fs::read_to_string(&descriptor).unwrap();
            fs::write(
                &descriptor,
                original.replace(
                    "<FormType>Ordinary</FormType>",
                    &format!("<FormType>{form_type}</FormType>"),
                ),
            )
            .unwrap();
            let ext = forms.join("Ordinary/Ext");
            if matches!(payload, "missing" | "xml") {
                fs::remove_file(ext.join("Form.bin")).unwrap();
            }
            if matches!(payload, "xml" | "mixed") {
                fs::copy(
                    forms.join("ManagedSibling/Ext/Form.xml"),
                    ext.join("Form.xml"),
                )
                .unwrap();
            }
            if payload == "extra" {
                fs::write(ext.join("unexpected.dat"), b"unexpected").unwrap();
            }
            let before = unica_workspace::test_support::tree_snapshot(&fixture.root.join("src"));
            let validation = validate_form_read(&fixture);
            assert_eq!(
                validation.status, expected,
                "{form_type}/{payload}: {:?}",
                validation.diagnostics
            );
            assert_eq!(
                unica_workspace::test_support::tree_snapshot(&fixture.root.join("src")),
                before,
                "{form_type}/{payload}: validation must not repair the source tree"
            );
        }
    }

    #[test]
    fn ordinary_form_read_rejects_ambiguous_or_non_platform_form_type() {
        for (case, form_type_xml) in [
            ("missing", ""),
            (
                "duplicate",
                "<FormType>Ordinary</FormType><FormType>Ordinary</FormType>",
            ),
            (
                "conflicting",
                "<FormType>Ordinary</FormType><FormType>Managed</FormType>",
            ),
            (
                "foreign",
                "<FormType xmlns=\"urn:not-platform\">Ordinary</FormType>",
            ),
            ("unknown", "<FormType>Automatic</FormType>"),
            ("non-scalar", "<FormType><Value>Ordinary</Value></FormType>"),
            (
                "nested",
                "<Unexpected><FormType>Ordinary</FormType></Unexpected>",
            ),
        ] {
            let fixture = ordinary_form_read_fixture();
            let descriptor = fixture
                .root
                .join("src/Catalogs/Editable/Forms/Ordinary.xml");
            let original = fs::read_to_string(&descriptor).unwrap();
            fs::write(
                &descriptor,
                original.replace("<FormType>Ordinary</FormType>", form_type_xml),
            )
            .unwrap();
            let before = unica_workspace::test_support::tree_snapshot(&fixture.root.join("src"));
            let validation = validate_form_read(&fixture);
            assert_eq!(
                validation.status,
                MetaValidationStatus::Failed,
                "{case}: {:?}",
                validation.diagnostics
            );
            assert_eq!(
                unica_workspace::test_support::tree_snapshot(&fixture.root.join("src")),
                before,
                "{case}"
            );
        }
    }

    #[test]
    fn ordinary_form_read_support_does_not_enable_parent_edit_or_form_rename() {
        let fixture = ordinary_form_read_fixture();
        let cancellation = CancellationToken::new();
        let requests = [
            (
                "parent edit",
                fixture.edit(
                    "Comment",
                    MetaPropertyValue::String("must not publish".into()),
                ),
            ),
            (
                "form rename",
                fixture.typed_edit(vec![MetaEditOperation::update(
                    MetaCollection::Forms,
                    None,
                    vec![MetaElementUpdateInput {
                        name: "Ordinary".into(),
                        new_name: Some("Renamed".into()),
                        ..MetaElementUpdateInput::default()
                    }],
                )
                .unwrap()]),
            ),
        ];
        for (case, request) in requests {
            let before = unica_workspace::test_support::tree_snapshot(&fixture.root.join("src"));
            let prepared =
                MetadataOperations::prepare_mutation(&request, &fixture.context, &cancellation);
            assert!(
                prepared.is_err(),
                "{case}: opaque read evidence must not grant writer support"
            );
            assert_eq!(
                unica_workspace::test_support::tree_snapshot(&fixture.root.join("src")),
                before,
                "{case}: refused writer must preserve ordinary binary and managed sibling"
            );
        }
    }

    #[test]
    fn typed_form_add_validation_covers_content_and_publish_writes_exact_footprint() {
        let fixture = Fixture::new("form-resource-publish-add");
        let cancellation = CancellationToken::new();
        let request = unica_metadata::request::MetadataRequest::Edit(
            unica_metadata::request::MetaEditRequest {
                source_set: "main".into(),
                metadata_path: fixture.target.clone(),
                operations: vec![MetaEditOperation::add(
                    MetaCollection::Forms,
                    None,
                    vec![MetaElementInput::named("ObjectForm")],
                )
                .unwrap()],
                dry_run: false,
            },
        );
        let prepared =
            MetadataOperations::prepare_mutation(&request, &fixture.context, &cancellation)
                .unwrap();
        // The seed of a new form, whose root the forms codec proves against
        // the platform export.
        let expected_content =
            unica_forms_designer::planner::minimal_typed_form_content("", "", "2.20").into_bytes();
        let expected_content = expected_content.as_slice();
        assert!(prepared
            .validation_subject()
            .resources
            .iter()
            .any(|resource| resource.bytes == expected_content));

        prepared.publish(&cancellation).unwrap();

        let descriptor = fixture
            .root
            .join("src/Catalogs/Editable/Forms/ObjectForm.xml");
        let content = fixture
            .root
            .join("src/Catalogs/Editable/Forms/ObjectForm/Ext/Form.xml");
        assert!(descriptor.is_file());
        assert_eq!(fs::read(content).unwrap(), expected_content);
    }

    #[test]
    fn typed_form_rename_publish_preserves_every_payload_file_and_removes_old_tree() {
        let fixture = Fixture::new("form-resource-publish-rename");
        let cancellation = CancellationToken::new();
        fixture.publish_form_add("Old");
        let old_root = fixture.root.join("src/Catalogs/Editable/Forms/Old");
        let old_descriptor = fixture.root.join("src/Catalogs/Editable/Forms/Old.xml");
        let content = fs::read(old_root.join("Ext/Form.xml")).unwrap();
        let module = b"procedure Kept()\nendprocedure".to_vec();
        write_form_module(&old_root, &module);
        let request = fixture.typed_edit(vec![MetaEditOperation::update(
            MetaCollection::Forms,
            None,
            vec![MetaElementUpdateInput {
                name: "Old".into(),
                new_name: Some("New".into()),
                ..MetaElementUpdateInput::default()
            }],
        )
        .unwrap()]);
        let prepared =
            MetadataOperations::prepare_mutation(&request, &fixture.context, &cancellation)
                .unwrap();
        assert!(prepared
            .validation_subject()
            .resources
            .iter()
            .any(|resource| resource.bytes == content));
        assert!(prepared
            .validation_subject()
            .resources
            .iter()
            .any(|resource| resource.bytes == module));

        prepared.publish(&cancellation).unwrap();

        let new_root = fixture.root.join("src/Catalogs/Editable/Forms/New");
        assert!(!old_descriptor.exists());
        assert!(!old_root.exists());
        assert!(fixture
            .root
            .join("src/Catalogs/Editable/Forms/New.xml")
            .is_file());
        assert_eq!(fs::read(new_root.join("Ext/Form.xml")).unwrap(), content);
        assert_eq!(
            fs::read(new_root.join("Ext/Form/Module.bsl")).unwrap(),
            module
        );
    }

    #[test]
    fn typed_form_remove_publish_deletes_descriptor_and_complete_payload_tree() {
        let fixture = Fixture::new("form-resource-publish-remove");
        let cancellation = CancellationToken::new();
        fixture.publish_form_add("Gone");
        let payload_root = fixture.root.join("src/Catalogs/Editable/Forms/Gone");
        write_form_module(&payload_root, b"procedure Gone()\nendprocedure");
        let child_descriptor = fixture.root.join("src/Catalogs/Editable/Forms/Gone.xml");
        let request = fixture.typed_edit(vec![MetaEditOperation::remove(
            MetaCollection::Forms,
            None,
            vec!["Gone".into()],
        )
        .unwrap()]);
        let prepared =
            MetadataOperations::prepare_mutation(&request, &fixture.context, &cancellation)
                .unwrap();
        assert_eq!(prepared.preview().publication_plan.len(), 2);

        prepared.publish(&cancellation).unwrap();

        assert!(!child_descriptor.exists());
        assert!(!payload_root.exists());
        assert!(!fixture.root.join("src/Catalogs/Editable/Forms").exists());
    }

    #[test]
    fn typed_form_remove_preserves_collection_directory_when_another_child_remains() {
        let fixture = Fixture::new("form-resource-publish-remove-with-sibling");
        let cancellation = CancellationToken::new();
        fixture.publish_form_add("Removed");
        fixture.publish_form_add("Remaining");
        let forms = fixture.root.join("src/Catalogs/Editable/Forms");
        let request = fixture.typed_edit(vec![MetaEditOperation::remove(
            MetaCollection::Forms,
            None,
            vec!["Removed".into()],
        )
        .unwrap()]);

        MetadataOperations::prepare_mutation(&request, &fixture.context, &cancellation)
            .unwrap()
            .publish(&cancellation)
            .unwrap();

        assert!(forms.is_dir());
        assert!(!forms.join("Removed.xml").exists());
        assert!(!forms.join("Removed").exists());
        assert!(forms.join("Remaining.xml").is_file());
        assert!(forms.join("Remaining/Ext/Form.xml").is_file());
    }

    #[test]
    fn typed_last_form_remove_rollback_restores_the_exact_collection_tree() {
        let fixture = Fixture::new("form-resource-last-remove-rollback");
        let cancellation = CancellationToken::new();
        fixture.publish_form_add("Only");
        let forms = fixture.root.join("src/Catalogs/Editable/Forms");
        let descriptor = forms.join("Only.xml");
        let content = forms.join("Only/Ext/Form.xml");
        let module = write_form_module(&forms.join("Only"), b"procedure Kept()\nendprocedure");
        let owner_before = fs::read(&fixture.descriptor).unwrap();
        let descriptor_before = fs::read(&descriptor).unwrap();
        let content_before = fs::read(&content).unwrap();
        let module_before = fs::read(&module).unwrap();
        let request = fixture.typed_edit(vec![MetaEditOperation::remove(
            MetaCollection::Forms,
            None,
            vec!["Only".into()],
        )
        .unwrap()]);
        let prepared =
            MetadataOperations::prepare_mutation(&request, &fixture.context, &cancellation)
                .unwrap();

        let failure = match with_commit_failpoint(CommitFailpoint::AfterObjectFiles, || {
            prepared.publish(&cancellation)
        }) {
            Ok(_) => panic!("last-form removal failpoint unexpectedly published"),
            Err(failure) => failure,
        };

        assert_eq!(
            failure.diagnostics[0].code,
            MetaDiagnosticCode::ProviderUnavailable
        );
        assert!(forms.is_dir());
        assert_eq!(fs::read(&fixture.descriptor).unwrap(), owner_before);
        assert_eq!(fs::read(descriptor).unwrap(), descriptor_before);
        assert_eq!(fs::read(content).unwrap(), content_before);
        assert_eq!(fs::read(module).unwrap(), module_before);
    }

    #[test]
    fn typed_form_remove_then_add_publish_replaces_the_complete_existing_tree() {
        let fixture = Fixture::new("form-resource-publish-remove-add");
        let cancellation = CancellationToken::new();
        fixture.publish_form_add("A");
        let payload_root = fixture.root.join("src/Catalogs/Editable/Forms/A");
        let descriptor = fixture.root.join("src/Catalogs/Editable/Forms/A.xml");
        let stale_module = write_form_module(&payload_root, b"procedure Stale()\nendprocedure");
        let request = fixture.typed_edit(vec![
            MetaEditOperation::remove(MetaCollection::Forms, None, vec!["A".into()]).unwrap(),
            MetaEditOperation::add(
                MetaCollection::Forms,
                None,
                vec![MetaElementInput {
                    name: "A".into(),
                    comment: Some("replacement".into()),
                    ..MetaElementInput::default()
                }],
            )
            .unwrap(),
        ]);
        let prepared =
            MetadataOperations::prepare_mutation(&request, &fixture.context, &cancellation)
                .unwrap();
        let child_plan = prepared
            .preview()
            .publication_plan
            .iter()
            .find(|entry| entry.resource == MetaPublicationResource::Form)
            .unwrap();
        assert_eq!(child_plan.action, MetaPublicationAction::Update);

        prepared.publish(&cancellation).unwrap();

        let descriptor_bytes = fs::read(descriptor).unwrap();
        assert!(String::from_utf8_lossy(&descriptor_bytes).contains("replacement"));
        assert_eq!(
            fs::read(payload_root.join("Ext/Form.xml")).unwrap(),
            unica_forms_designer::planner::minimal_typed_form_content("", "", "2.20").into_bytes()
        );
        assert!(!stale_module.exists());
    }

    #[test]
    fn typed_form_remove_add_remove_publish_deletes_only_the_initial_tree() {
        let fixture = Fixture::new("form-resource-publish-remove-add-remove");
        let cancellation = CancellationToken::new();
        fixture.publish_form_add("A");
        let payload_root = fixture.root.join("src/Catalogs/Editable/Forms/A");
        let descriptor = fixture.root.join("src/Catalogs/Editable/Forms/A.xml");
        write_form_module(&payload_root, b"procedure Initial()\nendprocedure");
        let request = fixture.typed_edit(vec![
            MetaEditOperation::remove(MetaCollection::Forms, None, vec!["A".into()]).unwrap(),
            MetaEditOperation::add(
                MetaCollection::Forms,
                None,
                vec![MetaElementInput {
                    name: "A".into(),
                    comment: Some("transient".into()),
                    ..MetaElementInput::default()
                }],
            )
            .unwrap(),
            MetaEditOperation::remove(MetaCollection::Forms, None, vec!["A".into()]).unwrap(),
        ]);
        let prepared =
            MetadataOperations::prepare_mutation(&request, &fixture.context, &cancellation)
                .unwrap();
        let child_plan = prepared
            .preview()
            .publication_plan
            .iter()
            .find(|entry| entry.resource == MetaPublicationResource::Form)
            .unwrap();
        assert_eq!(child_plan.action, MetaPublicationAction::Remove);

        prepared.publish(&cancellation).unwrap();

        assert!(!descriptor.exists());
        assert!(!payload_root.exists());
        assert!(!fixture.root.join("src/Catalogs/Editable/Forms").exists());
    }

    #[test]
    fn typed_form_exact_noop_update_has_no_plan_write_or_effect() {
        let fixture = Fixture::new("form-resource-noop");
        let cancellation = CancellationToken::new();
        fixture.publish_form_add("Stable");
        let owner_before = fs::read(&fixture.descriptor).unwrap();
        let child = fixture.root.join("src/Catalogs/Editable/Forms/Stable.xml");
        let child_before = fs::read(&child).unwrap();
        let request = fixture.typed_edit(vec![MetaEditOperation::update(
            MetaCollection::Forms,
            None,
            vec![MetaElementUpdateInput {
                name: "Stable".into(),
                comment: Some(String::new()),
                ..MetaElementUpdateInput::default()
            }],
        )
        .unwrap()]);
        let prepared =
            MetadataOperations::prepare_mutation(&request, &fixture.context, &cancellation)
                .unwrap();
        assert!(!prepared.preview().changed);
        assert!(prepared.preview().publication_plan.is_empty());

        prepared.publish(&cancellation).unwrap();

        assert_eq!(fs::read(&fixture.descriptor).unwrap(), owner_before);
        assert_eq!(fs::read(child).unwrap(), child_before);
    }

    #[test]
    fn typed_form_rename_rejects_payload_byte_and_topology_drift_without_partial_publish() {
        for drift_kind in ["bytes", "topology"] {
            let fixture = Fixture::new(&format!("form-resource-drift-{drift_kind}"));
            let cancellation = CancellationToken::new();
            fixture.publish_form_add("Old");
            let old_root = fixture.root.join("src/Catalogs/Editable/Forms/Old");
            let owner_before = fs::read(&fixture.descriptor).unwrap();
            let request = fixture.typed_edit(vec![MetaEditOperation::update(
                MetaCollection::Forms,
                None,
                vec![MetaElementUpdateInput {
                    name: "Old".into(),
                    new_name: Some("New".into()),
                    ..MetaElementUpdateInput::default()
                }],
            )
            .unwrap()]);
            let prepared =
                MetadataOperations::prepare_mutation(&request, &fixture.context, &cancellation)
                    .unwrap();
            let external_path = if drift_kind == "bytes" {
                let path = old_root.join("Ext/Form.xml");
                fs::write(&path, b"<Form external=\"true\"/>").unwrap();
                path
            } else {
                let path = old_root.join("Ext/External.bsl");
                fs::write(&path, b"procedure External()\nendprocedure").unwrap();
                path
            };
            let external = fs::read(&external_path).unwrap();

            let failure = match prepared.publish(&cancellation) {
                Ok(_) => panic!("{drift_kind} drift unexpectedly published"),
                Err(failure) => failure,
            };
            assert_eq!(
                failure.diagnostics[0].code,
                MetaDiagnosticCode::ConcurrentModification
            );
            assert_eq!(fs::read(&external_path).unwrap(), external);
            assert_eq!(fs::read(&fixture.descriptor).unwrap(), owner_before);
            assert!(!fixture
                .root
                .join("src/Catalogs/Editable/Forms/New.xml")
                .exists());
            assert!(!fixture
                .root
                .join("src/Catalogs/Editable/Forms/New")
                .exists());
        }
    }

    #[test]
    fn typed_form_rename_fault_rolls_back_to_exact_initial_tree_and_no_final_tree() {
        let fixture = Fixture::new("form-resource-rename-rollback");
        let cancellation = CancellationToken::new();
        fixture.publish_form_add("Old");
        let old_root = fixture.root.join("src/Catalogs/Editable/Forms/Old");
        let old_descriptor = fixture.root.join("src/Catalogs/Editable/Forms/Old.xml");
        write_form_module(&old_root, b"procedure Kept()\nendprocedure");
        let owner_before = fs::read(&fixture.descriptor).unwrap();
        let descriptor_before = fs::read(&old_descriptor).unwrap();
        let form_before = fs::read(old_root.join("Ext/Form.xml")).unwrap();
        let module_before = fs::read(old_root.join("Ext/Form/Module.bsl")).unwrap();
        let request = fixture.typed_edit(vec![MetaEditOperation::update(
            MetaCollection::Forms,
            None,
            vec![MetaElementUpdateInput {
                name: "Old".into(),
                new_name: Some("New".into()),
                ..MetaElementUpdateInput::default()
            }],
        )
        .unwrap()]);
        let prepared =
            MetadataOperations::prepare_mutation(&request, &fixture.context, &cancellation)
                .unwrap();

        let failure = match with_commit_failpoint(CommitFailpoint::AfterObjectFiles, || {
            prepared.publish(&cancellation)
        }) {
            Ok(_) => panic!("rename failpoint unexpectedly published"),
            Err(failure) => failure,
        };

        assert_eq!(
            failure.diagnostics[0].code,
            MetaDiagnosticCode::ProviderUnavailable
        );
        assert_eq!(fs::read(&fixture.descriptor).unwrap(), owner_before);
        assert_eq!(fs::read(old_descriptor).unwrap(), descriptor_before);
        assert_eq!(
            fs::read(old_root.join("Ext/Form.xml")).unwrap(),
            form_before
        );
        assert_eq!(
            fs::read(old_root.join("Ext/Form/Module.bsl")).unwrap(),
            module_before
        );
        assert!(!fixture
            .root
            .join("src/Catalogs/Editable/Forms/New.xml")
            .exists());
        assert!(!fixture
            .root
            .join("src/Catalogs/Editable/Forms/New")
            .exists());
    }

    #[test]
    fn typed_template_and_command_publish_complete_add_rename_remove_lifecycle() {
        let fixture = Fixture::new("template-command-lifecycle");
        let cancellation = CancellationToken::new();
        let add = fixture.typed_edit(vec![
            MetaEditOperation::add(
                MetaCollection::Templates,
                None,
                vec![MetaElementInput::named("Print")],
            )
            .unwrap(),
            MetaEditOperation::add(
                MetaCollection::Commands,
                None,
                vec![MetaElementInput::named("Run")],
            )
            .unwrap(),
        ]);
        let prepared =
            MetadataOperations::prepare_mutation(&add, &fixture.context, &cancellation).unwrap();
        assert!(prepared
            .validation_subject()
            .child_footprints
            .iter()
            .any(|footprint| {
                footprint.profile
                    == unica_metadata::validation_subject::MetadataChildProfile::Command
                    && footprint.directories.is_empty()
            }));
        let validation = MetadataOperations::validate(
            prepared.validation_subject(),
            &fixture.context,
            &cancellation,
        );
        assert_eq!(
            validation.status,
            MetaValidationStatus::Passed,
            "{:?}",
            validation.diagnostics
        );
        prepared.publish(&cancellation).unwrap();
        let object_root = fixture.root.join("src/Catalogs/Editable");
        let template_content = object_root.join("Templates/Print/Ext/Template.xml");
        assert!(object_root.join("Templates/Print.xml").is_file());
        // Ibcmd 8.3.27 зацикливается на импорте владельца, в
        // `ChildObjects` которого макет описан целиком; платформа ждёт там
        // только имя, а описание — в `Templates/<Имя>.xml`.
        let owner = fs::read_to_string(&fixture.descriptor).unwrap();
        assert!(owner.contains("<Template>Print</Template>"), "{owner}");
        assert!(!owner.contains("<Template uuid="), "{owner}");
        assert!(owner.contains("<Command uuid="), "{owner}");
        assert!(template_content.is_file());
        assert!(
            !object_root.join("Commands/Run.xml").exists(),
            "platform commands are described inline in the owner"
        );
        assert!(!object_root.join("Commands/Run").exists());
        let command_module = object_root.join("Commands/Run/Ext/CommandModule.bsl");
        fs::create_dir_all(command_module.parent().unwrap()).unwrap();
        fs::write(&command_module, b"procedure Run()\nendprocedure").unwrap();
        let template_bytes = fs::read(&template_content).unwrap();
        let module_bytes = fs::read(&command_module).unwrap();

        let rename = fixture.typed_edit(vec![
            MetaEditOperation::update(
                MetaCollection::Templates,
                None,
                vec![MetaElementUpdateInput {
                    name: "Print".into(),
                    new_name: Some("PrintNew".into()),
                    ..MetaElementUpdateInput::default()
                }],
            )
            .unwrap(),
            MetaEditOperation::update(
                MetaCollection::Commands,
                None,
                vec![MetaElementUpdateInput {
                    name: "Run".into(),
                    new_name: Some("RunNew".into()),
                    ..MetaElementUpdateInput::default()
                }],
            )
            .unwrap(),
        ]);
        let prepared =
            MetadataOperations::prepare_mutation(&rename, &fixture.context, &cancellation).unwrap();
        assert!(prepared
            .validation_subject()
            .resources
            .iter()
            .any(|resource| resource.bytes == template_bytes));
        assert!(prepared
            .validation_subject()
            .resources
            .iter()
            .any(|resource| resource.bytes == module_bytes));
        assert!(prepared
            .validation_subject()
            .resources
            .iter()
            .any(|resource| matches!(
                resource.role,
                unica_metadata::validation_subject::MetadataResourceRole::ChildResource {
                    kind: unica_metadata::validation_subject::MetadataChildResourceKind::Module,
                    ordinal: 0,
                    ref child,
                } if child.as_str() == "Catalog.Editable.Command.RunNew"
            )));
        let validation = MetadataOperations::validate(
            prepared.validation_subject(),
            &fixture.context,
            &cancellation,
        );
        assert_eq!(
            validation.status,
            MetaValidationStatus::Passed,
            "{:?}",
            validation.diagnostics
        );
        prepared.publish(&cancellation).unwrap();
        assert!(!object_root.join("Templates/Print.xml").exists());
        assert!(!object_root.join("Commands/Run.xml").exists());
        let owner = fs::read_to_string(&fixture.descriptor).unwrap();
        assert!(owner.contains("<Template>PrintNew</Template>"), "{owner}");
        assert!(!owner.contains("<Template uuid="), "{owner}");
        assert!(
            fs::read_to_string(object_root.join("Templates/PrintNew.xml"))
                .unwrap()
                .contains("<Name>PrintNew</Name>")
        );
        assert_eq!(
            fs::read(object_root.join("Templates/PrintNew/Ext/Template.xml")).unwrap(),
            template_bytes
        );
        assert_eq!(
            fs::read(object_root.join("Commands/RunNew/Ext/CommandModule.bsl")).unwrap(),
            module_bytes
        );

        let remove = fixture.typed_edit(vec![
            MetaEditOperation::remove(MetaCollection::Templates, None, vec!["PrintNew".into()])
                .unwrap(),
            MetaEditOperation::remove(MetaCollection::Commands, None, vec!["RunNew".into()])
                .unwrap(),
        ]);
        MetadataOperations::prepare_mutation(&remove, &fixture.context, &cancellation)
            .unwrap()
            .publish(&cancellation)
            .unwrap();
        assert!(!object_root.join("Templates/PrintNew.xml").exists());
        assert!(!object_root.join("Templates/PrintNew").exists());
        assert!(!object_root.join("Commands/RunNew.xml").exists());
        assert!(!object_root.join("Commands/RunNew").exists());
        assert!(!object_root.join("Templates").exists());
        assert!(!object_root.join("Commands").exists());
    }

    /// Выгрузка платформы регистрирует макет во владельце только
    /// именем. Правка и удаление такого макета работают с его отдельным
    /// описанием и сохраняют регистрацию по имени; нетронутые байты описания
    /// (BOM, объявления корня) остаются прежними.
    #[test]
    fn typed_template_update_and_remove_work_on_platform_name_registration() {
        let fixture = Fixture::new("template-platform-reference");
        let cancellation = CancellationToken::new();
        let publish = |operations: Vec<MetaEditOperation>| {
            MetadataOperations::prepare_mutation(
                &fixture.typed_edit(operations),
                &fixture.context,
                &cancellation,
            )
            .unwrap()
            .publish(&cancellation)
            .unwrap();
        };
        publish(vec![MetaEditOperation::add(
            MetaCollection::Templates,
            None,
            vec![MetaElementInput::named("Print")],
        )
        .unwrap()]);
        let child_descriptor = fixture
            .root
            .join("src/Catalogs/Editable/Templates/Print.xml");
        let emitted = fs::read(&child_descriptor).unwrap();
        let content = emitted.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&emitted);
        let mut platform_child = b"\xef\xbb\xbf".to_vec();
        platform_child.extend_from_slice(content);
        assert!(platform_child.starts_with(b"\xef\xbb\xbf<?xml"));
        fs::write(&child_descriptor, &platform_child).unwrap();
        let owner_before = fs::read_to_string(&fixture.descriptor).unwrap();
        assert!(owner_before.contains("<Template>Print</Template>"));

        let noop = MetadataOperations::prepare_mutation(
            &fixture.typed_edit(vec![MetaEditOperation::update(
                MetaCollection::Templates,
                None,
                vec![MetaElementUpdateInput {
                    name: "Print".into(),
                    synonym: Some(vec![unica_metadata::LocalizedItem::new("ru", "Print")]),
                    ..MetaElementUpdateInput::default()
                }],
            )
            .unwrap()]),
            &fixture.context,
            &cancellation,
        )
        .unwrap();
        assert!(!noop.preview().changed);
        noop.publish(&cancellation).unwrap();
        assert_eq!(fs::read(&child_descriptor).unwrap(), platform_child);
        assert_eq!(
            fs::read_to_string(&fixture.descriptor).unwrap(),
            owner_before
        );

        publish(vec![MetaEditOperation::update(
            MetaCollection::Templates,
            None,
            vec![MetaElementUpdateInput {
                name: "Print".into(),
                synonym: Some(vec![unica_metadata::LocalizedItem::new(
                    "ru",
                    "Печатная форма",
                )]),
                ..MetaElementUpdateInput::default()
            }],
        )
        .unwrap()]);
        let owner = fs::read_to_string(&fixture.descriptor).unwrap();
        assert_eq!(owner, owner_before);
        let child = fs::read(&child_descriptor).unwrap();
        assert!(child.starts_with(b"\xef\xbb\xbf<?xml"));
        let child = String::from_utf8(child).unwrap();
        assert!(child.contains("Печатная форма"), "{child}");
        assert!(child.contains("<Name>Print</Name>"), "{child}");

        publish(vec![MetaEditOperation::remove(
            MetaCollection::Templates,
            None,
            vec!["Print".into()],
        )
        .unwrap()]);
        let owner = fs::read_to_string(&fixture.descriptor).unwrap();
        assert!(!owner.contains("<Template"), "{owner}");
        assert!(!child_descriptor.exists());
    }

    /// Исходники, порождённые прежними версиями Unica, описывают макет
    /// во владельце целиком. Правка такого владельца не ломается и не
    /// переписывает чужую регистрацию; новые макеты рядом с ним регистрируются
    /// по имени, как в выгрузке платформы.
    #[test]
    fn typed_template_edits_keep_legacy_inline_owner_registration() {
        let fixture = Fixture::new("template-legacy-inline");
        let cancellation = CancellationToken::new();
        let publish = |operations: Vec<MetaEditOperation>| {
            MetadataOperations::prepare_mutation(
                &fixture.typed_edit(operations),
                &fixture.context,
                &cancellation,
            )
            .unwrap()
            .publish(&cancellation)
            .unwrap();
        };
        publish(vec![MetaEditOperation::add(
            MetaCollection::Templates,
            None,
            vec![MetaElementInput::named("Print")],
        )
        .unwrap()]);
        let child_descriptor = fixture
            .root
            .join("src/Catalogs/Editable/Templates/Print.xml");
        // Legacy inline sources used LF. Author both parts in that profile,
        // independently of the current new-file emitter's native CRLF output.
        let child = fs::read_to_string(&child_descriptor)
            .unwrap()
            .replace("\r\n", "\n");
        let start = child.find("<Template uuid=").unwrap();
        let end = child.rfind("</Template>").unwrap() + "</Template>".len();
        let inline = &child[start..end];
        let legacy_owner = fs::read_to_string(&fixture.descriptor)
            .unwrap()
            .replace("\r\n", "\n")
            .replace("<Template>Print</Template>", inline);
        assert!(legacy_owner.contains("<Template uuid="), "{legacy_owner}");
        fs::write(&fixture.descriptor, &legacy_owner).unwrap();

        publish(vec![MetaEditOperation::update(
            MetaCollection::Templates,
            None,
            vec![MetaElementUpdateInput {
                name: "Print".into(),
                synonym: Some(vec![unica_metadata::LocalizedItem::new(
                    "ru",
                    "Печатная форма",
                )]),
                ..MetaElementUpdateInput::default()
            }],
        )
        .unwrap()]);
        let owner = fs::read_to_string(&fixture.descriptor).unwrap();
        assert!(owner.contains("<Template uuid="), "{owner}");
        assert!(!owner.contains("<Template>Print</Template>"), "{owner}");
        let child = fs::read_to_string(&child_descriptor).unwrap();
        assert!(child.contains("Печатная форма"), "{child}");
        assert!(child.contains("<Name>Print</Name>"), "{child}");

        publish(vec![MetaEditOperation::add(
            MetaCollection::Templates,
            None,
            vec![MetaElementInput::named("Second")],
        )
        .unwrap()]);
        let owner = fs::read_to_string(&fixture.descriptor).unwrap();
        assert!(owner.contains("<Template>Second</Template>"), "{owner}");
        assert_eq!(owner.matches("<Template uuid=").count(), 1, "{owner}");

        publish(vec![MetaEditOperation::remove(
            MetaCollection::Templates,
            None,
            vec!["Print".into()],
        )
        .unwrap()]);
        let owner = fs::read_to_string(&fixture.descriptor).unwrap();
        assert!(!owner.contains("<Template uuid="), "{owner}");
        assert!(owner.contains("<Template>Second</Template>"), "{owner}");
        assert!(!child_descriptor.exists());
    }

    fn template_add_at(name: &str, position: Option<MetaPosition>) -> MetaEditOperation {
        MetaEditOperation::add(
            MetaCollection::Templates,
            None,
            vec![MetaElementInput {
                position,
                ..MetaElementInput::named(name)
            }],
        )
        .unwrap()
    }

    fn owner_template_order(fixture: &Fixture) -> Vec<String> {
        let owner = fs::read_to_string(&fixture.descriptor).unwrap();
        let mut names = Vec::new();
        let mut rest = owner.as_str();
        while let Some(start) = rest.find("<Template>") {
            let tail = &rest[start + "<Template>".len()..];
            let end = tail.find("</Template>").unwrap();
            names.push(tail[..end].to_string());
            rest = &tail[end..];
        }
        names
    }

    /// Соседа для позиции ищут и среди макетов, зарегистрированных во
    /// владельце только именем, — при добавлении и при перемещении.
    #[test]
    fn typed_template_position_resolves_name_registered_siblings() {
        let fixture = Fixture::new("template-position-by-name");
        let cancellation = CancellationToken::new();
        let publish = |operations: Vec<MetaEditOperation>| {
            MetadataOperations::prepare_mutation(
                &fixture.typed_edit(operations),
                &fixture.context,
                &cancellation,
            )
            .unwrap_or_else(|failure| panic!("{:?}", failure.diagnostics))
            .publish(&cancellation)
            .unwrap();
        };
        publish(vec![template_add_at("A", None)]);
        publish(vec![template_add_at(
            "B",
            Some(MetaPosition::new(Some("A".into()), None).unwrap()),
        )]);
        assert_eq!(owner_template_order(&fixture), ["B", "A"]);
        publish(vec![template_add_at(
            "C",
            Some(MetaPosition::new(None, Some("b".into())).unwrap()),
        )]);
        assert_eq!(owner_template_order(&fixture), ["B", "C", "A"]);
        let owner = fs::read_to_string(&fixture.descriptor).unwrap();
        assert!(!owner.contains("<Template uuid="), "{owner}");
    }

    /// Перемещение макета ищет якорь среди макетов, зарегистрированных
    /// во владельце только именем.
    #[test]
    fn typed_template_update_position_resolves_name_registered_anchor() {
        let fixture = Fixture::new("template-update-position-by-name");
        let cancellation = CancellationToken::new();
        let publish = |operations: Vec<MetaEditOperation>| {
            MetadataOperations::prepare_mutation(
                &fixture.typed_edit(operations),
                &fixture.context,
                &cancellation,
            )
            .unwrap_or_else(|failure| panic!("{:?}", failure.diagnostics))
            .publish(&cancellation)
            .unwrap();
        };
        for name in ["A", "B", "C"] {
            publish(vec![template_add_at(name, None)]);
        }
        assert_eq!(owner_template_order(&fixture), ["A", "B", "C"]);
        publish(vec![MetaEditOperation::update(
            MetaCollection::Templates,
            None,
            vec![MetaElementUpdateInput {
                name: "A".into(),
                position: Some(MetaPosition::new(None, Some("c".into())).unwrap()),
                ..MetaElementUpdateInput::default()
            }],
        )
        .unwrap()]);
        assert_eq!(owner_template_order(&fixture), ["B", "C", "A"]);
        let owner = fs::read_to_string(&fixture.descriptor).unwrap();
        assert!(!owner.contains("<Template uuid="), "{owner}");
    }

    /// Повтор имени макета, зарегистрированного ссылкой, отклоняется
    /// как `already_exists` до публикации — при добавлении, переименовании и
    /// в другом регистре.
    #[test]
    fn typed_template_duplicate_of_name_registration_is_already_exists() {
        let fixture = Fixture::new("template-duplicate-by-name");
        let cancellation = CancellationToken::new();
        for name in ["Print", "Other"] {
            MetadataOperations::prepare_mutation(
                &fixture.typed_edit(vec![template_add_at(name, None)]),
                &fixture.context,
                &cancellation,
            )
            .unwrap()
            .publish(&cancellation)
            .unwrap();
        }
        let owner_before = fs::read(&fixture.descriptor).unwrap();
        let rename = MetaEditOperation::update(
            MetaCollection::Templates,
            None,
            vec![MetaElementUpdateInput {
                name: "Other".into(),
                new_name: Some("Print".into()),
                ..MetaElementUpdateInput::default()
            }],
        )
        .unwrap();
        for operation in [
            template_add_at("Print", None),
            template_add_at("PRINT", None),
            rename,
        ] {
            let failure = match MetadataOperations::prepare_mutation(
                &fixture.typed_edit(vec![operation]),
                &fixture.context,
                &cancellation,
            ) {
                Ok(_) => panic!("duplicate template name unexpectedly prepared"),
                Err(failure) => failure,
            };
            assert_eq!(
                failure.diagnostics[0].code,
                MetaDiagnosticCode::AlreadyExists,
                "{:?}",
                failure.diagnostics
            );
            assert_eq!(
                failure.diagnostics[0].field.as_deref(),
                Some("operations[0].elements[0].name"),
                "{:?}",
                failure.diagnostics
            );
        }
        assert_eq!(fs::read(&fixture.descriptor).unwrap(), owner_before);
    }

    #[test]
    fn retained_template_payload_must_match_its_descriptor_template_type() {
        let fixture = Fixture::new("template-payload-type-mismatch");
        let cancellation = CancellationToken::new();
        let add = fixture.typed_edit(vec![MetaEditOperation::add(
            MetaCollection::Templates,
            None,
            vec![MetaElementInput::named("Main")],
        )
        .unwrap()]);
        MetadataOperations::prepare_mutation(&add, &fixture.context, &cancellation)
            .unwrap()
            .publish(&cancellation)
            .unwrap();
        let child_descriptor = fixture
            .root
            .join("src/Catalogs/Editable/Templates/Main.xml");
        for descriptor in [&fixture.descriptor, &child_descriptor] {
            let bytes = fs::read(descriptor).unwrap();
            let text = String::from_utf8(bytes).unwrap().replace(
                "<TemplateType>SpreadsheetDocument</TemplateType>",
                "<TemplateType>DataCompositionSchema</TemplateType>",
            );
            fs::write(descriptor, text).unwrap();
        }
        let request = fixture.typed_edit(vec![MetaEditOperation::update(
            MetaCollection::Templates,
            None,
            vec![MetaElementUpdateInput {
                name: "Main".into(),
                comment: Some("retained".into()),
                ..MetaElementUpdateInput::default()
            }],
        )
        .unwrap()]);
        let prepared =
            MetadataOperations::prepare_mutation(&request, &fixture.context, &cancellation)
                .unwrap();

        let validation = MetadataOperations::validate(
            prepared.validation_subject(),
            &fixture.context,
            &cancellation,
        );

        assert_eq!(validation.status, MetaValidationStatus::Failed);
        assert!(validation.diagnostics.iter().any(|diagnostic| {
            diagnostic
                .field
                .as_deref()
                .is_some_and(|field| field.starts_with("resources[") && field.ends_with("].bytes"))
        }));
    }

    #[test]
    fn retained_template_footprint_mismatch_is_logical_and_provider_neutral() {
        let fixture = Fixture::new("template-footprint-type-mismatch");
        let cancellation = CancellationToken::new();
        let add = fixture.typed_edit(vec![MetaEditOperation::add(
            MetaCollection::Templates,
            None,
            vec![MetaElementInput::named("Main")],
        )
        .unwrap()]);
        MetadataOperations::prepare_mutation(&add, &fixture.context, &cancellation)
            .unwrap()
            .publish(&cancellation)
            .unwrap();
        let child_descriptor = fixture
            .root
            .join("src/Catalogs/Editable/Templates/Main.xml");
        for descriptor in [&fixture.descriptor, &child_descriptor] {
            let text = String::from_utf8(fs::read(descriptor).unwrap())
                .unwrap()
                .replace(
                    "<TemplateType>SpreadsheetDocument</TemplateType>",
                    "<TemplateType>TextDocument</TemplateType>",
                );
            fs::write(descriptor, text).unwrap();
        }
        let request = fixture.typed_edit(vec![MetaEditOperation::update(
            MetaCollection::Templates,
            None,
            vec![MetaElementUpdateInput {
                name: "Main".into(),
                comment: Some("retained".into()),
                ..MetaElementUpdateInput::default()
            }],
        )
        .unwrap()]);

        let failure =
            match MetadataOperations::prepare_mutation(&request, &fixture.context, &cancellation) {
                Ok(_) => panic!("Template.xml accepted for TextDocument"),
                Err(failure) => failure,
            };

        let diagnostic = &failure.diagnostics[0];
        assert!(diagnostic
            .message
            .contains("Catalog.Editable.Template.Main"));
        assert!(!diagnostic
            .message
            .contains(&fixture.root.to_string_lossy().into_owned()));
        assert_eq!(diagnostic.field.as_deref(), Some("resources.child.payload"));
    }

    #[test]
    fn retained_mandatory_child_payload_cannot_be_wholly_absent() {
        for (label, collection, template_type) in [
            ("form", MetaCollection::Forms, None),
            (
                "spreadsheet",
                MetaCollection::Templates,
                Some("SpreadsheetDocument"),
            ),
            (
                "schema",
                MetaCollection::Templates,
                Some("DataCompositionSchema"),
            ),
            ("text", MetaCollection::Templates, Some("TextDocument")),
            ("binary", MetaCollection::Templates, Some("BinaryData")),
            ("html", MetaCollection::Templates, Some("HTMLDocument")),
        ] {
            let fixture = Fixture::new(&format!("missing-whole-child-payload-{label}"));
            let cancellation = CancellationToken::new();
            let add = fixture.typed_edit(vec![MetaEditOperation::add(
                collection,
                None,
                vec![MetaElementInput::named("Main")],
            )
            .unwrap()]);
            MetadataOperations::prepare_mutation(&add, &fixture.context, &cancellation)
                .unwrap()
                .publish(&cancellation)
                .unwrap();
            let collection_dir = match collection {
                MetaCollection::Forms => "Forms",
                MetaCollection::Templates => "Templates",
                _ => unreachable!(),
            };
            let child_descriptor = fixture
                .root
                .join(format!("src/Catalogs/Editable/{collection_dir}/Main.xml"));
            if let Some(template_type) = template_type {
                for descriptor in [&fixture.descriptor, &child_descriptor] {
                    let text = String::from_utf8(fs::read(descriptor).unwrap())
                        .unwrap()
                        .replace(
                            "<TemplateType>SpreadsheetDocument</TemplateType>",
                            &format!("<TemplateType>{template_type}</TemplateType>"),
                        );
                    fs::write(descriptor, text).unwrap();
                }
            }
            fs::remove_dir_all(
                fixture
                    .root
                    .join(format!("src/Catalogs/Editable/{collection_dir}/Main")),
            )
            .unwrap();
            let request = fixture.typed_edit(vec![MetaEditOperation::update(
                collection,
                None,
                vec![MetaElementUpdateInput {
                    name: "Main".into(),
                    comment: Some("retained".into()),
                    ..MetaElementUpdateInput::default()
                }],
            )
            .unwrap()]);

            let failure = match MetadataOperations::prepare_mutation(
                &request,
                &fixture.context,
                &cancellation,
            ) {
                Ok(_) => panic!("{label} accepted without its mandatory payload"),
                Err(failure) => failure,
            };

            let diagnostic = &failure.diagnostics[0];
            assert!(
                diagnostic.message.contains(&format!(
                    "Catalog.Editable.{}.Main",
                    if collection == MetaCollection::Forms {
                        "Form"
                    } else {
                        "Template"
                    }
                )),
                "{label}: {diagnostic:?}"
            );
            assert_eq!(
                diagnostic.field.as_deref(),
                Some("resources.child.payload"),
                "{label}"
            );
            assert!(
                !diagnostic
                    .message
                    .contains(&fixture.root.to_string_lossy().into_owned()),
                "{label}: {diagnostic:?}"
            );
        }
    }

    #[test]
    fn retained_form_payload_rejects_wrong_namespace_and_version_without_path_leakage() {
        for (label, payload) in [
            (
                "namespace",
                br#"<Form xmlns="urn:not-logform" version="2.20"/>"#.as_slice(),
            ),
            (
                "version",
                br#"<Form xmlns="http://v8.1c.ru/8.3/xcf/logform" version="2.23"/>"#.as_slice(),
            ),
        ] {
            let fixture = Fixture::new(&format!("retained-form-invalid-{label}"));
            let cancellation = CancellationToken::new();
            fixture.publish_form_add("Main");
            fs::write(
                fixture
                    .root
                    .join("src/Catalogs/Editable/Forms/Main/Ext/Form.xml"),
                payload,
            )
            .unwrap();
            let request = fixture.typed_edit(vec![MetaEditOperation::update(
                MetaCollection::Forms,
                None,
                vec![MetaElementUpdateInput {
                    name: "Main".into(),
                    comment: Some("retained".into()),
                    ..MetaElementUpdateInput::default()
                }],
            )
            .unwrap()]);
            let prepared =
                MetadataOperations::prepare_mutation(&request, &fixture.context, &cancellation)
                    .unwrap();

            let validation = MetadataOperations::validate(
                prepared.validation_subject(),
                &fixture.context,
                &cancellation,
            );

            assert_eq!(validation.status, MetaValidationStatus::Failed, "{label}");
            let diagnostic = validation
                .diagnostics
                .iter()
                .find(|diagnostic| {
                    diagnostic
                        .metadata_path
                        .as_ref()
                        .is_some_and(|path| path.as_str() == "Catalog.Editable.Form.Main")
                })
                .unwrap();
            assert!(!diagnostic
                .message
                .contains(&fixture.root.to_string_lossy().into_owned()));
            assert!(
                diagnostic.field.as_deref().is_some_and(
                    |field| field.starts_with("resources[") && field.ends_with("].bytes")
                )
            );
        }
    }

    #[test]
    fn retained_optional_child_module_is_validated_by_its_declared_role() {
        let fixture = Fixture::new("retained-form-invalid-module");
        let cancellation = CancellationToken::new();
        fixture.publish_form_add("Main");
        write_form_module(
            &fixture.root.join("src/Catalogs/Editable/Forms/Main"),
            &[0xff, 0x00, 0x80],
        );
        let request = fixture.typed_edit(vec![MetaEditOperation::update(
            MetaCollection::Forms,
            None,
            vec![MetaElementUpdateInput {
                name: "Main".into(),
                comment: Some("retained".into()),
                ..MetaElementUpdateInput::default()
            }],
        )
        .unwrap()]);
        let prepared =
            MetadataOperations::prepare_mutation(&request, &fixture.context, &cancellation)
                .unwrap();

        let validation = MetadataOperations::validate(
            prepared.validation_subject(),
            &fixture.context,
            &cancellation,
        );

        assert_eq!(validation.status, MetaValidationStatus::Failed);
        assert!(validation.diagnostics.iter().any(|diagnostic| {
            diagnostic
                .metadata_path
                .as_ref()
                .is_some_and(|path| path.as_str() == "Catalog.Editable.Form.Main")
                && diagnostic.message.contains("not UTF-8")
        }));
    }

    #[test]
    fn retained_template_profiles_preserve_and_validate_xml_text_and_binary_payloads() {
        let cases = [
            (
                "spreadsheet",
                "SpreadsheetDocument",
                "Template.xml",
                unica_templates_designer::mxl_root::empty_spreadsheet_document_xml()
                    .into_bytes(),
                unica_metadata::validation_subject::MetadataTemplateType::SpreadsheetDocument,
            ),
            (
                "schema",
                "DataCompositionSchema",
                "Template.xml",
                br#"<DataCompositionSchema xmlns="http://v8.1c.ru/8.1/data-composition-system/schema"/>"#
                    .to_vec(),
                unica_metadata::validation_subject::MetadataTemplateType::DataCompositionSchema,
            ),
            (
                "text",
                "TextDocument",
                "Template.txt",
                "Сохранённый текст".as_bytes().to_vec(),
                unica_metadata::validation_subject::MetadataTemplateType::TextDocument,
            ),
            (
                "binary",
                "BinaryData",
                "Template.bin",
                vec![0xff, 0x00, 0x80, 0x01],
                unica_metadata::validation_subject::MetadataTemplateType::BinaryData,
            ),
        ];
        for (label, template_type, file_name, payload, expected_type) in cases {
            let fixture = Fixture::new(&format!("retained-template-profile-{label}"));
            let cancellation = CancellationToken::new();
            let add = fixture.typed_edit(vec![MetaEditOperation::add(
                MetaCollection::Templates,
                None,
                vec![MetaElementInput::named("Main")],
            )
            .unwrap()]);
            MetadataOperations::prepare_mutation(&add, &fixture.context, &cancellation)
                .unwrap()
                .publish(&cancellation)
                .unwrap();
            let child_descriptor = fixture
                .root
                .join("src/Catalogs/Editable/Templates/Main.xml");
            if template_type != "SpreadsheetDocument" {
                for descriptor in [&fixture.descriptor, &child_descriptor] {
                    let text = String::from_utf8(fs::read(descriptor).unwrap())
                        .unwrap()
                        .replace(
                            "<TemplateType>SpreadsheetDocument</TemplateType>",
                            &format!("<TemplateType>{template_type}</TemplateType>"),
                        );
                    fs::write(descriptor, text).unwrap();
                }
            }
            let ext = fixture
                .root
                .join("src/Catalogs/Editable/Templates/Main/Ext");
            let original = ext.join("Template.xml");
            let payload_path = ext.join(file_name);
            if payload_path != original {
                fs::remove_file(&original).unwrap();
            }
            fs::write(&payload_path, &payload).unwrap();
            let request = fixture.typed_edit(vec![MetaEditOperation::update(
                MetaCollection::Templates,
                None,
                vec![MetaElementUpdateInput {
                    name: "Main".into(),
                    comment: Some("retained".into()),
                    ..MetaElementUpdateInput::default()
                }],
            )
            .unwrap()]);
            let prepared =
                MetadataOperations::prepare_mutation(&request, &fixture.context, &cancellation)
                    .unwrap();
            assert!(prepared
                .validation_subject()
                .resources
                .iter()
                .any(|resource| {
                    matches!(
                        resource.role,
                        unica_metadata::validation_subject::MetadataResourceRole::ChildResource {
                            kind: unica_metadata::validation_subject::MetadataChildResourceKind::TemplateContent { template_type, .. },
                            ..
                        } if template_type == expected_type
                    ) && resource.bytes == payload
                }));
            let validation = MetadataOperations::validate(
                prepared.validation_subject(),
                &fixture.context,
                &cancellation,
            );
            assert_eq!(validation.status, MetaValidationStatus::Passed, "{label}");

            prepared.publish(&cancellation).unwrap();

            assert_eq!(fs::read(payload_path).unwrap(), payload, "{label}");
        }
    }

    #[test]
    fn retained_optional_form_module_and_html_companion_tree_have_closed_valid_footprints() {
        let cancellation = CancellationToken::new();

        let form = Fixture::new("valid-optional-form-module-footprint");
        form.publish_form_add("Main");
        write_form_module(
            &form.root.join("src/Catalogs/Editable/Forms/Main"),
            "Процедура ПриОткрытии()\nКонецПроцедуры".as_bytes(),
        );
        let form_request = form.typed_edit(vec![MetaEditOperation::update(
            MetaCollection::Forms,
            None,
            vec![MetaElementUpdateInput {
                name: "Main".into(),
                comment: Some("retained".into()),
                ..MetaElementUpdateInput::default()
            }],
        )
        .unwrap()]);
        let prepared =
            MetadataOperations::prepare_mutation(&form_request, &form.context, &cancellation)
                .unwrap();
        assert_eq!(
            prepared.validation_subject().child_footprints[0].profile,
            unica_metadata::validation_subject::MetadataChildProfile::Form
        );
        // `Ext/Form` holds the module, so the closure of the payload files
        // carries it as an unnamed nested directory.
        assert_eq!(
            prepared.validation_subject().child_footprints[0].directories,
            vec![
                unica_metadata::validation_subject::MetadataChildDirectoryKind::Root,
                unica_metadata::validation_subject::MetadataChildDirectoryKind::Extension,
                unica_metadata::validation_subject::MetadataChildDirectoryKind::Nested,
            ]
        );
        assert!(prepared
            .validation_subject()
            .resources
            .iter()
            .any(|resource| matches!(
                resource.role,
                unica_metadata::validation_subject::MetadataResourceRole::ChildResource {
                    kind:
                        unica_metadata::validation_subject::MetadataChildResourceKind::FormContent,
                    ordinal: 0,
                    ..
                }
            )));
        assert!(prepared
            .validation_subject()
            .resources
            .iter()
            .any(|resource| matches!(
                resource.role,
                unica_metadata::validation_subject::MetadataResourceRole::ChildResource {
                    kind: unica_metadata::validation_subject::MetadataChildResourceKind::Module,
                    ordinal: 1,
                    ..
                }
            )));
        let validation = MetadataOperations::validate(
            prepared.validation_subject(),
            &form.context,
            &cancellation,
        );
        assert_eq!(validation.status, MetaValidationStatus::Passed);

        let html = Fixture::new("valid-html-companion-footprint");
        let add = html.typed_edit(vec![MetaEditOperation::add(
            MetaCollection::Templates,
            None,
            vec![MetaElementInput::named("Main")],
        )
        .unwrap()]);
        MetadataOperations::prepare_mutation(&add, &html.context, &cancellation)
            .unwrap()
            .publish(&cancellation)
            .unwrap();
        let child_descriptor = html.root.join("src/Catalogs/Editable/Templates/Main.xml");
        for descriptor in [&html.descriptor, &child_descriptor] {
            let text = String::from_utf8(fs::read(descriptor).unwrap())
                .unwrap()
                .replace(
                    "<TemplateType>SpreadsheetDocument</TemplateType>",
                    "<TemplateType>HTMLDocument</TemplateType>",
                );
            fs::write(descriptor, text).unwrap();
        }
        let ext = html.root.join("src/Catalogs/Editable/Templates/Main/Ext");
        fs::write(
            ext.join("Template.xml"),
            br#"<Help xmlns="http://v8.1c.ru/8.3/xcf/extrnprops" version="2.20"><Page>ru</Page></Help>"#,
        )
        .unwrap();
        fs::create_dir_all(ext.join("Template")).unwrap();
        fs::write(
            ext.join("Template/ru.html"),
            br#"<html><head><meta charset="utf-8"/></head><body/></html>"#,
        )
        .unwrap();
        let html_request = html.typed_edit(vec![MetaEditOperation::update(
            MetaCollection::Templates,
            None,
            vec![MetaElementUpdateInput {
                name: "Main".into(),
                comment: Some("retained".into()),
                ..MetaElementUpdateInput::default()
            }],
        )
        .unwrap()]);
        let prepared =
            MetadataOperations::prepare_mutation(&html_request, &html.context, &cancellation)
                .unwrap();
        assert_eq!(
            prepared.validation_subject().child_footprints[0].profile,
            unica_metadata::validation_subject::MetadataChildProfile::Template(
                unica_metadata::validation_subject::MetadataTemplateType::HtmlDocument
            )
        );
        assert_eq!(
            prepared.validation_subject().child_footprints[0].directories,
            vec![
                unica_metadata::validation_subject::MetadataChildDirectoryKind::Root,
                unica_metadata::validation_subject::MetadataChildDirectoryKind::Extension,
                unica_metadata::validation_subject::MetadataChildDirectoryKind::HtmlPages,
            ]
        );
        assert!(prepared
            .validation_subject()
            .resources
            .iter()
            .any(|resource| matches!(
                resource.role,
                unica_metadata::validation_subject::MetadataResourceRole::ChildResource {
                    kind: unica_metadata::validation_subject::MetadataChildResourceKind::TemplateContent {
                        part: unica_metadata::validation_subject::MetadataTemplateResourcePart::Primary,
                        ..
                    },
                    ordinal: 0,
                    ..
                }
            )));
        assert!(prepared
            .validation_subject()
            .resources
            .iter()
            .any(|resource| matches!(
                resource.role,
                unica_metadata::validation_subject::MetadataResourceRole::ChildResource {
                    kind: unica_metadata::validation_subject::MetadataChildResourceKind::TemplateContent {
                        part: unica_metadata::validation_subject::MetadataTemplateResourcePart::HtmlPage,
                        ..
                    },
                    ordinal: 1,
                    ..
                }
            )));
        let validation = MetadataOperations::validate(
            prepared.validation_subject(),
            &html.context,
            &cancellation,
        );
        assert_eq!(
            validation.status,
            MetaValidationStatus::Passed,
            "{:?}",
            validation.diagnostics
        );
    }

    #[test]
    fn child_topology_failures_report_logical_identity_without_provider_paths() {
        let fixture = Fixture::new("child-topology-sanitized-link");
        let cancellation = CancellationToken::new();
        fixture.publish_form_add("Main");
        let ext = fixture.root.join("src/Catalogs/Editable/Forms/Main/Ext");
        let external = fixture.root.join("provider-secret.txt");
        fs::write(&external, b"secret").unwrap();
        let link_result = unica_workspace::test_support::create_file_symlink_for_test(
            &external,
            ext.join("LinkedResource"),
        )
        .expect("symlink fixtures exist on Unix and Windows");
        if link_result.is_err() {
            unica_process::test_support::skip_without_host_capability(
                unica_process::test_support::HostCapability::Symlink,
                "creating a link fixture needs the symlink privilege",
            );
            return;
        }
        let request = fixture.typed_edit(vec![MetaEditOperation::update(
            MetaCollection::Forms,
            None,
            vec![MetaElementUpdateInput {
                name: "Main".into(),
                comment: Some("touch".into()),
                ..MetaElementUpdateInput::default()
            }],
        )
        .unwrap()]);

        let failure =
            match MetadataOperations::prepare_mutation(&request, &fixture.context, &cancellation) {
                Ok(_) => panic!("linked topology unexpectedly prepared"),
                Err(failure) => failure,
            };

        let diagnostic = &failure.diagnostics[0];
        assert!(
            diagnostic.message.contains("Catalog.Editable.Form.Main"),
            "{diagnostic:?}"
        );
        assert!(
            !diagnostic
                .message
                .contains(&fixture.root.to_string_lossy().into_owned()),
            "{diagnostic:?}"
        );
        assert_eq!(
            diagnostic.metadata_path.as_ref(),
            Some(&MetadataAddress::parse_logical("Catalog.Editable.Form.Main").unwrap())
        );
        assert_eq!(
            diagnostic.field.as_deref(),
            Some("resources.child.topology")
        );
    }

    #[test]
    fn retained_child_payload_rejects_unexpected_empty_directory_subtrees() {
        for (label, collection, relative) in [
            ("form", MetaCollection::Forms, "Forms/Main/Ext/Unexpected"),
            (
                "template",
                MetaCollection::Templates,
                "Templates/Main/Ext/Unexpected",
            ),
        ] {
            let fixture = Fixture::new(&format!("unexpected-empty-{label}-subtree"));
            let cancellation = CancellationToken::new();
            let add = fixture.typed_edit(vec![MetaEditOperation::add(
                collection,
                None,
                vec![MetaElementInput::named("Main")],
            )
            .unwrap()]);
            MetadataOperations::prepare_mutation(&add, &fixture.context, &cancellation)
                .unwrap()
                .publish(&cancellation)
                .unwrap();
            fs::create_dir_all(fixture.root.join("src/Catalogs/Editable").join(relative)).unwrap();
            let request = fixture.typed_edit(vec![MetaEditOperation::update(
                collection,
                None,
                vec![MetaElementUpdateInput {
                    name: "Main".into(),
                    comment: Some("retained".into()),
                    ..MetaElementUpdateInput::default()
                }],
            )
            .unwrap()]);

            let failure = match MetadataOperations::prepare_mutation(
                &request,
                &fixture.context,
                &cancellation,
            ) {
                Ok(_) => panic!("{label} accepted an unexpected empty subtree"),
                Err(failure) => failure,
            };

            let diagnostic = &failure.diagnostics[0];
            assert_eq!(
                diagnostic.field.as_deref(),
                Some("resources.child.topology"),
                "{label}"
            );
            assert!(
                !diagnostic
                    .message
                    .contains(&fixture.root.to_string_lossy().into_owned()),
                "{label}: {diagnostic:?}"
            );
        }
    }

    #[test]
    fn child_collection_snapshot_failure_is_provider_neutral() {
        let fixture = Fixture::new("child-collection-snapshot-sanitized");
        let cancellation = CancellationToken::new();
        let external = fixture.root.join("provider-private-forms");
        fs::create_dir_all(&external).unwrap();
        let collection = fixture.root.join("src/Catalogs/Editable/Forms");
        let link_result =
            unica_workspace::test_support::create_dir_symlink_for_test(&external, &collection)
                .expect("symlink fixtures exist on Unix and Windows");
        if link_result.is_err() {
            unica_process::test_support::skip_without_host_capability(
                unica_process::test_support::HostCapability::Symlink,
                "creating a link fixture needs the symlink privilege",
            );
            return;
        }
        let request = fixture.typed_edit(vec![MetaEditOperation::add(
            MetaCollection::Forms,
            None,
            vec![MetaElementInput::named("Main")],
        )
        .unwrap()]);

        let failure =
            match MetadataOperations::prepare_mutation(&request, &fixture.context, &cancellation) {
                Ok(_) => panic!("symlinked child collection unexpectedly prepared"),
                Err(failure) => failure,
            };

        let diagnostic = &failure.diagnostics[0];
        assert!(diagnostic.message.contains("Catalog.Editable.forms"));
        assert!(!diagnostic
            .message
            .contains(&fixture.root.to_string_lossy().into_owned()));
        assert_eq!(diagnostic.metadata_path.as_ref(), Some(&fixture.target));
        assert_eq!(
            diagnostic.field.as_deref(),
            Some("resources.child.collection")
        );
    }

    #[test]
    fn typed_relation_target_is_resolved_and_guarded_against_linked_drift() {
        let fixture = Fixture::new("relation-dependency-drift");
        let cancellation = CancellationToken::new();
        MetadataOperations::prepare_mutation(
            &unica_metadata::request::MetadataRequest::Add(
                unica_metadata::request::MetaAddRequest {
                    source_set: "main".into(),
                    kind: MetadataKind::Catalog,
                    name: "Parent".into(),
                    operations: Vec::new(),
                    dry_run: false,
                },
            ),
            &fixture.context,
            &cancellation,
        )
        .unwrap()
        .publish(&cancellation)
        .unwrap();
        let parent_address = MetadataAddress::parse_logical("Catalog.Parent").unwrap();
        let request = unica_metadata::request::MetadataRequest::Edit(
            unica_metadata::request::MetaEditRequest {
                source_set: "main".into(),
                metadata_path: fixture.target.clone(),
                operations: vec![MetaEditOperation::edit_relations(
                    MetaRelation::Owners,
                    RelationEditMode::Add,
                    vec![MetadataReference {
                        metadata_path: parent_address.clone(),
                    }],
                )
                .unwrap()],
                dry_run: false,
            },
        );
        let prepared =
            MetadataOperations::prepare_mutation(&request, &fixture.context, &cancellation)
                .unwrap();
        assert!(prepared.validation_subject().resources.iter().any(|resource| {
            matches!(&resource.role, unica_metadata::validation_subject::MetadataResourceRole::Dependency { target } if target == &parent_address)
        }));
        let parent_path = fixture.root.join("src/Catalogs/Parent.xml");
        let mut external = fs::read(&parent_path).unwrap();
        external.extend_from_slice(b"\n");
        fs::write(&parent_path, &external).unwrap();

        let failure = match prepared.publish(&cancellation) {
            Ok(_) => panic!("linked target drift unexpectedly published"),
            Err(failure) => failure,
        };

        assert_eq!(
            failure.diagnostics[0].code,
            MetaDiagnosticCode::ConcurrentModification
        );
        assert_eq!(fs::read(&parent_path).unwrap(), external);
    }

    #[test]
    fn typed_relation_dependencies_cover_unchanged_and_new_final_targets() {
        let fixture = Fixture::new("relation-complete-final-graph");
        let cancellation = CancellationToken::new();
        let unchanged = fixture.add_object(MetadataKind::Catalog, "ParentA");
        let added = fixture.add_object(MetadataKind::Catalog, "ParentB");
        MetadataOperations::prepare_mutation(
            &fixture.owners_request(RelationEditMode::Add, vec![unchanged.clone()]),
            &fixture.context,
            &cancellation,
        )
        .unwrap()
        .publish(&cancellation)
        .unwrap();

        let prepared = MetadataOperations::prepare_mutation(
            &fixture.owners_request(RelationEditMode::Add, vec![added.clone()]),
            &fixture.context,
            &cancellation,
        )
        .unwrap();
        let dependencies = prepared
            .validation_subject()
            .resources
            .iter()
            .filter_map(|resource| match &resource.role {
                unica_metadata::validation_subject::MetadataResourceRole::Dependency { target } => {
                    Some(target.as_str())
                }
                _ => None,
            })
            .collect::<Vec<_>>();

        assert!(dependencies.contains(&unchanged.as_str()));
        assert!(dependencies.contains(&added.as_str()));
    }

    #[test]
    fn typed_relation_missing_unchanged_final_target_blocks_unrelated_edit_prepare() {
        let fixture = Fixture::new("relation-unchanged-missing");
        let cancellation = CancellationToken::new();
        let unchanged = fixture.add_object(MetadataKind::Catalog, "Parent");
        MetadataOperations::prepare_mutation(
            &fixture.owners_request(RelationEditMode::Add, vec![unchanged]),
            &fixture.context,
            &cancellation,
        )
        .unwrap()
        .publish(&cancellation)
        .unwrap();
        fs::remove_file(fixture.root.join("src/Catalogs/Parent.xml")).unwrap();

        let failure = match MetadataOperations::prepare_mutation(
            &fixture.edit("Comment", MetaPropertyValue::String("unrelated".into())),
            &fixture.context,
            &cancellation,
        ) {
            Ok(_) => panic!("missing unchanged relation target unexpectedly prepared"),
            Err(failure) => failure,
        };

        assert_eq!(
            failure.diagnostics[0].code,
            MetaDiagnosticCode::TargetNotFound
        );
        assert_eq!(
            failure.diagnostics[0].field.as_deref(),
            Some("relations.owners[0]")
        );
    }

    #[test]
    fn typed_relation_unchanged_final_target_drift_aborts_unrelated_publish() {
        let fixture = Fixture::new("relation-unchanged-drift");
        let cancellation = CancellationToken::new();
        let unchanged = fixture.add_object(MetadataKind::Catalog, "Parent");
        MetadataOperations::prepare_mutation(
            &fixture.owners_request(RelationEditMode::Add, vec![unchanged]),
            &fixture.context,
            &cancellation,
        )
        .unwrap()
        .publish(&cancellation)
        .unwrap();
        let prepared = MetadataOperations::prepare_mutation(
            &fixture.edit("Comment", MetaPropertyValue::String("unrelated".into())),
            &fixture.context,
            &cancellation,
        )
        .unwrap();
        let parent_path = fixture.root.join("src/Catalogs/Parent.xml");
        let mut external = fs::read(&parent_path).unwrap();
        external.extend_from_slice(b"\n");
        fs::write(&parent_path, &external).unwrap();

        let failure = match prepared.publish(&cancellation) {
            Ok(_) => panic!("unchanged relation target drift unexpectedly published"),
            Err(failure) => failure,
        };
        assert_eq!(
            failure.diagnostics[0].code,
            MetaDiagnosticCode::ConcurrentModification
        );
        assert_eq!(fs::read(parent_path).unwrap(), external);
    }

    #[test]
    fn typed_relation_remove_and_replace_guard_only_their_complete_final_graph() {
        let cancellation = CancellationToken::new();

        let remove_fixture = Fixture::new("relation-final-remove");
        let removed = remove_fixture.add_object(MetadataKind::Catalog, "Removed");
        let retained = remove_fixture.add_object(MetadataKind::Catalog, "Retained");
        MetadataOperations::prepare_mutation(
            &remove_fixture.owners_request(
                RelationEditMode::Add,
                vec![removed.clone(), retained.clone()],
            ),
            &remove_fixture.context,
            &cancellation,
        )
        .unwrap()
        .publish(&cancellation)
        .unwrap();
        let prepared = MetadataOperations::prepare_mutation(
            &remove_fixture.owners_request(RelationEditMode::Remove, vec![removed.clone()]),
            &remove_fixture.context,
            &cancellation,
        )
        .unwrap();
        let dependencies = prepared
            .validation_subject()
            .resources
            .iter()
            .filter_map(|resource| match &resource.role {
                unica_metadata::validation_subject::MetadataResourceRole::Dependency { target } => {
                    Some(target)
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        assert!(!dependencies.contains(&&removed));
        assert!(dependencies.contains(&&retained));

        let replace_fixture = Fixture::new("relation-final-replace");
        let replaced = replace_fixture.add_object(MetadataKind::Catalog, "Replaced");
        let replacement = replace_fixture.add_object(MetadataKind::Catalog, "Replacement");
        MetadataOperations::prepare_mutation(
            &replace_fixture.owners_request(RelationEditMode::Add, vec![replaced.clone()]),
            &replace_fixture.context,
            &cancellation,
        )
        .unwrap()
        .publish(&cancellation)
        .unwrap();
        let prepared = MetadataOperations::prepare_mutation(
            &replace_fixture.owners_request(RelationEditMode::Replace, vec![replacement.clone()]),
            &replace_fixture.context,
            &cancellation,
        )
        .unwrap();
        let dependencies = prepared
            .validation_subject()
            .resources
            .iter()
            .filter_map(|resource| match &resource.role {
                unica_metadata::validation_subject::MetadataResourceRole::Dependency { target } => {
                    Some(target)
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        assert!(!dependencies.contains(&&replaced));
        assert!(dependencies.contains(&&replacement));
    }

    #[test]
    fn typed_relation_final_graph_deduplicates_remove_then_add_guards() {
        let fixture = Fixture::new("relation-final-dedup");
        let cancellation = CancellationToken::new();
        let parent = fixture.add_object(MetadataKind::Catalog, "Parent");
        MetadataOperations::prepare_mutation(
            &fixture.owners_request(RelationEditMode::Add, vec![parent.clone()]),
            &fixture.context,
            &cancellation,
        )
        .unwrap()
        .publish(&cancellation)
        .unwrap();
        let request = unica_metadata::request::MetadataRequest::Edit(
            unica_metadata::request::MetaEditRequest {
                source_set: "main".into(),
                metadata_path: fixture.target.clone(),
                operations: vec![
                    MetaEditOperation::edit_relations(
                        MetaRelation::Owners,
                        RelationEditMode::Remove,
                        vec![MetadataReference {
                            metadata_path: parent.clone(),
                        }],
                    )
                    .unwrap(),
                    MetaEditOperation::edit_relations(
                        MetaRelation::Owners,
                        RelationEditMode::Add,
                        vec![MetadataReference {
                            metadata_path: parent.clone(),
                        }],
                    )
                    .unwrap(),
                ],
                dry_run: false,
            },
        );

        let prepared =
            MetadataOperations::prepare_mutation(&request, &fixture.context, &cancellation)
                .unwrap();
        let count = prepared
            .validation_subject()
            .resources
            .iter()
            .filter(|resource| {
                matches!(&resource.role, unica_metadata::validation_subject::MetadataResourceRole::Dependency { target } if target == &parent)
            })
            .count();
        assert_eq!(count, 1);
    }

    #[test]
    fn typed_relation_missing_target_fails_prepare_with_the_exact_target_field() {
        let fixture = Fixture::new("relation-target-missing");
        let cancellation = CancellationToken::new();
        let missing = MetadataAddress::parse_logical("Catalog.Missing").unwrap();
        let request = unica_metadata::request::MetadataRequest::Edit(
            unica_metadata::request::MetaEditRequest {
                source_set: "main".into(),
                metadata_path: fixture.target.clone(),
                operations: vec![MetaEditOperation::edit_relations(
                    MetaRelation::Owners,
                    RelationEditMode::Add,
                    vec![MetadataReference {
                        metadata_path: missing,
                    }],
                )
                .unwrap()],
                dry_run: false,
            },
        );

        let failure =
            match MetadataOperations::prepare_mutation(&request, &fixture.context, &cancellation) {
                Ok(_) => panic!("missing relation target unexpectedly prepared"),
                Err(failure) => failure,
            };

        assert_eq!(
            failure.diagnostics[0].code,
            MetaDiagnosticCode::TargetNotFound
        );
        assert_eq!(
            failure.diagnostics[0].field.as_deref(),
            Some("operations[0].targets[0]")
        );
    }

    #[test]
    fn typed_edit_third_operation_failure_preserves_every_exact_preimage() {
        let fixture = Fixture::new("third-operation-failure");
        let cancellation = CancellationToken::new();
        let descriptor_before = fs::read(&fixture.descriptor).unwrap();
        let owner_before = fs::read(&fixture.owner).unwrap();
        let request = unica_metadata::request::MetadataRequest::Edit(
            unica_metadata::request::MetaEditRequest {
                source_set: "main".into(),
                metadata_path: fixture.target.clone(),
                operations: vec![
                    MetaEditOperation::add(
                        MetaCollection::TabularSections,
                        None,
                        vec![MetaElementInput::named("Lines")],
                    )
                    .unwrap(),
                    MetaEditOperation::add(
                        MetaCollection::Attributes,
                        Some(MetaScope {
                            tabular_section: "Lines".into(),
                        }),
                        vec![MetaElementInput::named("Value")],
                    )
                    .unwrap(),
                    MetaEditOperation::update(
                        MetaCollection::Attributes,
                        None,
                        vec![MetaElementUpdateInput {
                            name: "Missing".into(),
                            synonym: Some(vec![unica_metadata::LocalizedItem::new(
                                "ru",
                                "must not upsert",
                            )]),
                            ..MetaElementUpdateInput::default()
                        }],
                    )
                    .unwrap(),
                ],
                dry_run: false,
            },
        );

        let failure =
            match MetadataOperations::prepare_mutation(&request, &fixture.context, &cancellation) {
                Ok(_) => panic!("failing third typed operation unexpectedly prepared"),
                Err(failure) => failure,
            };

        assert_eq!(failure.diagnostics[0].operation_index, Some(2));
        assert_eq!(
            failure.diagnostics[0].code,
            MetaDiagnosticCode::TargetNotFound
        );
        assert_eq!(fs::read(&fixture.descriptor).unwrap(), descriptor_before);
        assert_eq!(fs::read(&fixture.owner).unwrap(), owner_before);
    }

    #[test]
    fn typed_edit_cancellation_never_changes_descriptor_bytes() {
        let fixture = Fixture::new("cancellation");
        let before = fs::read(&fixture.descriptor).unwrap();
        let request = fixture.edit("Comment", MetaPropertyValue::String("cancelled".into()));

        let cancelled_before_prepare = CancellationToken::new();
        cancelled_before_prepare.cancel();
        let failure = match MetadataOperations::prepare_mutation(
            &request,
            &fixture.context,
            &cancelled_before_prepare,
        ) {
            Ok(_) => panic!("cancelled metadata edit unexpectedly prepared"),
            Err(failure) => failure,
        };
        assert_eq!(
            failure.diagnostics[0].code,
            MetaDiagnosticCode::ProviderUnavailable
        );
        assert_eq!(fs::read(&fixture.descriptor).unwrap(), before);

        let publish_cancellation = CancellationToken::new();
        let prepared =
            MetadataOperations::prepare_mutation(&request, &fixture.context, &publish_cancellation)
                .unwrap();
        publish_cancellation.cancel();
        let failure = match prepared.publish(&publish_cancellation) {
            Ok(_) => panic!("cancelled metadata edit unexpectedly published"),
            Err(failure) => failure,
        };
        assert_eq!(
            failure.diagnostics[0].code,
            MetaDiagnosticCode::ProviderUnavailable
        );
        assert_eq!(fs::read(&fixture.descriptor).unwrap(), before);
    }

    #[test]
    fn typed_edit_reports_rollback_failed_without_overwriting_external_bytes() {
        let fixture = Fixture::new("rollback-failed");
        let cancellation = CancellationToken::new();
        let request = fixture.edit("Comment", MetaPropertyValue::String("changed".into()));
        let prepared =
            MetadataOperations::prepare_mutation(&request, &fixture.context, &cancellation)
                .unwrap();
        let external = b"external bytes retained after rollback conflict".to_vec();
        let hook_bytes = external.clone();

        let failure = match with_before_rollback_mutation_hook(
            move |path| fs::write(path, &hook_bytes).unwrap(),
            || {
                with_commit_failpoint(CommitFailpoint::PostWriteValidation, || {
                    prepared.publish(&cancellation)
                })
            },
        ) {
            Ok(_) => panic!("metadata edit rollback-conflict failpoint unexpectedly published"),
            Err(failure) => failure,
        };

        assert_eq!(
            failure.diagnostics[0].code,
            MetaDiagnosticCode::RollbackFailed
        );
        assert_eq!(fs::read(&fixture.descriptor).unwrap(), external);
        assert!(!failure.diagnostics[0]
            .message
            .contains(fixture.root.to_string_lossy().as_ref()));
    }
}
