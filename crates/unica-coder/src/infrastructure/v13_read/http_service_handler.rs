//! Bind HTTP operations to methods of their own service module.
use super::*;
use unica_metadata::event::BindingFact;

pub(super) type HttpMethodBindings = BTreeMap<String, Vec<HandleProjection>>;

struct HttpHandlerDeclaration {
    template: String,
    operation: String,
    handler: String,
}

fn http_handler_declarations(
    payload: &Value,
) -> BTreeMap<(String, String), Option<HttpHandlerDeclaration>> {
    let templates = payload
        .pointer("/details/details/urlTemplates")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let mut template_names = BTreeSet::new();
    let mut ambiguous_templates = BTreeSet::new();
    for template in templates {
        if let Some(name) = template.get("name").and_then(Value::as_str) {
            let folded = name.to_lowercase();
            if !template_names.insert(folded.clone()) {
                ambiguous_templates.insert(folded);
            }
        }
    }

    let mut declarations = BTreeMap::new();
    for template in templates {
        let template_name = template
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let folded = template_name.to_lowercase();
        let ambiguous = ambiguous_templates.contains(&folded);
        for method in template
            .get("methods")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let (Some(operation), Some(handler)) = (
                method.get("name").and_then(Value::as_str),
                method.get("handler").and_then(Value::as_str),
            ) else {
                continue;
            };
            declarations
                .entry((folded.clone(), operation.to_lowercase()))
                .and_modify(|previous| *previous = None)
                .or_insert_with(|| {
                    (!ambiguous).then(|| HttpHandlerDeclaration {
                        template: template_name.to_owned(),
                        operation: operation.to_owned(),
                        handler: handler.to_owned(),
                    })
                });
        }
    }
    declarations
}

type HttpHandlerTargets = BTreeMap<String, Option<String>>;

fn http_handler_targets(module: &ModuleProjectionSet) -> HttpHandlerTargets {
    let mut targets = BTreeMap::new();
    for method in module.methods() {
        targets
            .entry(method.name.to_lowercase())
            .and_modify(|previous| *previous = None)
            .or_insert_with(|| Some(method.at.clone()));
    }
    targets
}

fn http_handler_target<'a>(targets: &'a HttpHandlerTargets, handler: &str) -> Option<&'a str> {
    targets
        .get(&handler.to_lowercase())
        .and_then(Option::as_deref)
        .filter(|target| {
            crate::infrastructure::v13_read_projection::safe_prop(
                "implementationAt",
                &json!(target),
            )
        })
}

