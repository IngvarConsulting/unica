//! Данные, привязки и представление форм.

use super::*;
use unica_bsl::projection::EventState;
use unica_source_contract::ScriptVariant;

/// Declared source of a managed form table row.
#[derive(Debug, PartialEq, Eq)]
pub enum FormRowSource {
    DynamicList(MetadataAddress),
    Tree(Vec<(String, Option<String>)>),
    Collection(Vec<(String, Option<String>)>),
    TabularSection {
        owner: MetadataAddress,
        name: String,
    },
    RecordSet(MetadataAddress),
}

fn form_row_source(
    attribute: &unica_forms::facts::FormInfoAttribute,
    section: Option<&str>,
) -> Option<FormRowSource> {
    if let Some(settings) = &attribute.dynamic_list {
        if section.is_some() || settings.manual_query == Some(true) || !settings.limits.is_empty() {
            return None;
        }
        return MetadataAddress::parse_logical(settings.main_table.as_deref()?)
            .ok()
            .map(FormRowSource::DynamicList);
    }
    let ty = attribute.completion_type.as_deref()?;
    if matches!(ty, "ValueTree" | "ValueTable") && section.is_none() {
        let fields = attribute
            .columns
            .iter()
            .filter(|column| unica_metadata::identifier::is_1c_identifier(&column.name))
            .map(|column| (column.name.clone(), column.completion_type.clone()))
            .collect();
        return Some(if ty == "ValueTree" {
            FormRowSource::Tree(fields)
        } else {
            FormRowSource::Collection(fields)
        });
    }
    let (family, object) = ty.split_once('.')?;
    if !unica_metadata::identifier::is_1c_identifier(object) {
        return None;
    }
    if let Some(section) = section {
        let kind = family.strip_suffix("Object")?;
        let (_, declaration) = unica_address::kinds::declared(kind)?;
        if !declaration.child_order?.contains(&"TabularSection") {
            return None;
        }
        let owner = MetadataAddress::parse_logical(&format!("{kind}.{object}")).ok()?;
        return Some(FormRowSource::TabularSection {
            owner,
            name: section.to_owned(),
        });
    }
    let kind = family.strip_suffix("RecordSet")?;
    if unica_forms::events::MainAttributeKind::from_type_name(ty)
        != unica_forms::events::MainAttributeKind::PersistentRecord
    {
        return None;
    }
    MetadataAddress::parse_logical(&format!("{kind}.{object}"))
        .ok()
        .map(FormRowSource::RecordSet)
}

fn form_event_projections(
    form_at: &QualifiedAddress,
    data: &FormInfoData,
    module: &ModuleProjectionSet,
    script_variant: ScriptVariant,
) -> Result<Vec<EventProjection>, ViewError> {
    let mut evidence = FormEventEvidence::from_info(data);
    evidence.context.metadata_owner = form_at.segments().first().map(AddressSegment::kind);
    let inputs = form_semantic_inputs(&form_at.to_string(), &evidence);
    project_property_events_from_projection(&evidence, &inputs, module, script_variant)
        .map_err(|error| ViewError::new(error.code(), error.to_string()))
}

impl<'a> LogicalViewReadAuthority<'a> {
    fn completion_form_data(
        &self,
        module: &QualifiedAddress,
    ) -> Result<Arc<FormInfoData>, ViewError> {
        let form = module.prefix(module.segments().len() - 1);
        let target = MetadataAddress::parse_logical(&form.logical_path()).map_err(|error| {
            ViewError::detailed(RefusalDetail::SourceUnreadable, error.to_string())
        })?;
        let admitted = self.snapshot(&form)?;
        self.verify_registered_owner(&target, &admitted)?;
        self.form_data(&target, &admitted)
    }

    /// Names and declared display types available in the form module.
    pub fn completion_form_attributes(
        &self,
        module: &QualifiedAddress,
    ) -> Result<Vec<(String, Option<String>)>, ViewError> {
        let data = self.completion_form_data(module)?;
        Ok(data
            .attributes
            .iter()
            .map(|attribute| (attribute.name.clone(), attribute.completion_type.clone()))
            .collect())
    }

    /// Source of the current row of the named managed form table.
    pub fn completion_row_source(
        &self,
        module: &QualifiedAddress,
        table: &str,
    ) -> Result<Option<FormRowSource>, ViewError> {
        let data = self.completion_form_data(module)?;
        let Some((attribute, section)) = data.bound_table_attribute(table) else {
            return Ok(None);
        };
        if matches!(
            attribute.completion_type.as_deref(),
            Some("ValueTree" | "ValueTable")
        ) && section.is_none()
        {
            if let Some(issue) = attribute.columns_issue {
                return Err(ViewError::detailed(
                    RefusalDetail::SourceUnreadable,
                    issue.reason(),
                ));
            }
        }
        Ok(form_row_source(attribute, section))
    }

    pub fn completion_list_source(
        &self,
        module: &QualifiedAddress,
        table: &str,
    ) -> Result<Option<MetadataAddress>, ViewError> {
        Ok(match self.completion_row_source(module, table)? {
            Some(FormRowSource::DynamicList(target)) => Some(target),
            _ => None,
        })
    }

    pub(super) fn form_method_bindings(
        &self,
        module_at: &QualifiedAddress,
        module: &ModuleProjectionSet,
        admitted: &ViewSourceSnapshot,
    ) -> Result<BTreeMap<String, Vec<Value>>, ViewError> {
        let form_at = module_at.prefix(module_at.segments().len() - 1);
        let target = MetadataAddress::parse_logical(&form_at.logical_path()).map_err(|error| {
            ViewError::detailed(RefusalDetail::SourceUnreadable, error.to_string())
        })?;
        let data = self.form_data(&target, admitted)?;
        let mut bindings = BTreeMap::<String, Vec<Value>>::new();
        for event in form_event_projections(&form_at, &data, module, ScriptVariant::Russian)? {
            if !matches!(event.state, EventState::Implemented | EventState::Invalid)
                || QualifiedAddress::parse(&event.at).is_err()
            {
                continue;
            }
            let references = event
                .implementation_at
                .into_iter()
                .map(|at| (at, event.call_type.clone()))
                .chain(event.handlers.into_iter().filter_map(|handler| {
                    handler.implementation_at.map(|at| (at, handler.call_type))
                }));
            for (method_at, call_type) in references {
                let mut item = json!({
                    "at": event.at,
                    "kind": NodeKind::Event.as_str(),
                    "title": event.event_id,
                    "state": event.state,
                });
                if let Some(call_type) = call_type {
                    item["callType"] = Value::String(call_type);
                }
                bindings.entry(method_at).or_default().push(item);
            }
        }
        Ok(bindings)
    }

    /// One parsed `Form.xml` per admitted revision and form target: every
    /// item, attribute, command and event address under the form shares it.
    pub(super) fn form_data(
        &self,
        target: &MetadataAddress,
        admitted: &ViewSourceSnapshot,
    ) -> Result<Arc<FormInfoData>, ViewError> {
        let key = OwnerProofCacheKey {
            revision: RevisionCacheKey {
                source_set_identity: admitted.source_set_identity.clone(),
                revision: admitted.revision.clone(),
            },
            owner: target.as_str().to_string(),
        };
        let mut cache = self.form_data.lock().map_err(|_| {
            ViewError::detailed(RefusalDetail::CachePoisoned, "form cache is poisoned")
        })?;
        if let Some(data) = cache.get(&key) {
            return Ok(Arc::clone(data));
        }
        let data = Arc::new(self.read.form_data(
            target,
            Some(self.platform_profile().line()),
            &mut || self.read_checkpoint(),
        )?);
        cache.insert(key, Arc::clone(&data));
        Ok(data)
    }