impl LogicalViewReadAuthority<'_> {
    pub(super) fn http_service_view(
        &self,
        route: &LogicalTreeRoute,
        payload: Value,
        admitted: &ViewSourceSnapshot,
    ) -> Result<NodeViewData, ViewError> {
        let at = route.at();
        let relevant = matches!(at.segments(), [owner, template, operation]
            if owner.kind() == NodeKind::HttpService && owner.name().is_some()
                && template.kind() == NodeKind::UrlTemplate && operation.kind() == NodeKind::Method);
        let declarations = if relevant {
            http_handler_declarations(&payload)
        } else {
            BTreeMap::new()
        };
        let projected =
            crate::infrastructure::v13_read_projection::project_typed_payload_for_source(
                route,
                payload,
                self.read.source_set_kind(),
            )?;
        if !relevant {
            return Ok(projected);
        }
        let mut targets = None;
        let mut resolve =
            |template: &str, operation: &str| -> Result<(Option<String>, Vec<String>), ViewError> {
                let Some(declaration) =
                    declarations.get(&(template.to_lowercase(), operation.to_lowercase()))
                else {
                    return Ok((None, Vec::new()));
                };
                let Some(declaration) = declaration else {
                    return Ok((None, vec!["handler declaration is ambiguous".into()]));
                };
                if declaration.handler.is_empty() {
                    return Ok((None, Vec::new()));
                }
                if targets.is_none() {
                    match self.read_http_handler_targets(&at.prefix(1), admitted) {
                        Ok(found) => targets = Some(found),
                        Err(error)
                            if error.code() == RefusalCode::NotFound
                                || error.detail() == Some(RefusalDetail::SourceUnreadable)
                                || (error.code().outcome_depends_on_detail()
                                    && error.detail().is_none()) =>
                        {
                            return Ok((
                                None,
                                vec![format!("HTTP procedure is unavailable: {error}")],
                            ));
                        }
                        Err(error) => return Err(error),
                    }
                }
                match targets
                    .as_ref()
                    .and_then(|targets| http_handler_target(targets, &declaration.handler))
                {
                    Some(target) => Ok((Some(target.to_owned()), Vec::new())),
                    None => Ok((
                        None,
                        vec!["HTTP procedure has no unique readable method".into()],
                    )),
                }
            };
        match projected {
            NodeViewData::Collection(collection) => Ok(NodeViewData::Collection(
                collection.try_map_items(|mut row| {
                    let address = row
                        .get("at")
                        .and_then(Value::as_str)
                        .and_then(|at| QualifiedAddress::parse(at).ok())
                        .ok_or_else(|| {
                            ViewError::detailed(
                                RefusalDetail::SourceUnreadable,
                                "HTTP operation has no address",
                            )
                        })?;
                    let (target, limits) = resolve(
                        address.segments()[1].name().unwrap_or_default(),
                        address.segments()[2].name().unwrap_or_default(),
                    )?;
                    if let Some(target) = target {
                        row["props"]["implementationAt"] = json!(target);
                    }
                    if !limits.is_empty() {
                        row.as_object_mut()
                            .expect("operation row")
                            .entry("limits")
                            .or_insert_with(|| json!([]))
                            .as_array_mut()
                            .expect("operation limits")
                            .extend(limits.into_iter().map(Value::String));
                    }
                    Ok::<_, ViewError>(row)
                })?,
            )),
            projected => {
                let (target, limits) = resolve(
                    at.segments()[1].name().unwrap_or_default(),
                    at.segments()[2].name().unwrap_or_default(),
                )?;
                let projected = projected.with_additional_limits(limits);
                Ok(match target {
                    Some(target) => projected.with_prop("implementationAt", json!(target)),
                    None => projected,
                })
            }
        }
    }

    fn read_http_handler_targets(
        &self,
        owner: &QualifiedAddress,
        admitted: &ViewSourceSnapshot,
    ) -> Result<HttpHandlerTargets, ViewError> {
        let module =
            QualifiedAddress::parse(&format!("{owner}.Module.HTTPService")).map_err(|error| {
                ViewError::detailed(RefusalDetail::SourceUnreadable, error.to_string())
            })?;
        let route = route_logical_address(&module, self.profile).map_err(|error| {
            ViewError::detailed(RefusalDetail::SourceUnreadable, error.to_string())
        })?;
        let capability = route.module().ok_or_else(|| {
            ViewError::detailed(
                RefusalDetail::SourceUnreadable,
                "HTTP service has no module capability",
            )
        })?;
        self.verify_module_owner(&module, capability, admitted)?;
        let projection = self.module_projection(&module, capability, admitted)?;
        Ok(http_handler_targets(&projection))
    }

    pub(super) fn http_method_bindings(
        &self,
        module: &QualifiedAddress,
        projection: &ModuleProjectionSet,
        admitted: &ViewSourceSnapshot,
    ) -> Result<HttpMethodBindings, ViewError> {
        let owner = module.prefix(1);
        let route = route_logical_address(&owner, self.profile)
            .map_err(|error| ViewError::new(RefusalCode::NotFound, error.to_string()))?;
        let payload = match self.typed_payload_for(&route, admitted) {
            Ok(payload) => payload,
            Err(error)
                if error.code() == RefusalCode::NotFound
                    || error.detail() == Some(RefusalDetail::SourceUnreadable) =>
            {
                return Ok(BTreeMap::new());
            }
            Err(error) => return Err(error),
        };
        let targets = http_handler_targets(projection);
        let mut bindings = BTreeMap::<String, Vec<HandleProjection>>::new();
        for declaration in http_handler_declarations(&payload).into_values().flatten() {
            self.read_checkpoint()?;
            let Some(target) = http_handler_target(&targets, &declaration.handler) else {
                continue;
            };
            let Ok(at) = QualifiedAddress::parse(&format!(
                "{owner}.URLTemplate.{}.Method.{}",
                declaration.template, declaration.operation
            )) else {
                continue;
            };
            bindings
                .entry(target.to_owned())
                .or_default()
                .push(HandleProjection {
                    owner: "httpMethod".to_owned(),
                    event: "Request".to_owned(),
                    at: at.to_string(),
                    binding: BindingFact::Property,
                    call_type: None,
                });
        }
        Ok(bindings)
    }
}