    pub(super) fn form_bindings(
        &self,
        module_at: &QualifiedAddress,
        admitted: &ViewSourceSnapshot,
    ) -> Result<Vec<FormEventBindingInput>, ViewError> {
        let module_at_text = module_at.to_string();
        let form_at = module_at_text
            .rsplit_once(".Module.Form")
            .map(|(form, _)| form)
            .ok_or_else(|| {
                ViewError::new(
                    RefusalCode::ProviderUnavailable,
                    "form module address is invalid",
                )
            })?;
        let form = QualifiedAddress::parse(form_at).map_err(|error| {
            ViewError::detailed(RefusalDetail::SourceUnreadable, error.to_string())
        })?;
        let metadata_path =
            MetadataAddress::parse_logical(&form.logical_path()).map_err(|error| {
                ViewError::detailed(RefusalDetail::SourceUnreadable, error.to_string())
            })?;
        if self
            .read
            .inherited_resource(&metadata_path, "Form.xml")?
            .is_some()
        {
            return Err(ViewError::new(
                RefusalCode::NotFound,
                format!(
                    "`{module_at}` belongs to a borrowed form whose content the extension does not carry: there is no `Form.xml`, and the platform keeps no form module without it; read the parent named by props.extends of `{}`",
                    extension_object(module_at)
                ),
            ));
        }
        let data = self.form_data(&metadata_path, admitted)?;
        Ok(form_semantic_inputs(form_at, &FormEventEvidence::from_info(&data)).bindings)
    }

    pub(super) fn form_view(
        &self,
        route: &LogicalTreeRoute,
        admitted: &ViewSourceSnapshot,
    ) -> Result<NodeViewData, ViewError> {
        let target = route.reader_metadata_path().ok_or_else(|| {
            ViewError::new(
                RefusalCode::ProviderUnavailable,
                "form route has no typed target",
            )
        })?;
        self.verify_registered_owner(target, admitted)?;
        let data = self.form_data(target, admitted)?;
        let form_at =
            QualifiedAddress::parse(&format!("{}:{}", route.at().source_set(), target.as_str()))
                .map_err(|error| {
                    ViewError::detailed(RefusalDetail::SourceUnreadable, error.to_string())
                })?;
        let module_at =
            QualifiedAddress::parse(&format!("{form_at}.Module.Form")).map_err(|error| {
                ViewError::detailed(RefusalDetail::SourceUnreadable, error.to_string())
            })?;
        let capability = self.profile.module_capability(&module_at).ok_or_else(|| {
            ViewError::detailed(
                RefusalDetail::ProviderAbsent,
                "form module capability is absent from the platform profile",
            )
        })?;
        self.verify_module_owner(&module_at, capability, admitted)?;
        let module = self.module_projection(&module_at, capability, admitted)?;
        let events =
            form_event_projections(&form_at, &data, &module, self.script_variant_for_events()?)?;
        let payload = crate::infrastructure::v13_read_port::form_payload_value(&data)?;
        let projected =
            crate::infrastructure::v13_read_projection::project_typed_payload_with_form_events(
                route, payload, &events,
            )?;
        let setting = route.at().segments().get(form_at.segments().len());
        if setting.is_some_and(|part| {
            part.kind() == NodeKind::Setting
                && matches!(part.name(), Some("CommandInterface" | "CommandSet"))
        }) {
            if let NodeViewData::Collection(collection) = projected {
                let mut links = BTreeMap::new();
                return Ok(NodeViewData::Collection(collection.try_map_items(
                    |mut row| -> Result<Value, ViewError> {
                        let Some(reference) = row.get("command").and_then(Value::as_str) else {
                            return Ok(row);
                        };
                        self.read_checkpoint()?;
                        let command_at = links.entry(reference.to_owned()).or_insert_with(|| {
                            self.form_setting_command_link(&form_at, &data, reference, admitted)
                        });
                        self.read_checkpoint()?;
                        if let Some(command_at) = command_at {
                            row["commandAt"] = json!(command_at.to_string());
                        }
                        Ok(row)
                    },
                )?));
            }
        }
        Ok(projected)
    }

    fn form_setting_command_link(
        &self,
        form: &QualifiedAddress,
        data: &FormInfoData,
        reference: &str,
        admitted: &ViewSourceSnapshot,
    ) -> Option<QualifiedAddress> {
        if let Some(name) = reference.strip_prefix("Form.Command.") {
            if data
                .command_composition
                .local_commands
                .iter()
                .any(|command| command == name)
            {
                return QualifiedAddress::parse(&format!("{form}.Command.{name}")).ok();
            }
            return None;
        }
        if !crate::infrastructure::v13_read_projection::named_interface_command(reference) {
            return None;
        }
        let at = QualifiedAddress::parse(&format!("{}:{reference}", form.source_set())).ok()?;
        let route = route_logical_address(&at, self.profile).ok()?;
        let target = route.reader_metadata_path()?;
        self.verify_registered_owner(target, admitted).ok()?;
        Some(at)
    }
}
