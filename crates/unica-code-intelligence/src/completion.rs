//! Completion of BSL code in Unica's own model: the names the code at a
//! position can use, from the module's own parse, the metadata of its source
//! set and the platform's global context.
//!
//! A position is a byte offset of the text being edited; the answer names
//! the byte range its items replace. What lies beyond the module comes from
//! [`CompletionSources`]; nothing of an analysis provider is asked.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use unica_address::module_routes::ModuleRole;
use unica_address::source_target::{
    metadata_collection_kind, metadata_collection_names, metadata_kind_has_objects,
    metadata_manager_kinds,
};
use unica_bindings::projection::{CompletionContexts, CompletionSite};
use unica_bsl::projection::{CommonModuleProperties, MethodArea};
pub use unica_bsl_parser::TokenClass;
use unica_bsl_parser::{parse, EditorSymbol, EditorSymbolKind, ParsedModule, ReceiverSegment};
pub use unica_bsl_types::PlatformCatalog;

pub fn semantic_tokens(
    text: &str,
    namespaces: &BTreeSet<String>,
) -> Vec<unica_bsl_parser::ClassifiedToken> {
    parse(text).classified_tokens_with_namespaces(namespaces)
}
use unica_bsl_types::{PlatformType, Signature, TypeName};
use unica_source_contract::ScriptVariant;

pub use unica_code_model::completion::{
    Completion, CompletionEdit, CompletionItem, CompletionKind, CompletionMethod,
    CompletionRecommendation,
};

/// A method or property of the platform's global context.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlatformMember {
    pub name: String,
    pub english_name: Option<String>,
    pub description: Option<String>,
    pub method: bool,
    /// Parameter names of a method's first syntax variant.
    pub parameters: Vec<String>,
}

#[derive(Default)]
pub struct PlatformCompletion {
    pub globals: Vec<PlatformMember>,
    pub catalog: Option<PlatformCatalog>,
}

/// Members of a metadata object a module can reach through it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ObjectMembers {
    pub tabular_column_types: BTreeMap<(String, String), String>,
    pub attributes: Vec<String>,
    pub attribute_types: BTreeMap<String, String>,
    /// Each tabular section with its columns.
    pub tabular_sections: Vec<(String, Vec<String>)>,
}

pub struct FormTableRow {
    pub type_name: &'static str,
    pub fields: Vec<FormRowField>,
}

pub struct FormRowField {
    pub name: String,
    pub alias: Option<String>,
    pub type_name: Option<String>,
}

pub struct FormAttributes {
    pub owner: String,
    pub attributes: Vec<(String, Option<String>)>,
}

/// The metadata object a module belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleOwner {
    pub kind: String,
    pub name: String,
    /// A form module: the object is reached as `Объект`, not as
    /// `ЭтотОбъект`, and its attributes are not names of the module.
    pub form: bool,
}

/// Proved relationship to the common module that resolves at this site.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApiBoundary {
    SameSubsystem,
    SameLibrary,
    Outside,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportedMethod {
    pub compilation: CompletionSite,
    pub name: String,
    pub signature: String,
    pub area: Option<MethodArea>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommonModuleApi {
    pub boundary: ApiBoundary,
    pub methods: Vec<ExportedMethod>,
}

pub fn module_recommendation(
    boundary: ApiBoundary,
    areas: &[Option<MethodArea>],
) -> Option<CompletionRecommendation> {
    if boundary == ApiBoundary::Unknown {
        return None;
    }
    if areas.is_empty() {
        return Some(CompletionRecommendation {
            group: 2,
            source: None,
            reason: "У модуля нет экспортных методов",
        });
    }
    areas
        .iter()
        .map(|area| method_recommendation(*area, boundary))
        .min_by_key(|advice| advice.map_or(0, |advice| advice.group))
        .flatten()
        .map(|advice| CompletionRecommendation {
            group: advice.group,
            source: None,
            reason: "У модуля нет рекомендуемых экспортных методов в этом контексте",
        })
}

fn method_recommendation(
    area: Option<MethodArea>,
    boundary: ApiBoundary,
) -> Option<CompletionRecommendation> {
    use ApiBoundary::{SameLibrary, SameSubsystem, Unknown};
    let (group, reason) = match (area, boundary) {
        (_, Unknown) | (Some(MethodArea::Public), _) => return None,
        (Some(MethodArea::Internal), SameSubsystem | SameLibrary) => return None,
        (Some(MethodArea::Private) | None, SameSubsystem) => return None,
        (Some(MethodArea::Internal), _) => (1, "Служебный API другой библиотеки"),
        (Some(MethodArea::Private), _) => (2, "Внутренний метод другой подсистемы"),
        (Some(MethodArea::CrossSubsystem), _) => (1, "Специальный интеграционный вызов"),
        (Some(MethodArea::Override), _) => (1, "Точка переопределения"),
        (Some(MethodArea::Deprecated), _) => (2, "Устаревший метод"),
        (None, _) => (2, "Экспорт вне программного интерфейса"),
    };
    Some(CompletionRecommendation {
        group,
        reason,
        source: None,
    })
}

/// Language preference and where it came from.
#[derive(Clone, Copy, Debug)]
pub enum PlatformNamePreference {
    ScriptVariant(ScriptVariant),
    ClientLocale(ScriptVariant),
}

impl PlatformNamePreference {
    fn variant(self) -> ScriptVariant {
        match self {
            Self::ScriptVariant(variant) | Self::ClientLocale(variant) => variant,
        }
    }

    fn recommendation(self) -> CompletionRecommendation {
        let (source, reason) = match self {
            Self::ScriptVariant(ScriptVariant::Russian) => {
                ("scriptVariant", "Встроенный язык Русский")
            }
            Self::ScriptVariant(ScriptVariant::English) => {
                ("scriptVariant", "Встроенный язык Английский")
            }
            Self::ClientLocale(ScriptVariant::Russian) => ("clientLocale", "Язык клиента Русский"),
            Self::ClientLocale(ScriptVariant::English) => {
                ("clientLocale", "Язык клиента Английский")
            }
        };
        CompletionRecommendation {
            group: 1,
            reason,
            source: Some(source),
        }
    }
}

/// What completion knows beyond the module text.
pub trait CompletionSources {
    /// Members of the platform's global context; empty while they are not
    /// known yet.
    fn platform_members(&self) -> &[PlatformMember];
    /// The preferred spelling of bilingual platform members for this module.
    fn platform_name_preference(&self) -> Option<PlatformNamePreference> {
        None
    }
    fn display_language(&self) -> Option<ScriptVariant> {
        None
    }
    fn platform_catalog(&self) -> Option<&PlatformCatalog> {
        None
    }
    /// Names of the registered objects of `kind` (`CommonModule`, `Catalog`).
    fn metadata_names(&self, kind: &str) -> Vec<String>;
    /// The text of a common module, by its registered name.
    fn common_module_text(&self, name: &str) -> Option<String>;
    fn manager_module_text(&self, kind: &str, name: &str) -> Option<String>;
    fn common_module_recommendations(
        &self,
        names: &[String],
        _scope_size: usize,
    ) -> Vec<Option<CompletionRecommendation>> {
        vec![None; names.len()]
    }
    fn caller_role(&self) -> Option<ModuleRole> {
        None
    }
    fn caller_owner_kind(&self) -> Option<unica_address::address::NodeKind> {
        None
    }
    fn caller_manager_owner(&self) -> Option<ModuleOwner> {
        None
    }
    fn caller_common_module(&self) -> Option<String> {
        None
    }
    fn common_module_properties(&self, _name: &str) -> Option<CommonModuleProperties> {
        None
    }
    fn common_module_api(&self, _name: &str) -> Option<CommonModuleApi> {
        None
    }
    fn form_table_row(&self, _table: &str) -> Option<FormTableRow> {
        None
    }

    fn form_attributes(&self) -> Option<FormAttributes> {
        None
    }
    fn predefined_names(&self, _kind: &str, _name: &str) -> Vec<String> {
        Vec::new()
    }
    fn common_attribute_names(&self, _kind: &str, _name: &str) -> Vec<String> {
        Vec::new()
    }
    fn object_members(&self, kind: &str, name: &str) -> Option<ObjectMembers>;
    /// An object type in a registered XDTO package.
    fn xdto_type(&self, _lookup: XdtoTypeLookup<'_>) -> Option<XdtoType> {
        None
    }
    /// The object whose object module or form module is being edited.
    fn module_owner(&self) -> Option<ModuleOwner>;
    /// The request is no longer wanted: stop and answer nothing.
    fn cancelled(&self) -> bool;
}

/// How deep a variable's type is followed through loops and assignments.
// resource-limit: lsp.completion-inference-depth
// class: step
// unit: count
// scope: request
// value: 4
// resource: Шаги, на которые дополнение прослеживает тип переменной через циклы и присваивания.
// status: unproven
// origin: #2578
// problem: неизвестно
// on-reach: тип не выводится, и членов объекта в списке нет
// issue: #2578
const MAX_INFERENCE_DEPTH: usize = 4;

#[derive(Default)]
struct Items {
    items: Vec<CompletionItem>,
    common_modules: std::ops::Range<usize>,
    common_module_names: Vec<String>,
    seen: BTreeSet<String>,
    exact_name: Option<String>,
    platform_site: Option<CompletionSite>,
}

impl Items {
    fn accepts(&self, label: &str) -> bool {
        self.exact_name
            .as_deref()
            .is_none_or(|wanted| unica_bsl_parser::symbols::same_name(wanted, label))
    }

    fn exact_match_found(&self) -> bool {
        self.exact_name.is_some() && !self.items.is_empty()
    }
    fn push(
        &mut self,
        label: &str,
        kind: CompletionKind,
        rank: u8,
        detail: Option<String>,
        method: Option<CompletionMethod>,
    ) {
        self.add(CompletionItem {
            label: label.to_owned(),
            edit: None,
            kind,
            rank,
            detail,
            method,
            recommendation: None,
        });
    }

    fn platform_pair(
        &mut self,
        (russian, english): (&str, &str),
        kind: CompletionKind,
        rank: u8,
        detail: impl Fn(&str) -> Option<String>,
        preference: Option<PlatformNamePreference>,
        owner: Option<(&str, Option<&str>)>,
    ) {
        let mut names = [russian, english];
        let offered = |name: &str| !name.is_empty() && !completion_metadata::placeholder(name);
        let alternate = preference.filter(|_| {
            offered(russian)
                && offered(english)
                && !unica_bsl_parser::symbols::same_name(russian, english)
        });
        if alternate.is_some_and(|preference| preference.variant() == ScriptVariant::English) {
            names.swap(0, 1);
        }
        for (index, label) in names.into_iter().enumerate() {
            if !offered(label) || !self.accepts(label) || self.seen.contains(&label.to_lowercase())
            {
                continue;
            }
            self.add(CompletionItem {
                label: label.to_owned(),
                edit: None,
                kind,
                rank,
                detail: detail(label),
                method: owner.map(|(owner, applied)| CompletionMethod {
                    name: label.to_owned(),
                    common_module: None,
                    platform_owner: Some(owner.to_owned()),
                    applied_owner: applied.map(str::to_owned),
                }),
                recommendation: if index == 1 {
                    alternate.map(PlatformNamePreference::recommendation)
                } else {
                    None
                },
            });
        }
    }

    fn add(&mut self, item: CompletionItem) {
        if !item.label.is_empty()
            && self.accepts(&item.label)
            && self.seen.insert(item.label.to_lowercase())
        {
            self.items.push(item);
        }
    }
}

/// The names the code at byte `offset` can use. `None` inside a comment or
/// a string, or when `sources` reports the request no longer wanted.
pub fn completion(
    text: &str,
    offset: usize,
    sources: &dyn CompletionSources,
) -> Option<Completion> {
    completion_with_filter(text, offset, sources, None)
}

/// Complete with the optional prefix supplied by a client using strict fuzzy matching for broad lists.
pub fn completion_with_filter(
    text: &str,
    offset: usize,
    sources: &dyn CompletionSources,
    filter_prefix: Option<&str>,
) -> Option<Completion> {
    completion_in(
        &parse(text),
        offset,
        sources,
        Items::default(),
        filter_prefix,
    )
}

fn completion_in(
    parsed: &ParsedModule<'_>,
    offset: usize,
    sources: &dyn CompletionSources,
    mut items: Items,
    filter_prefix: Option<&str>,
) -> Option<Completion> {
    let site = parsed.completion_site(offset)?;
    if items.exact_name.is_none()
        && completion_preprocessor::add(
            parsed.source_text(),
            offset,
            &site.prefix_range,
            sources,
            &mut items,
        )
    {
        return (!sources.cancelled()).then_some(Completion {
            items: items.items,
            unfiltered_item_count: None,
            replaces: site.prefix_range,
        });
    }
    let mut preferred_variables = BTreeSet::new();
    if items.exact_name.is_none() && sources.platform_catalog().is_some() {
        items.platform_site = Some(platform_site(parsed, offset, sources));
    }
    if site.receiver.is_none() && parsed.follows_new_keyword(site.prefix_range.start) {
        if let Some(catalog) = sources.platform_catalog() {
            let platform_site = items.platform_site;
            for ty in catalog.types.iter().filter(|ty| {
                !ty.constructors.is_empty()
                    && platform_available(platform_site, &ty.contexts, false)
            }) {
                items.push(&ty.ru, CompletionKind::Class, 0, None, None);
                items.push(&ty.en, CompletionKind::Class, 0, None, None);
            }
        }
    } else if let Some((start, chain)) = &site.call_receiver {
        if let Some(root) = chain.first() {
            if !root.call
                && !platform_root_available(
                    parsed,
                    offset,
                    &root.name,
                    sources,
                    items.platform_site,
                )
            {
                return Some(Completion {
                    items: Vec::new(),
                    unfiltered_item_count: None,
                    replaces: site.prefix_range,
                });
            }
        }
        completion_indexed_rows::add(parsed, offset, chain, sources, &mut items);
        completion_records::called_row_items(parsed, offset, chain, &mut items);
        completion_records::documented_items(parsed, offset, chain, sources, &mut items);
        let types = completion_types::at(parsed, *start, chain, sources);
        if types.has_members() {
            types.items(parsed, offset, sources, &mut items);
        } else if !chain
            .first()
            .is_some_and(|root| !root.call && manager_kind(&root.name).is_some())
        {
            let resolver = ModuleReturnResolver {
                sources,
                module_names: sources.metadata_names("CommonModule"),
            };
            if let Some(module) = resolver.resolve(chain, parsed, offset, MAX_INFERENCE_DEPTH) {
                common_module_items(parsed, offset, sources, &module, &mut items);
            }
        }
    } else {
        match &site.receiver {
            None => {
                if let Some(end) = parsed.function_end(site.prefix_range.start..offset) {
                    let edit =
                        (end.typed_indent != end.declaration_indent).then(|| CompletionEdit {
                            replaces: site.prefix_range.start - end.typed_indent.len()
                                ..site.prefix_range.end,
                            new_text: format!("{}{}", end.declaration_indent, end.keyword),
                            snippet_text: None,
                            filter_text: format!("{}{}", end.typed_indent, end.keyword),
                        });
                    items.add(CompletionItem {
                        label: end.keyword.to_owned(),
                        edit,
                        kind: CompletionKind::Keyword,
                        rank: 0,
                        recommendation: None,
                        detail: None,
                        method: None,
                    });
                }
                let construct = items
                    .exact_name
                    .is_none()
                    .then(|| parsed.construct_position(site.prefix_range.clone()));
                let expected = construct.as_ref().and_then(|_| {
                    let call = parsed.call_at(site.prefix_range.start)?;
                    let parameter = call.active_parameter;
                    let help = signature_help_at(parsed, site.prefix_range.start, sources, call)?;
                    Some(
                        help.signatures
                            .into_iter()
                            .nth(help.active_signature)?
                            .parameters
                            .into_iter()
                            .nth(parameter)?
                            .expected_types,
                    )
                });
                let prefer_collections = construct
                    .as_ref()
                    .is_some_and(|position| position.iteration_source);
                names_in_scope(
                    parsed,
                    offset,
                    sources,
                    &mut items,
                    expected.as_deref().unwrap_or_default(),
                    prefer_collections,
                    &mut preferred_variables,
                );
                if let Some(construct) = construct {
                    construct_completion::add(
                        parsed,
                        construct,
                        site.prefix_range.clone(),
                        offset,
                        sources,
                        &mut items,
                    );
                }
            }
            Some(path) => members_of(parsed, offset, path, sources, &mut items),
        }
    }
    construct_completion::add_signs(parsed, offset, sources, &mut items);
    let prefix = filter_prefix.filter(|prefix| {
        parsed.source_text().get(site.prefix_range.start..offset) == Some(*prefix)
    });
    let unfiltered_item_count = finish_common_modules(&mut items, prefix, sources);
    if !preferred_variables.is_empty()
        && !items
            .items
            .iter()
            .any(|item| item.kind == CompletionKind::Punctuation)
    {
        for item in &mut items.items {
            item.rank = if preferred_variables.contains(&item.label) {
                0
            } else {
                item.rank.saturating_add(1)
            };
        }
    }
    if sources.cancelled() {
        return None;
    }
    Some(Completion {
        items: items.items,
        unfiltered_item_count,
        replaces: site.prefix_range,
    })
}

#[derive(Debug, PartialEq, Eq)]
pub struct CallSignature {
    pub label: String,
    pub parameters: Vec<CallParameter>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct CallParameter {
    pub label: String,
    pub documentation: Option<String>,
    expected_types: Vec<String>,
    optional: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub struct CallSignatures {
    pub signatures: Vec<CallSignature>,
    pub active_signature: usize,
    pub active_parameter: usize,
}

/// The signatures of the innermost call in the current editor buffer.
pub fn signature_help(
    text: &str,
    offset: usize,
    sources: &dyn CompletionSources,
) -> Option<CallSignatures> {
    let parsed = parse(text);
    let call = parsed.call_at(offset)?;
    signature_help_at(&parsed, offset, sources, call)
}

fn signature_help_at(
    parsed: &ParsedModule<'_>,
    offset: usize,
    sources: &dyn CompletionSources,
    call: unica_bsl_parser::CallSite,
) -> Option<CallSignatures> {
    let language = sources.display_language();
    let catalog = sources.platform_catalog();
    let site = Some(platform_site(parsed, offset, sources));
    if call.is_constructor {
        let catalog = catalog?;
        let ty = catalog.type_by_name(&call.name)?;
        if !platform_available(site, &ty.contexts, false) {
            return None;
        }
        return render_platform_signatures(
            parsed,
            sources,
            call,
            catalog,
            &completion_metadata::TypedReceiver { ty, owner: None },
            (&ty.ru, &ty.en),
            &ty.constructors,
        );
    }
    let typed = match &call.qualifier {
        Some(qualifier) => {
            if !platform_root_available(parsed, offset, qualifier, sources, site) {
                return None;
            }
            typed_chain(
                parsed,
                offset,
                &[ReceiverSegment {
                    name: qualifier.clone(),
                    call: false,
                    indices: Vec::new(),
                }],
                sources,
                MAX_INFERENCE_DEPTH,
            )
        }
        None if find_method(&parsed.editor_symbols(), &call.name, false).is_none() => catalog
            .and_then(|catalog| catalog.type_by_id("objects/Global context"))
            .map(|ty| completion_metadata::TypedReceiver { ty, owner: None }),
        None => None,
    };
    if let Some((catalog, typed, method)) = catalog
        .zip(typed.as_ref())
        .and_then(|(catalog, typed)| Some((catalog, typed, typed.ty.method(&call.name)?)))
    {
        if !platform_available(site, &method.contexts, method.server_call) {
            return None;
        }
        return render_platform_signatures(
            parsed,
            sources,
            call,
            catalog,
            typed,
            (&method.ru, &method.en),
            &method.variants,
        );
    }
    let (name, parameters, returns) = if let Some(qualifier) = call.qualifier {
        if typed.is_some() || has_variable_binding(parsed, offset, &qualifier) {
            return None;
        }
        let module = sources
            .metadata_names("CommonModule")
            .into_iter()
            .find(|module| unica_bsl_parser::symbols::same_name(module, &qualifier))?;
        let text = sources.common_module_text(&module)?;
        let declaring_module = parse(&text);
        let method = find_method(&declaring_module.editor_symbols(), &call.name, true)?;
        let (params, returns) =
            documented_signature_parts(&method, language, Some((&declaring_module, sources)));
        (method.name, params, returns)
    } else if let Some(method) = find_method(&parsed.editor_symbols(), &call.name, false) {
        let (params, returns) =
            documented_signature_parts(&method, language, Some((parsed, sources)));
        (method.name, params, returns)
    } else {
        let member = sources.platform_members().iter().find(|member| {
            let same = |name: &str| unica_bsl_parser::symbols::same_name(name, &call.name);
            member.method
                && (same(&member.name) || member.english_name.as_deref().is_some_and(same))
        })?;
        let name = member
            .english_name
            .as_ref()
            .filter(|name| unica_bsl_parser::symbols::same_name(name, &call.name))
            .unwrap_or(&member.name);
        let parameters = member
            .parameters
            .iter()
            .map(|label| CallParameter {
                label: label.clone(),
                documentation: None,
                expected_types: Vec::new(),
                optional: false,
            })
            .collect();
        (name.clone(), parameters, String::new())
    };
    if sources.cancelled() {
        return None;
    }

    select_signature(
        vec![render_signature(&name, parameters, &returns)],
        call.active_parameter,
        &[],
    )
}

fn empty_collection_constructor(ty: &PlatformType) -> Option<&Signature> {
    if !matches!(ty.ru.as_str(), "Массив" | "Структура" | "Соответствие")
    {
        return None;
    }
    static EMPTY: Signature = Signature {
        name: String::new(),
        params: Vec::new(),
        returns: Vec::new(),
    };
    ty.constructors
        .iter()
        .find(|variant| variant.params.is_empty())
        .or_else(|| {
            // The help can describe the empty call through an overload's optional parameters.
            ty.constructors
                .iter()
                .any(|variant| variant.params.iter().all(|param| param.optional))
                .then_some(&EMPTY)
        })
}

fn render_platform_signatures(
    parsed: &ParsedModule<'_>,
    sources: &dyn CompletionSources,
    call: unica_bsl_parser::CallSite,
    catalog: &PlatformCatalog,
    typed: &completion_metadata::TypedReceiver<'_>,
    names: (&str, &str),
    variants: &[unica_bsl_types::Signature],
) -> Option<CallSignatures> {
    let english = unica_bsl_parser::symbols::same_name(&call.name, names.1);
    let name = if english { names.1 } else { names.0 };
    let language = sources.display_language();
    let types = |refs: &[unica_bsl_types::TypeRef]| {
        platform_types(
            catalog,
            typed.ty,
            refs,
            typed.owner.as_ref().map(|(_, name)| name.as_str()),
            english,
            language,
        )
    };
    let mut signatures = Vec::with_capacity(variants.len());
    for variant in variants {
        if sources.cancelled() {
            return None;
        }
        let parameters = variant
            .params
            .iter()
            .map(|param| {
                let name = if english && !param.en.is_empty() {
                    &param.en
                } else {
                    &param.ru
                };
                let description = if language == Some(ScriptVariant::English)
                    && !param.description_en.is_empty()
                {
                    &param.description_en
                } else {
                    &param.description_ru
                };
                let type_text = types(&param.types);
                CallParameter {
                    label: typed_parameter_label(
                        name,
                        if language.is_some() { &type_text } else { "" },
                        param.default.as_deref(),
                    ),
                    documentation: (!description.is_empty()).then(|| description.clone()),
                    optional: param.optional,
                    expected_types: type_text
                        .split(" | ")
                        .filter(|name| !name.is_empty())
                        .map(str::to_owned)
                        .collect(),
                }
            })
            .collect();
        let returns = language.map_or_else(String::new, |_| types(&variant.returns));
        signatures.push(render_signature(name, parameters, &returns));
    }
    if call.is_constructor
        && empty_collection_constructor(typed.ty).is_some()
        && !signatures
            .iter()
            .any(|signature| signature.parameters.is_empty())
    {
        signatures.push(render_signature(name, Vec::new(), ""));
    }
    let arguments = if variants.len() > 1 {
        completion_types::arguments(parsed, call.arguments, sources)
    } else {
        Vec::new()
    };
    select_signature(signatures, call.active_parameter, &arguments)
}

fn select_signature(
    signatures: Vec<CallSignature>,
    argument: usize,
    arguments: &[Option<completion_types::Types<'_>>],
) -> Option<CallSignatures> {
    use completion_types::ParameterMatch;
    let has_expression = arguments.iter().any(Option::is_some);
    let active_signature = signatures
        .iter()
        .enumerate()
        .filter(|(_, signature)| signature.parameters.len() > argument)
        .filter_map(|(index, signature)| {
            let mut exact = 0;
            let mut compatible = 0;
            let mut omitted_required = 0;
            for (position, (types, parameter)) in
                arguments.iter().zip(&signature.parameters).enumerate()
            {
                let Some(types) = types else {
                    if position < argument && !parameter.optional {
                        omitted_required += 1;
                    }
                    continue;
                };
                match types.match_parameter(&parameter.expected_types) {
                    ParameterMatch::Exact => exact += 1,
                    ParameterMatch::Compatible => compatible += 1,
                    ParameterMatch::Incompatible => return None,
                    ParameterMatch::Unknown => {}
                }
            }
            let missing_required = if has_expression {
                signature
                    .parameters
                    .iter()
                    .skip(arguments.len())
                    .filter(|parameter| !parameter.optional)
                    .count()
            } else {
                0
            };
            Some((
                omitted_required,
                Reverse(exact),
                Reverse(compatible),
                missing_required,
                index,
            ))
        })
        .min()
        .map(|(_, _, _, _, index)| index)
        .or_else(|| {
            signatures
                .iter()
                .position(|signature| signature.parameters.len() > argument)
        })
        .unwrap_or(0);
    let active_parameter = argument.min(
        signatures
            .get(active_signature)?
            .parameters
            .len()
            .saturating_sub(1),
    );
    Some(CallSignatures {
        signatures,
        active_signature,
        active_parameter,
    })
}

fn render_signature(name: &str, parameters: Vec<CallParameter>, returns: &str) -> CallSignature {
    let mut label = format!("{name}({})", parameter_labels(&parameters));
    if !returns.is_empty() {
        label.push_str(&format!(" → {returns}"));
    }
    CallSignature { label, parameters }
}

fn documented_signature_parts(
    method: &EditorSymbol,
    language: Option<ScriptVariant>,
    scope: Option<(&ParsedModule<'_>, &dyn CompletionSources)>,
) -> (Vec<CallParameter>, String) {
    let doc = method
        .description
        .as_deref()
        .map(unica_bsl_types::doc_comment::parse);
    let parameters = method
        .parameters
        .iter()
        .map(|parameter| {
            let documented = doc
                .as_ref()
                .and_then(|doc| doc.parameters.parsed())
                .and_then(|params| {
                    params.iter().find(|param| {
                        unica_bsl_parser::symbols::same_name(&param.name, &parameter.name)
                    })
                });
            let ty = language.and(documented).map_or_else(String::new, |param| {
                display_type_text(&param.type_text, language)
            });
            CallParameter {
                label: editor_parameter_label(parameter, &ty),
                optional: parameter.default_value.is_some(),
                expected_types: scope
                    .zip(documented)
                    .and_then(|((parsed, sources), param)| {
                        completion_records::formal_parameter_types(parsed, param.clone(), sources)
                    })
                    .unwrap_or_default(),
                documentation: documented
                    .filter(|param| !param.description.is_empty())
                    .map(|param| param.description.clone()),
            }
        })
        .collect();
    let returns = language
        .and(doc.as_ref())
        .and_then(|doc| doc.returns.parsed())
        .map_or_else(String::new, |result| {
            display_type_text(&result.type_text, language)
        });
    (parameters, returns)
}

fn parameter_labels(parameters: &[CallParameter]) -> String {
    parameters
        .iter()
        .map(|param| param.label.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

fn parameter_label(name: &str, default: Option<&str>) -> String {
    default.map_or_else(|| name.to_owned(), |default| format!("{name} = {default}"))
}

fn editor_parameter_label(parameter: &unica_bsl_parser::EditorParameter, ty: &str) -> String {
    let name = if parameter.by_value {
        format!("Знач {}", parameter.name)
    } else {
        parameter.name.clone()
    };
    typed_parameter_label(&name, ty, parameter.default_value.as_deref())
}

fn typed_parameter_label(name: &str, ty: &str, default: Option<&str>) -> String {
    if ty.is_empty() {
        parameter_label(name, default)
    } else {
        parameter_label(&format!("{name}: {ty}"), default)
    }
}

/// Display language affects type names only, never BSL identifiers in a signature.
fn display_type_text(text: &str, language: Option<ScriptVariant>) -> String {
    let primitive = |name: &str| match name.to_lowercase().as_str() {
        "string" | "строка" => Some(("Строка", "String")),
        "number" | "число" => Some(("Число", "Number")),
        "boolean" | "булево" => Some(("Булево", "Boolean")),
        "date" | "дата" => Some(("Дата", "Date")),
        "undefined" | "неопределено" => Some(("Неопределено", "Undefined")),
        _ => None,
    };
    let Some(language) = language else {
        return text.to_owned();
    };
    let mut rendered = String::new();
    let mut start = 0;
    let mut render = |part: &str, separator: Option<char>| {
        let name = part.trim();
        if let Some((russian, english)) = primitive(name) {
            let left = part.len() - part.trim_start().len();
            rendered.push_str(&part[..left]);
            rendered.push_str(if language == ScriptVariant::Russian {
                russian
            } else {
                english
            });
            rendered.push_str(&part[part.trim_end().len()..]);
        } else {
            rendered.push_str(part);
        }
        if let Some(separator) = separator {
            rendered.push(separator);
        }
    };
    for (index, separator) in text
        .char_indices()
        .filter(|(_, ch)| matches!(ch, ',' | ';' | '|'))
    {
        render(&text[start..index], Some(separator));
        start = index + 1;
    }
    render(&text[start..], None);
    rendered
}

fn platform_types(
    catalog: &PlatformCatalog,
    receiver: &PlatformType,
    references: &[unica_bsl_types::TypeRef],
    applied_owner: Option<&str>,
    english: bool,
    language: Option<ScriptVariant>,
) -> String {
    references
        .iter()
        .filter_map(|reference| match &reference.ty {
            TypeName::Context(id) => {
                let ty = catalog.type_by_id(id)?;
                let name = if (english && !ty.en.is_empty()) || ty.ru.is_empty() {
                    &ty.en
                } else {
                    &ty.ru
                };
                if let Some(owner) = applied_owner.filter(|_| {
                    completion_metadata::template_family(receiver)
                        == completion_metadata::template_family(ty)
                }) {
                    if let Some((prefix, _)) = name.split_once(".<") {
                        return Some(format!("{prefix}.{owner}"));
                    }
                }
                Some(display_type_text(name, language))
            }
            TypeName::Unresolved(name) if matches!(name.as_str(), "Произвольный" | "Arbitrary") => {
                Some(
                    match language {
                        Some(ScriptVariant::Russian) => "Произвольный",
                        Some(ScriptVariant::English) => "Arbitrary",
                        None => name,
                    }
                    .to_owned(),
                )
            }
            TypeName::Primitive(name) | TypeName::Unresolved(name) => {
                Some(display_type_text(name, language))
            }
            TypeName::Applied(_) => None,
        })
        .collect::<Vec<_>>()
        .join(" | ")
}

struct PlatformPresentation<'a> {
    catalog: &'a PlatformCatalog,
    receiver: &'a PlatformType,
    applied_owner: Option<&'a str>,
    language: Option<ScriptVariant>,
}

impl PlatformPresentation<'_> {
    fn types(&self, types: &[unica_bsl_types::TypeRef], english: bool) -> String {
        platform_types(
            self.catalog,
            self.receiver,
            types,
            self.applied_owner,
            english,
            self.language,
        )
    }

    fn method_detail(&self, method: &unica_bsl_types::Method, label: &str) -> Option<String> {
        let english = unica_bsl_parser::symbols::same_name(label, &method.en);
        Some(self.variant_detail(method.variants.first()?, label, english))
    }

    fn variant_detail(
        &self,
        variant: &unica_bsl_types::Signature,
        label: &str,
        english: bool,
    ) -> String {
        let parameters = variant
            .params
            .iter()
            .map(|param| {
                let name = if english && !param.en.is_empty() {
                    &param.en
                } else {
                    &param.ru
                };
                typed_parameter_label(
                    name,
                    &self.types(&param.types, english),
                    param.default.as_deref(),
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        let mut detail = format!("{label}({parameters})");
        let returns = self.types(&variant.returns, english);
        if !returns.is_empty() {
            detail.push_str(&format!(" → {returns}"));
        }
        detail
    }

    fn variant_details<'a>(
        &self,
        variants: impl IntoIterator<Item = &'a Signature>,
        label: &str,
        english: bool,
    ) -> Option<String> {
        let mut seen = BTreeSet::new();
        let details = variants
            .into_iter()
            .map(|variant| self.variant_detail(variant, label, english))
            .filter(|variant| seen.insert(variant.clone()))
            .collect::<Vec<_>>();
        (!details.is_empty()).then(|| details.join("\n"))
    }
    fn property_detail(&self, property: &unica_bsl_types::Property, label: &str) -> Option<String> {
        let value_types = self.types(
            &property.types,
            unica_bsl_parser::symbols::same_name(label, &property.en),
        );
        (!value_types.is_empty()).then(|| format!("{label}: {value_types}"))
    }
}

/// Shared type and documentation text for hover and completion resolve.
#[derive(Debug, Default)]
pub struct MemberDocumentation {
    pub detail: Option<String>,
    pub description: Option<String>,
}

pub fn platform_documentation(
    catalog: Option<&PlatformCatalog>,
    globals: &[PlatformMember],
    owner: &str,
    label: &str,
    applied_owner: Option<&str>,
    display_language: Option<ScriptVariant>,
) -> Option<MemberDocumentation> {
    let same = |name: &str| unica_bsl_parser::symbols::same_name(name, label);
    if let Some((catalog, ty)) =
        catalog.and_then(|catalog| Some((catalog, catalog.type_by_id(owner)?)))
    {
        let presentation = PlatformPresentation {
            catalog,
            receiver: ty,
            applied_owner,
            language: display_language,
        };
        if let Some(property) = ty.property(label) {
            return Some(MemberDocumentation {
                detail: presentation.property_detail(property, label),
                description: property.description.clone(),
            });
        }
        if let Some(method) = ty.method(label) {
            return Some(MemberDocumentation {
                detail: presentation.method_detail(method, label),
                description: method.description.clone(),
            });
        }
    }
    if owner != "objects/Global context" {
        return None;
    }
    let member = globals
        .iter()
        .find(|member| same(&member.name) || member.english_name.as_deref().is_some_and(same))?;
    Some(MemberDocumentation {
        detail: member
            .method
            .then(|| format!("{label}({})", member.parameters.join(", "))),
        description: member.description.clone(),
    })
}

/// The platform owner and all distinct syntax variants available for hover.
pub fn platform_hover_documentation(
    platform: &PlatformCompletion,
    method: &CompletionMethod,
    language: Option<ScriptVariant>,
) -> Option<(String, MemberDocumentation)> {
    let owner = method.platform_owner.as_deref()?;
    let catalog = platform.catalog.as_ref();
    let applied_owner = method.applied_owner.as_deref();
    if let Some((catalog, ty)) =
        catalog.and_then(|catalog| Some((catalog, catalog.type_by_id(owner)?)))
    {
        let property = ty.property(&method.name);
        let entry = ty.method(&method.name);
        let english_spelling = property
            .map(|property| property.en.as_str())
            .or_else(|| entry.map(|entry| entry.en.as_str()))
            .is_some_and(|english| unica_bsl_parser::symbols::same_name(&method.name, english));
        let english = language.map_or(english_spelling, |language| {
            language == ScriptVariant::English
        });
        let owner_name = if (english && !ty.en.is_empty()) || ty.ru.is_empty() {
            &ty.en
        } else {
            &ty.ru
        };
        let owner_name = match (owner_name.split_once(".<"), applied_owner) {
            (Some((prefix, _)), Some(applied)) => format!("{prefix}.{applied}"),
            _ => owner_name.clone(),
        };
        let presentation = PlatformPresentation {
            catalog,
            receiver: ty,
            applied_owner,
            language,
        };
        if let Some(property) = property {
            use unica_bsl_types::PropertyAccess;
            let access = property.access.map(|access| match (access, english) {
                (PropertyAccess::ReadOnly, true) => "Read only",
                (PropertyAccess::ReadWrite, true) => "Read and write",
                (PropertyAccess::ReadOnly, false) => "Режим доступа: только чтение",
                (PropertyAccess::ReadWrite, false) => "Режим доступа: чтение и запись",
            });
            let description = match (property.description.as_deref(), access) {
                (Some(description), Some(access)) => Some(format!("{description}\n\n{access}")),
                (description, access) => description.or(access).map(str::to_owned),
            };
            return Some((
                owner_name,
                MemberDocumentation {
                    detail: presentation.property_detail(property, &method.name),
                    description,
                },
            ));
        }
        if let Some(entry) = entry {
            return Some((
                owner_name,
                MemberDocumentation {
                    detail: presentation.variant_details(
                        &entry.variants,
                        &method.name,
                        english_spelling,
                    ),
                    description: entry.description.clone(),
                },
            ));
        }
    }
    let name = if language == Some(ScriptVariant::English) {
        "Global context"
    } else {
        "Глобальный контекст"
    };
    platform_documentation(
        catalog,
        &platform.globals,
        owner,
        &method.name,
        applied_owner,
        language,
    )
    .map(|doc| (name.to_owned(), doc))
}

/// A hover for an exported manager method, even without platform help.
fn manager_hover(
    parsed: &ParsedModule<'_>,
    offset: usize,
    sources: &dyn CompletionSources,
) -> Option<(HoverSubject, std::ops::Range<usize>)> {
    let path = parsed.name_path_at(offset)?;
    let [(collection, _), (object, _), (method, range)] = path.segments.as_slice() else {
        return None;
    };
    if !path.plain
        || path.cursor != 2
        || !path.is_call
        || has_variable_binding(parsed, offset, collection)
    {
        return None;
    }
    let kind = metadata_collection_kind(collection)?;
    let declared = sources
        .metadata_names(kind)
        .into_iter()
        .find(|name| unica_bsl_parser::symbols::same_name(name, object))?;
    let text = sources.manager_module_text(kind, &declared)?;
    let exported = find_method(&parse(&text).editor_symbols(), method, true)?;
    Some((
        HoverSubject::Method {
            doc: documented_method(exported, sources.display_language()),
            owner: Some(format!("{kind}.{declared}.Module.Manager")),
            compilation: None,
        },
        range.clone(),
    ))
}
/// Documentation found in the declaring module or a candidate with its normal resolver.
pub enum HoverSubject {
    Method {
        doc: MemberDocumentation,
        owner: Option<String>,
        compilation: Option<String>,
    },
    Keyword {
        syntax: &'static str,
        description: &'static str,
    },
    Candidate(Box<CompletionItem>),
}

pub fn hover_subject(
    text: &str,
    offset: usize,
    sources: &dyn CompletionSources,
) -> Option<(HoverSubject, std::ops::Range<usize>)> {
    let parsed = parse(text);
    if let Some(range) = parsed.keyword_at(offset) {
        let (syntax, description) = crate::keyword_documentation::documentation(
            &text[range.clone()],
            sources.display_language(),
        )?;
        return Some((
            HoverSubject::Keyword {
                syntax,
                description,
            },
            range,
        ));
    }
    if let Some(hover) = manager_hover(&parsed, offset, sources) {
        return Some(hover);
    }
    let Some((item, range)) = parsed_hover_candidate(&parsed, offset, sources) else {
        return platform_enumeration_root_hover(&parsed, offset, sources);
    };
    if item.kind == CompletionKind::Class && parsed.follows_new_keyword(range.start) {
        if let Some((catalog, ty)) = sources
            .platform_catalog()
            .and_then(|catalog| Some((catalog, catalog.type_by_name(&item.label)?)))
        {
            let english = unica_bsl_parser::symbols::same_name(&item.label, &ty.en);
            let presentation = PlatformPresentation {
                catalog,
                receiver: ty,
                applied_owner: None,
                language: sources.display_language(),
            };
            let empty = empty_collection_constructor(ty);
            let variants = empty.into_iter().chain(
                ty.constructors
                    .iter()
                    .filter(|variant| empty.is_none() || !variant.params.is_empty()),
            );
            if let Some(detail) = presentation.variant_details(variants, &item.label, english) {
                return Some((
                    HoverSubject::Method {
                        doc: MemberDocumentation {
                            detail: Some(detail),
                            description: ty.description.clone(),
                        },
                        owner: Some(item.label),
                        compilation: None,
                    },
                    range,
                ));
            }
        }
    }
    if let Some(method) = item.method.as_ref() {
        if let Some((doc, compilation)) =
            local_return_documentation(&parsed, offset, method, sources)
        {
            return Some((
                HoverSubject::Method {
                    doc,
                    owner: None,
                    compilation: Some(compilation),
                },
                range,
            ));
        }
    }
    Some((HoverSubject::Candidate(Box::new(item)), range))
}

fn platform_enumeration_root_hover(
    parsed: &ParsedModule<'_>,
    offset: usize,
    sources: &dyn CompletionSources,
) -> Option<(HoverSubject, std::ops::Range<usize>)> {
    let path = parsed.name_path_at(offset)?;
    let [(name, range), _, ..] = path.segments.as_slice() else {
        return None;
    };
    if path.cursor != 0 || sources.cancelled() {
        return None;
    }
    let ty = sources.platform_catalog()?.type_by_name(name)?;
    if ty.enum_values.is_empty()
        || has_variable_binding(parsed, offset, name)
        || parsed.visible_assignment(offset, name).is_some()
        || has_user_member(sources, name)
    {
        return None;
    }
    let language = sources.display_language();
    let english = language.map_or_else(
        || unica_bsl_parser::symbols::same_name(name, &ty.en),
        |language| language == ScriptVariant::English,
    );
    let type_name = if (english && !ty.en.is_empty()) || ty.ru.is_empty() {
        &ty.en
    } else {
        &ty.ru
    };
    let owner = if english {
        "Global context"
    } else {
        "Глобальный контекст"
    };
    Some((
        HoverSubject::Method {
            doc: MemberDocumentation {
                detail: Some(format!("{name}: {type_name}")),
                description: ty.description.clone(),
            },
            owner: Some(owner.to_owned()),
            compilation: None,
        },
        range.clone(),
    ))
}

fn local_return_documentation(
    parsed: &ParsedModule<'_>,
    offset: usize,
    method: &CompletionMethod,
    sources: &dyn CompletionSources,
) -> Option<(MemberDocumentation, String)> {
    if method.common_module.is_some() || method.platform_owner.is_some() {
        return None;
    }
    let declaration = hover_declaration(parsed, offset, parsed, method, sources)?;
    if declaration.kind != EditorSymbolKind::Function {
        return None;
    }
    let documented = declaration.description.as_deref().is_some_and(|doc| {
        unica_bsl_types::doc_comment::parse(doc)
            .returns
            .parsed()
            .is_some_and(|r| !r.types.is_empty())
    });
    if documented {
        return None;
    }
    let result = completion_types::returns(parsed, &declaration, sources)?;
    let compilation = method_compilation(parsed, offset, parsed, &declaration, None, sources);
    let mut doc = documented_method(declaration, sources.display_language());
    let heading = doc.detail.as_mut()?;
    heading.push_str(" → ");
    heading.push_str(&result);
    Some((doc, compilation))
}

/// The same scoped candidate that completion offers, with the selected token range.
pub fn hover_candidate(
    text: &str,
    offset: usize,
    sources: &dyn CompletionSources,
) -> Option<(CompletionItem, std::ops::Range<usize>)> {
    parsed_hover_candidate(&parse(text), offset, sources)
}
fn parsed_hover_candidate(
    parsed: &ParsedModule<'_>,
    offset: usize,
    sources: &dyn CompletionSources,
) -> Option<(CompletionItem, std::ops::Range<usize>)> {
    let path = parsed.name_path_at(offset)?;
    let (name, range) = path.segments.get(path.cursor)?;
    // For an unqualified call with an available built-in method, ignore
    // inactive local declarations just as completion does.
    let platform_site = (path.is_call && path.segments.len() == 1)
        .then(|| completion_metadata::current_module_type(sources))
        .flatten()
        .and_then(|(ty, _)| ty.method(name))
        .and_then(|method| {
            let site = platform_site(parsed, range.start, sources);
            platform_available(Some(site), &method.contexts, method.server_call).then_some(site)
        });
    let items = Items {
        exact_name: Some(name.clone()),
        platform_site,
        ..Items::default()
    };
    let answer = completion_in(parsed, range.end, sources, items, None)?;
    if answer.replaces != *range {
        return None;
    }
    let mut item = answer
        .items
        .into_iter()
        .find(|item| unica_bsl_parser::symbols::same_name(&item.label, name))?;
    if item.kind == CompletionKind::Variable && path.cursor == 0 {
        let root = ReceiverSegment {
            name: name.clone(),
            call: false,
            indices: Vec::new(),
        };
        use unica_bsl_parser::symbols::LocalSymbolKind;
        let definition = parsed.local_definition(name, range.start, false);
        let is_parameter = definition
            .as_ref()
            .is_some_and(|symbol| symbol.kind == LocalSymbolKind::Parameter);
        if is_parameter
            && !parsed
                .reaching_values(range.start, name)
                .iter()
                .any(Option::is_some)
            && parsed.assignment_target_end(range.start).is_none()
        {
            if let Some(detail) = completion_records::documentation(
                parsed,
                range.start,
                std::slice::from_ref(&root),
                sources,
            ) {
                item.detail = Some(format!("Параметр · {detail}"));
            } else if let Some(parameter) = completion_records::parameter(parsed, range.start, name)
            {
                let mut detail = "Параметр".to_owned();
                if !parameter.type_text.is_empty() {
                    detail.push_str(" · ");
                    detail.push_str(&display_type_text(
                        &parameter.type_text,
                        sources.display_language(),
                    ));
                }
                if !parameter.description.is_empty() {
                    detail.push_str("\n\n");
                    detail.push_str(&parameter.description);
                }
                item.detail = Some(detail);
            }
            return Some((item, range.clone()));
        }
        let comment = definition
            .as_ref()
            .filter(|symbol| {
                matches!(
                    symbol.kind,
                    LocalSymbolKind::Variable | LocalSymbolKind::ModuleVariable
                )
            })
            .and_then(|symbol| parsed.variable_description(&symbol.range));
        if let Some((ty, description)) = comment
            .as_deref()
            .and_then(unica_bsl_types::doc_comment::variable_type_and_description)
        {
            let role = item.detail.as_deref().unwrap_or_default();
            let ty = display_type_text(ty, sources.display_language());
            item.detail = Some(format!("{role} · {ty}\n\n{}", description.trim_end()));
            return Some((item, range.clone()));
        }
        let type_offset = parsed
            .assignment_target_end(range.start)
            .unwrap_or(range.start);
        if let Some(detail) = completion_records::documentation(
            parsed,
            type_offset,
            std::slice::from_ref(&root),
            sources,
        ) {
            item.detail = Some(detail);
        } else if let Some(detail) = completion_types::at(parsed, type_offset, &[root], sources)
            .label(sources.display_language())
        {
            item.detail = Some(detail);
        }
        if let Some(comment) = comment {
            let detail = item.detail.get_or_insert_with(String::new);
            detail.push_str("\n\n");
            detail.push_str(comment.trim_end());
        }
    }
    if item.kind == CompletionKind::Field {
        if let Some(detail) = item.detail.as_deref() {
            let localized = match detail.split_once(" · ") {
                Some((ty, description)) => format!(
                    "{} · {description}",
                    display_type_text(ty, sources.display_language())
                ),
                None => display_type_text(detail, sources.display_language()),
            };
            item.detail = Some(localized);
        }
    }
    Some((item, range.clone()))
}

/// Signature, BSLDoc and compilation context for a method shown in hover.
pub fn method_hover_documentation(
    caller_text: &str,
    offset: usize,
    common_text: Option<&str>,
    method: &CompletionMethod,
    sources: &dyn CompletionSources,
) -> Option<(MemberDocumentation, String)> {
    let caller = parse(caller_text);
    let common = common_text.map(parse);
    let target = if method.common_module.is_some() {
        common.as_ref()?
    } else {
        &caller
    };
    let declaration = hover_declaration(&caller, offset, target, method, sources)?;
    let compilation = method_compilation(
        &caller,
        offset,
        target,
        &declaration,
        method.common_module.as_deref(),
        sources,
    );
    Some((
        documented_method(declaration, sources.display_language()),
        compilation,
    ))
}

fn hover_declaration(
    caller: &ParsedModule<'_>,
    offset: usize,
    target: &ParsedModule<'_>,
    method: &CompletionMethod,
    sources: &dyn CompletionSources,
) -> Option<EditorSymbol> {
    let mut candidates = methods(&target.editor_symbols())
        .into_iter()
        .filter(|candidate| {
            unica_bsl_parser::symbols::same_name(&candidate.name, &method.name)
                && (method.common_module.is_none() || candidate.is_export)
        });
    let first = candidates.next()?;
    let Some(second) = candidates.next() else {
        return Some(first);
    };
    let candidates = std::iter::once(second)
        .chain(candidates)
        .collect::<Vec<_>>();
    if method.common_module.is_none() {
        if first.selection_range.contains(&offset) {
            return Some(first);
        }
        if let Some(declaration) = candidates
            .iter()
            .find(|symbol| symbol.selection_range.contains(&offset))
        {
            return Some(declaration.clone());
        }
    }
    let scope = CallerScope::new(sources);
    let common = method.common_module.as_ref().map(|name| CallerScope {
        role: Some(ModuleRole::Common),
        common: sources.common_module_properties(name),
    });
    let target_scope = common.as_ref().unwrap_or(&scope);
    let bridge = if common.is_some() {
        target_scope
            .common
            .as_ref()
            .and_then(|props| props.server_call)
            != Some(false)
    } else {
        scope.role.is_none_or(|role| role == ModuleRole::Form)
    };
    let caller = scope.caller(&CompletionContexts::new(caller), offset);
    let contexts = CompletionContexts::new(target);
    let reachable = |symbol: &EditorSymbol| {
        let site = target_scope.site(contexts.at_offset(symbol.selection_range.start));
        caller.may_call(&site, bridge)
    };
    if reachable(&first) {
        return Some(first);
    }
    candidates.into_iter().find(reachable).or(Some(first))
}

fn method_compilation(
    caller: &ParsedModule<'_>,
    offset: usize,
    target: &ParsedModule<'_>,
    symbol: &EditorSymbol,
    common_module: Option<&str>,
    sources: &dyn CompletionSources,
) -> String {
    let scope = CallerScope::new(sources);
    let common_scope = common_module.map(|name| CallerScope {
        role: Some(ModuleRole::Common),
        common: sources.common_module_properties(name),
    });
    let declaration_scope = common_scope.as_ref().unwrap_or(&scope);
    let declaration = declaration_scope
        .site(CompletionContexts::new(target).at_offset(symbol.selection_range.start));
    if declaration.is_empty() {
        return "Контексты компиляции: объявление исключено.".to_owned();
    }
    let unknown_common_contexts = declaration_scope.role == Some(ModuleRole::Common)
        && declaration_scope
            .common
            .as_ref()
            .is_none_or(|props| !props.execution_environment_known());
    let contexts = if unknown_common_contexts
        || (declaration_scope.role != Some(ModuleRole::Common)
            && declaration == CompletionSite::unrestricted())
    {
        "неизвестны".to_owned()
    } else {
        declaration
            .platforms()
            .map(|platform| match platform {
                "server" => "Сервер",
                "externalConnection" => "Внешнее соединение",
                "thinClient" => "Тонкий клиент",
                "webClient" => "Веб-клиент",
                "thickClientManaged" => "Толстый клиент (управляемое приложение)",
                "thickClientOrdinary" => "Толстый клиент (обычное приложение)",
                "mobileClient" => "Мобильный клиент",
                "mobileAppClient" => "Мобильное приложение (клиент)",
                "mobileAppServer" => "Мобильное приложение (сервер)",
                "mobileStandaloneServer" => "Автономный мобильный сервер",
                _ => platform,
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut description = format!("Контексты компиляции: {contexts}.");
    if let Some(directive) = target
        .methods()
        .into_iter()
        .find(|method| method.range.contains(&symbol.selection_range.start))
        .and_then(|method| {
            method
                .annotations
                .into_iter()
                .find(|annotation| annotation.is_compiler_directive)
        })
    {
        description.push_str(&format!(" `{}`.", directive.text));
    }
    let common = declaration_scope.role == Some(ModuleRole::Common);
    let form = declaration_scope.role == Some(ModuleRole::Form);
    if declaration.platforms().any(|platform| platform == "server")
        && ((common && symbol.is_export) || form)
    {
        let bridge = if common {
            declaration_scope
                .common
                .as_ref()
                .and_then(|props| props.server_call)
        } else {
            Some(true)
        };
        let caller = scope.caller(&CompletionContexts::new(caller), offset);
        let direct = caller.may_call(&declaration, false);
        let status = if bridge == Some(false) && direct {
            "запрещён настройками общего модуля. Прямой вызов доступен"
        } else if bridge == Some(false) {
            "запрещён настройками общего модуля"
        } else if bridge.is_none() {
            "настройка общего модуля неизвестна"
        } else if direct {
            "разрешён из клиентского контекста"
        } else if caller.may_call(&declaration, true) {
            "доступен из текущего контекста"
        } else {
            "недоступен из текущего контекста"
        };
        description.push_str(&format!("\n\nСерверный вызов: {status}."));
    }
    description
}

/// Signature and BSLDoc of a method in the module that declares it.
pub fn method_documentation(
    text: &str,
    method: &CompletionMethod,
    language: Option<ScriptVariant>,
) -> Option<MemberDocumentation> {
    let candidate = find_method(
        &parse(text).editor_symbols(),
        &method.name,
        method.common_module.is_some(),
    )?;
    Some(documented_method(candidate, language))
}

fn documented_method(
    candidate: EditorSymbol,
    language: Option<ScriptVariant>,
) -> MemberDocumentation {
    let mut detail = if language.is_some() {
        let (parameters, _) = documented_signature_parts(&candidate, language, None);
        let suffix = if candidate.is_export {
            " Экспорт"
        } else {
            ""
        };
        format!(
            "{}({}){suffix}",
            candidate.name,
            parameter_labels(&parameters)
        )
    } else {
        candidate.signature_label()
    };
    if let Some(doc) = &candidate.description {
        let parsed = unica_bsl_types::doc_comment::parse(doc);
        if let Some(returns) = parsed
            .returns
            .parsed()
            .filter(|value| !value.type_text.is_empty())
        {
            detail.push_str(&format!(
                " → {}",
                display_type_text(&returns.type_text, language)
            ));
        }
    }
    MemberDocumentation {
        detail: Some(detail),
        description: candidate.description,
    }
}

/// The description of a method an item names: the comment above it in
/// `module_text`, this module or the common module that exports it.
pub fn method_description(module_text: &str, method: &CompletionMethod) -> Option<String> {
    find_method(
        &parse(module_text).editor_symbols(),
        &method.name,
        method.common_module.is_some(),
    )?
    .description
}

/// Filter after deduplication so a hidden module still shadows an equally named item.
fn finish_common_modules(
    items: &mut Items,
    prefix: Option<&str>,
    sources: &dyn CompletionSources,
) -> Option<usize> {
    if items.common_module_names.is_empty() || items.exact_name.is_some() || sources.cancelled() {
        return None;
    }
    let before = items.items.len();
    if let Some(prefix) = prefix.filter(|prefix| {
        !prefix.is_empty() && prefix.len() <= 128 && prefix.chars().all(completion_filter_char)
    }) {
        // Both the broad-list matcher and recommendation ranking must remain
        // active in the client even when a hidden module has a recommendation.
        let plain =
            |item: &CompletionItem| item.edit.is_none() && item.kind != CompletionKind::Snippet;
        let broad = items.items.iter().filter(|item| plain(item)).count() > 2_000;
        let ranked = items.items.iter().enumerate().any(|(index, item)| {
            !items.common_modules.contains(&index)
                && plain(item)
                && item
                    .recommendation
                    .is_some_and(|recommendation| recommendation.group > 0)
        });
        if broad && ranked {
            let prefix = prefix.to_lowercase();
            let mut index = 0;
            items.items.retain(|item| {
                let keep = !items.common_modules.contains(&index)
                    || may_match_completion(&prefix, &item.label);
                index += 1;
                keep
            });
            items.common_modules.end -= before - items.items.len();
        }
    }
    let scope_size = items.common_module_names.len();
    let narrowed = items.items.len() < before;
    let modules = &mut items.items[items.common_modules.clone()];
    // The full request also observes names shadowed in this scope. They
    // count towards the provider threshold for synchronous API loads.
    let names = if narrowed {
        modules.iter().map(|item| item.label.clone()).collect()
    } else {
        std::mem::take(&mut items.common_module_names)
    };
    if !names.is_empty() {
        let mut recommendations = names
            .iter()
            .zip(sources.common_module_recommendations(&names, scope_size));
        for item in modules {
            if let Some((_, recommendation)) =
                recommendations.find(|(name, _)| **name == item.label)
            {
                item.recommendation = recommendation;
            }
        }
    }
    narrowed.then_some(before)
}

fn completion_filter_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | 'А'..='я' | 'Ё' | 'ё')
}

fn may_match_completion(prefix: &str, label: &str) -> bool {
    if !label.chars().all(completion_filter_char) {
        return true;
    }
    let mut letters = label.chars().flat_map(char::to_lowercase);
    prefix
        .chars()
        .all(|wanted| letters.any(|letter| letter == wanted))
}

fn names_in_scope(
    parsed: &ParsedModule<'_>,
    offset: usize,
    sources: &dyn CompletionSources,
    items: &mut Items,
    expected_types: &[String],
    prefer_collections: bool,
    preferred_variables: &mut BTreeSet<String>,
) {
    let accepts_any_type = expected_types
        .iter()
        .any(|name| completion_types::any_parameter_type(name));
    let visible = parsed.visible_names(offset);
    for (names, rank, fallback) in [
        (&visible.parameters, 0, "Параметр"),
        (&visible.locals, 0, "Локальная переменная"),
        (&visible.module_variables, 1, "Переменная модуля"),
    ] {
        for name in names {
            if !items.accepts(name) {
                continue;
            }
            let detail = if items.exact_name.is_none() {
                let root = ReceiverSegment {
                    name: name.clone(),
                    call: false,
                    indices: Vec::new(),
                };
                let types = completion_types::at(parsed, offset, &[root], sources);
                let type_match = accepts_any_type
                    || matches!(
                        types.match_parameter(expected_types),
                        completion_types::ParameterMatch::Exact
                            | completion_types::ParameterMatch::Compatible,
                    );
                if type_match || (prefer_collections && types.supports_iteration()) {
                    preferred_variables.insert(name.clone());
                }
                types.label(sources.display_language())
            } else {
                None
            };
            items.push(
                name,
                CompletionKind::Variable,
                rank,
                Some(detail.unwrap_or_else(|| fallback.to_owned())),
                None,
            );
        }
    }
    let visibility = (items.exact_name.is_none() || items.platform_site.is_some()).then(|| {
        let contexts = CompletionContexts::new(parsed);
        let scope = CallerScope::new(sources);
        let caller = scope.caller(&contexts, offset);
        (contexts, scope, caller)
    });
    for method in methods(&parsed.editor_symbols()) {
        if let Some((contexts, scope, caller)) = &visibility {
            let declaration = scope.site(contexts.at_offset(method.selection_range.start));
            if !caller.may_call(
                &declaration,
                scope.role.is_none_or(|role| role == ModuleRole::Form),
            ) {
                continue;
            }
        }
        let kind = if method.kind == EditorSymbolKind::Function {
            CompletionKind::Function
        } else {
            CompletionKind::Method
        };
        items.push(
            &method.name,
            kind,
            1,
            Some(method.signature_label()),
            Some(CompletionMethod {
                platform_owner: None,
                applied_owner: None,
                name: method.name.clone(),
                common_module: None,
            }),
        );
    }
    if sources.cancelled() || items.exact_match_found() {
        return;
    }
    if let Some(form) = sources.form_attributes() {
        for (name, ty) in form.attributes {
            module_attribute(
                items,
                &name,
                ty.as_deref(),
                &form.owner,
                sources.display_language(),
            );
        }
    } else if let Some(owner) = sources.module_owner().filter(|owner| !owner.form) {
        if let Some(members) = owner_fields(sources, &owner.kind, &owner.name) {
            let address = format!("{}.{}", owner.kind, owner.name);
            for name in &members.attributes {
                module_attribute(
                    items,
                    name,
                    members.attribute_types.get(name).map(String::as_str),
                    &address,
                    sources.display_language(),
                );
            }
            section_items(&members, 2, items);
        }
    }
    if sources.cancelled() || items.exact_match_found() {
        return;
    }
    let names: Vec<_> = sources
        .metadata_names("CommonModule")
        .into_iter()
        .filter(|name| items.accepts(name))
        .collect();
    let first_module = items.items.len();
    for module in &names {
        if sources.cancelled() {
            return;
        }
        items.push(
            module,
            CompletionKind::Module,
            3,
            Some("Общий модуль".to_owned()),
            None,
        );
    }
    items.common_modules = first_module..items.items.len();
    items.common_module_names = names;
    if items.exact_match_found() {
        return;
    }
    let preference = if items.exact_name.is_none() {
        sources.platform_name_preference()
    } else {
        None
    };
    this_object_item(parsed, offset, sources, items, preference);
    for kind in metadata_manager_kinds() {
        if let Some([english, russian, ..]) = metadata_collection_names(kind) {
            items.platform_pair(
                (russian, english),
                CompletionKind::Property,
                4,
                |_| None,
                preference,
                None,
            );
        }
    }
    if let Some((ty, owner)) = completion_metadata::current_module_type(sources) {
        platform_method_items(ty, Some(&owner), sources, items, preference);
    }
    let global = sources
        .platform_catalog()
        .and_then(|catalog| catalog.type_by_id("objects/Global context"));
    if let Some(global) = global {
        platform_items(global, None, sources, items);
    }
    for member in sources.platform_members() {
        if global.is_some_and(|global| {
            if member.method {
                global.method(&member.name).is_some()
            } else {
                global.property(&member.name).is_some()
            }
        }) {
            continue;
        }
        let kind = if member.method {
            CompletionKind::Function
        } else {
            CompletionKind::Property
        };
        items.platform_pair(
            (
                &member.name,
                member.english_name.as_deref().unwrap_or_default(),
            ),
            kind,
            5,
            |label| {
                member
                    .method
                    .then(|| format!("{label}({})", member.parameters.join(", ")))
            },
            preference,
            Some(("objects/Global context", None)),
        );
    }
}

fn predefined_items(path: &[String], sources: &dyn CompletionSources, items: &mut Items) {
    let [root, name, tail @ ..] = path else {
        return;
    };
    let Some(kind) = manager_kind(root).filter(|_| tail.len() <= 1) else {
        return;
    };
    let Some(owner) = sources
        .metadata_names(kind)
        .into_iter()
        .find(|registered| unica_bsl_parser::symbols::same_name(registered, name))
    else {
        return;
    };
    let names = sources.predefined_names(kind, &owner);
    match tail {
        [] => {
            for item in names {
                items.push(&item, CompletionKind::Property, 0, None, None);
            }
        }
        [item]
            if names
                .iter()
                .any(|declared| unica_bsl_parser::symbols::same_name(declared, item)) =>
        {
            if let Some(fields) = owner_fields(sources, kind, &owner) {
                object_items(&fields, 2, sources.display_language(), items);
            }
        }
        _ => {}
    }
}
fn members_of(
    parsed: &ParsedModule<'_>,
    offset: usize,
    path: &[String],
    sources: &dyn CompletionSources,
    items: &mut Items,
) {
    if let Some(root) = path.first() {
        if !platform_root_available(parsed, offset, root, sources, items.platform_site) {
            return;
        }
    }
    if let [collection, table, current] = path {
        if matches!(collection.to_lowercase().as_str(), "элементы" | "items")
            && matches!(
                current.to_lowercase().as_str(),
                "текущиеданные" | "currentdata"
            )
            && !has_variable_binding(parsed, offset, collection)
            && parsed.visible_assignment(offset, collection).is_none()
        {
            let preference = sources.platform_name_preference();
            let Some(row) = sources.form_table_row(table) else {
                return;
            };
            if let Some(ty) = sources
                .platform_catalog()
                .and_then(|catalog| catalog.type_by_name(row.type_name))
            {
                platform_items(ty, None, sources, items);
            }
            for FormRowField {
                name,
                alias,
                type_name,
            } in row.fields
            {
                let detail = type_name.map(|ty| display_type_text(&ty, sources.display_language()));
                if let Some(alias) = alias {
                    items.platform_pair(
                        (&name, &alias),
                        CompletionKind::Field,
                        0,
                        |_| detail.clone(),
                        preference,
                        None,
                    );
                } else {
                    items.push(&name, CompletionKind::Field, 0, detail, None);
                }
            }
        }
    }

    let local_record = completion_records::record_items(parsed, offset, path, items);
    // `Объект.Товары.` gives no columns: a tabular section is a collection.
    // A loop variable over it does (see `object_of`).
    let chain = {
        path.iter()
            .map(|name| ReceiverSegment {
                name: name.clone(),
                call: false,
                indices: Vec::new(),
            })
            .collect::<Vec<_>>()
    };
    let local_record = completion_records::documented_items(parsed, offset, &chain, sources, items)
        || local_record;
    let types = completion_types::at(parsed, offset, &chain, sources);
    let [single] = path else {
        if types.has_members() {
            types.items(parsed, offset, sources, items);
            return;
        }
        if let [root, _, ..] = path {
            if !has_variable_binding(parsed, offset, root)
                && parsed.visible_assignment(offset, root).is_none()
            {
                predefined_items(path, sources, items);
            }
        }
        return;
    };
    for fact in parsed.reaching_values(offset, single).into_iter().flatten() {
        if let unica_bsl_parser::ExpressionValue::Receiver(chain) = fact.value {
            completion_indexed_rows::add(parsed, fact.offset, &chain, sources, items);
        }
    }
    let assigned = parsed.visible_assignment(offset, single).is_some();
    let variable = assigned || has_variable_binding(parsed, offset, single);
    if let Some(kind) = manager_kind(single).filter(|_| !variable && !local_record) {
        for name in sources.metadata_names(kind) {
            items.push(&name, CompletionKind::Class, 0, None, None);
        }
        completion_metadata::collection_items(single, sources, items);
        return;
    }
    if types.has_members() {
        types.items(parsed, offset, sources, items);
        return;
    }
    if !variable && !local_record {
        if let Some(ty) = sources
            .platform_catalog()
            .and_then(|catalog| catalog.type_by_name(single))
        {
            if !ty.enum_values.is_empty()
                && !has_user_member(sources, single)
                && platform_available(items.platform_site, &ty.contexts, false)
            {
                platform_items_for(ty, None, sources, items, true);
                return;
            }
        }
    }
    if local_record {
        return;
    }
    if assigned {
        let resolver = ModuleReturnResolver {
            sources,
            module_names: sources.metadata_names("CommonModule"),
        };
        if let Some((at, rhs)) = parsed.visible_assigned_receiver(offset, single) {
            if let Some(module) = resolver.resolve(&rhs, parsed, at, MAX_INFERENCE_DEPTH) {
                common_module_items(parsed, offset, sources, &module, items);
                return;
            }
        }
    }
    if variable {
        if let Some(members) = object_of(parsed, offset, path, sources, MAX_INFERENCE_DEPTH) {
            object_items(&members, 0, sources.display_language(), items);
        }
        return;
    }
    let lower = single.to_lowercase();
    let module = sources
        .metadata_names("CommonModule")
        .into_iter()
        .find(|module| module.to_lowercase() == lower);
    if let Some(module) = module {
        common_module_items(parsed, offset, sources, &module, items);
        return;
    }
    if let Some(members) = object_of(parsed, offset, path, sources, MAX_INFERENCE_DEPTH) {
        object_items(&members, 0, sources.display_language(), items);
    }
}

#[path = "construct_completion.rs"]
mod construct_completion;

#[path = "completion_indexed_rows.rs"]
mod completion_indexed_rows;

#[path = "completion_records.rs"]
mod completion_records;

#[path = "completion_metadata.rs"]
mod completion_metadata;
#[path = "completion_preprocessor.rs"]
mod completion_preprocessor;

pub(crate) fn has_variable_binding(parsed: &ParsedModule<'_>, offset: usize, name: &str) -> bool {
    use unica_bsl_parser::symbols::{same_name, LocalSymbolKind};
    parsed
        .local_definition(name, offset, false)
        .is_some_and(|symbol| symbol.kind != LocalSymbolKind::Method)
        || parsed
            .visible_names(offset)
            .locals
            .iter()
            .any(|local| same_name(local, name))
}

fn documented_function_type(method: &EditorSymbol) -> Option<String> {
    if method.kind != EditorSymbolKind::Function {
        return None;
    }
    let doc = unica_bsl_types::doc_comment::parse(method.description.as_deref()?);
    let [name] = doc.returns.parsed()?.types.as_slice() else {
        return None;
    };
    Some(name.clone())
}

fn documented_call_method(
    parsed: &ParsedModule<'_>,
    offset: usize,
    chain: &[ReceiverSegment],
    sources: &dyn CompletionSources,
) -> Option<EditorSymbol> {
    let method = match chain {
        [call] if call.call => find_method(&parsed.editor_symbols(), &call.name, false)?,
        [module, call]
            if !module.call && call.call && !has_variable_binding(parsed, offset, &module.name) =>
        {
            let name = sources
                .metadata_names("CommonModule")
                .into_iter()
                .find(|name| unica_bsl_parser::symbols::same_name(name, &module.name))?;
            let text = sources.common_module_text(&name)?;
            find_method(&parse(&text).editor_symbols(), &call.name, true)?
        }
        _ => return None,
    };
    Some(method)
}

fn documented_call_type(
    parsed: &ParsedModule<'_>,
    offset: usize,
    chain: &[ReceiverSegment],
    sources: &dyn CompletionSources,
) -> Option<String> {
    documented_function_type(&documented_call_method(parsed, offset, chain, sources)?)
}

#[path = "completion_types.rs"]
mod completion_types;

#[path = "completion_xdto.rs"]
mod completion_xdto;
pub use completion_xdto::{XdtoProperty, XdtoType, XdtoTypeKey, XdtoTypeLookup};

fn typed_chain<'a>(
    parsed: &ParsedModule<'_>,
    offset: usize,
    chain: &[ReceiverSegment],
    sources: &'a dyn CompletionSources,
    depth: usize,
) -> Option<completion_metadata::TypedReceiver<'a>> {
    use completion_metadata::TypedReceiver;
    let depth = depth.checked_sub(1)?;
    if sources.cancelled() {
        return None;
    }
    let catalog = sources.platform_catalog()?;
    if let Some(index) = chain.iter().position(|part| !part.indices.is_empty()) {
        let mut prefix = chain[..=index].to_vec();
        let indices = std::mem::take(&mut prefix[index].indices).len();
        let mut receiver = typed_chain(parsed, offset, &prefix, sources, depth)?;
        receiver = receiver.indexed(catalog, indices)?;
        for part in &chain[index + 1..] {
            receiver = receiver
                .follow(catalog, &part.name, part.call, sources)?
                .indexed(catalog, part.indices.len())?;
        }
        return Some(receiver);
    }
    let (root, steps) = chain.split_first()?;
    let mut receiver = if root.call {
        if let Some(method) = find_method(&parsed.editor_symbols(), &root.name, false) {
            let documented_type = documented_function_type(&method)?;
            TypedReceiver {
                ty: catalog.type_by_name(&documented_type)?,
                owner: None,
            }
        } else {
            let global = catalog.type_by_id("objects/Global context")?;
            TypedReceiver {
                ty: global,
                owner: None,
            }
            .follow(catalog, &root.name, true, sources)?
        }
    } else {
        let assigned = parsed.visible_assignment(offset, &root.name);
        if let Some((start, collection)) = parsed
            .active_loop_collection(offset, &root.name)
            .filter(|(start, _)| assigned.as_ref().is_none_or(|(at, _)| at < start))
        {
            let [table] = collection.as_slice() else {
                return None;
            };
            let table = ReceiverSegment {
                name: table.clone(),
                call: false,
                indices: Vec::new(),
            };
            let receiver = typed_chain(parsed, start, &[table], sources, depth)?;
            let [element] = receiver.ty.collection_element.as_slice() else {
                return None;
            };
            let TypeName::Context(id) = &element.ty else {
                return None;
            };
            TypedReceiver {
                ty: catalog.type_by_id(id)?,
                owner: None,
            }
        } else if let Some((at, constructor)) = assigned {
            if let Some(name) = constructor {
                TypedReceiver {
                    ty: catalog.type_by_name(&name)?,
                    owner: None,
                }
            } else {
                let (_, rhs) = parsed.visible_assigned_receiver(offset, &root.name)?;
                typed_chain(parsed, at, &rhs, sources, depth)?
            }
        } else {
            if has_variable_binding(parsed, offset, &root.name) {
                return None;
            }
            return TypedReceiver::resolve(
                chain.iter().map(|step| (step.name.as_str(), step.call)),
                sources,
            )
            .or_else(|| {
                let documented_type = documented_call_type(parsed, offset, chain, sources)?;
                Some(TypedReceiver {
                    ty: catalog.type_by_name(&documented_type)?,
                    owner: None,
                })
            })
            .or_else(|| {
                let global = catalog.type_by_id("objects/Global context")?;
                let ty = platform_member_type(catalog, global, &root.name, false)?;
                if has_user_member(sources, &root.name) {
                    return None;
                }
                let mut receiver = TypedReceiver { ty, owner: None };
                for step in steps {
                    receiver = receiver.follow(catalog, &step.name, step.call, sources)?;
                }
                Some(receiver)
            });
        }
    };
    for step in steps {
        receiver = receiver.follow(catalog, &step.name, step.call, sources)?;
    }
    Some(receiver)
}

fn platform_member_type<'a>(
    catalog: &'a PlatformCatalog,
    ty: &'a PlatformType,
    name: &str,
    call: bool,
) -> Option<&'a PlatformType> {
    let (ty, optional) = platform_member_result(catalog, ty, name, call)?;
    (!optional).then_some(ty)
}

fn platform_member_result<'a>(
    catalog: &'a PlatformCatalog,
    ty: &PlatformType,
    name: &str,
    call: bool,
) -> Option<(&'a PlatformType, bool)> {
    if !call {
        let [result] = ty.property(name)?.types.as_slice() else {
            return None;
        };
        let TypeName::Context(id) = &result.ty else {
            return None;
        };
        return Some((catalog.type_by_id(id)?, false));
    }

    let mut context = None;
    let mut optional = false;
    for variant in &ty.method(name)?.variants {
        if variant.returns.is_empty() {
            return None;
        }
        for result in &variant.returns {
            match &result.ty {
                TypeName::Context(id) if context.is_none_or(|previous| previous == id) => {
                    context = Some(id);
                }
                TypeName::Primitive(name) if name == "Undefined" => optional = true,
                _ => return None,
            }
        }
    }
    Some((catalog.type_by_id(context?)?, optional))
}

fn has_user_member(sources: &dyn CompletionSources, name: &str) -> bool {
    let same = |candidate: &str| unica_bsl_parser::symbols::same_name(candidate, name);
    sources
        .metadata_names("CommonModule")
        .iter()
        .any(|candidate| same(candidate))
        || sources
            .form_attributes()
            .is_some_and(|form| form.attributes.iter().any(|(candidate, _)| same(candidate)))
        || sources
            .module_owner()
            .filter(|owner| !owner.form)
            .and_then(|owner| owner_fields(sources, &owner.kind, &owner.name))
            .is_some_and(|owner| {
                owner.attributes.iter().any(|candidate| same(candidate))
                    || owner
                        .tabular_sections
                        .iter()
                        .any(|(candidate, _)| same(candidate))
            })
}

fn platform_site(
    parsed: &ParsedModule<'_>,
    offset: usize,
    sources: &dyn CompletionSources,
) -> CompletionSite {
    CallerScope::new(sources).caller(&CompletionContexts::new(parsed), offset)
}

fn platform_root_available(
    parsed: &ParsedModule<'_>,
    offset: usize,
    root: &str,
    sources: &dyn CompletionSources,
    site: Option<CompletionSite>,
) -> bool {
    if site.is_none() || manager_kind(root).is_some() {
        return true;
    }
    let property = sources
        .platform_catalog()
        .and_then(|catalog| catalog.type_by_id("objects/Global context"))
        .and_then(|global| global.property(root));
    property.is_none_or(|property| {
        platform_available(site, &property.contexts, false)
            || parsed.visible_assignment(offset, root).is_some()
            || has_variable_binding(parsed, offset, root)
            || has_user_member(sources, root)
    })
}

fn platform_available(
    site: Option<CompletionSite>,
    contexts: &[unica_bsl_types::Context],
    server_call: bool,
) -> bool {
    use unica_bsl_types::Context;
    site.is_none_or(|site| {
        site.is_empty()
            || contexts.is_empty()
            || contexts
                .iter()
                .any(|context| matches!(context, Context::Other(_) | Context::Integration))
            || site.may_reach_contexts(
                |platform| {
                    contexts.iter().any(|context| match context {
                        Context::ThinClient => platform == "thinClient",
                        Context::WebClient => platform == "webClient",
                        Context::MobileClient => platform == "mobileClient",
                        Context::Server => platform == "server",
                        Context::ThickClient => {
                            matches!(platform, "thickClientManaged" | "thickClientOrdinary")
                        }
                        Context::ExternalConnection => platform == "externalConnection",
                        Context::MobileAppClient => platform == "mobileAppClient",
                        Context::MobileAppServer => platform == "mobileAppServer",
                        Context::MobileStandaloneServer => platform == "mobileStandaloneServer",
                        Context::Other(_) | Context::Integration => false,
                    })
                },
                server_call,
            )
    })
}

fn platform_items(
    ty: &PlatformType,
    applied_owner: Option<&str>,
    sources: &dyn CompletionSources,
    items: &mut Items,
) {
    platform_items_for(ty, applied_owner, sources, items, false);
}

fn this_object_item(
    parsed: &ParsedModule<'_>,
    offset: usize,
    sources: &dyn CompletionSources,
    items: &mut Items,
    preference: Option<PlatformNamePreference>,
) {
    if !items.accepts("ЭтотОбъект") && !items.accepts("ThisObject") {
        return;
    }
    let Some(role) = sources.caller_role() else {
        return;
    };
    let Some(catalog) = sources.platform_catalog() else {
        return;
    };
    let Some(ty) = completion_metadata::module_instance_type(catalog, role, sources) else {
        return;
    };
    let Some(property) = ty
        .property("ЭтотОбъект")
        .or_else(|| ty.property("ThisObject"))
    else {
        return;
    };
    let site = items
        .platform_site
        .unwrap_or_else(|| platform_site(parsed, offset, sources));
    if !platform_available(Some(site), &property.contexts, false)
        || (role == ModuleRole::Form
            && parsed
                .methods()
                .into_iter()
                .find(|method| {
                    method.range.contains(&offset)
                        || (method.closing_keyword.is_none() && offset == method.range.end)
                })
                .is_some_and(|method| {
                    method.annotations.iter().any(|annotation| {
                        annotation.is_compiler_directive
                            && matches!(
                                annotation.text.to_lowercase().as_str(),
                                "&насерверебезконтекста"
                                    | "&atservernocontext"
                                    | "&наклиентенасерверебезконтекста"
                                    | "&atclientatservernocontext"
                            )
                    })
                }))
    {
        return;
    }
    let presentation = PlatformPresentation {
        catalog,
        receiver: ty,
        applied_owner: None,
        language: sources.display_language(),
    };
    items.platform_pair(
        (&property.ru, &property.en),
        CompletionKind::Property,
        1,
        |label| presentation.property_detail(property, label),
        preference,
        Some((&ty.id, None)),
    );
}

fn platform_method_items(
    ty: &PlatformType,
    applied_owner: Option<&str>,
    sources: &dyn CompletionSources,
    items: &mut Items,
    preference: Option<PlatformNamePreference>,
) {
    let exact = items.exact_name.is_some();
    let global = ty.id == "objects/Global context";
    let presentation = sources
        .platform_catalog()
        .map(|catalog| PlatformPresentation {
            catalog,
            receiver: ty,
            applied_owner,
            language: sources.display_language(),
        });
    for method in &ty.methods {
        if !platform_available(items.platform_site, &method.contexts, method.server_call) {
            continue;
        }
        if sources.cancelled() {
            return;
        }
        items.platform_pair(
            (&method.ru, &method.en),
            if global {
                CompletionKind::Function
            } else {
                CompletionKind::Method
            },
            if global { 5 } else { 0 },
            |label| {
                presentation
                    .as_ref()
                    .filter(|_| !exact)
                    .and_then(|value| value.method_detail(method, label))
            },
            preference,
            Some((&ty.id, applied_owner)),
        );
    }
}

fn platform_items_for(
    ty: &PlatformType,
    applied_owner: Option<&str>,
    sources: &dyn CompletionSources,
    items: &mut Items,
    enum_only: bool,
) {
    let exact = items.exact_name.is_some();
    let preference = if exact {
        None
    } else {
        sources.platform_name_preference()
    };
    let presentation = sources
        .platform_catalog()
        .map(|catalog| PlatformPresentation {
            catalog,
            receiver: ty,
            applied_owner,
            language: sources.display_language(),
        });
    let global = ty.id == "objects/Global context";
    if !enum_only {
        platform_method_items(ty, applied_owner, sources, items, preference);
    }
    for property in &ty.properties {
        if sources.cancelled() {
            return;
        }
        if (enum_only && !ty.enum_values.contains(&property.ru))
            || !platform_available(items.platform_site, &property.contexts, false)
            || completion_metadata::placeholder(&property.ru)
            || completion_metadata::placeholder(&property.en)
        {
            continue;
        }
        items.platform_pair(
            (&property.ru, &property.en),
            CompletionKind::Property,
            if global { 5 } else { 1 },
            |label| {
                presentation
                    .as_ref()
                    .filter(|_| !exact)
                    .and_then(|value| value.property_detail(property, label))
            },
            preference,
            Some((&ty.id, applied_owner)),
        );
    }
}

struct CallerScope {
    role: Option<ModuleRole>,
    common: Option<CommonModuleProperties>,
}

impl CallerScope {
    fn new(sources: &dyn CompletionSources) -> Self {
        Self {
            role: sources.caller_role(),
            common: sources
                .caller_common_module()
                .and_then(|name| sources.common_module_properties(&name)),
        }
    }

    fn caller(&self, contexts: &CompletionContexts, offset: usize) -> CompletionSite {
        let caller = self.site(contexts.caller_at_offset(offset));
        if caller.is_empty() {
            return self.site(CompletionSite::unrestricted());
        }
        caller
    }

    fn site(&self, mut site: CompletionSite) -> CompletionSite {
        if let Some(role) = self.role {
            site.restrict(role, self.common.as_ref())
        }
        site
    }
}

fn common_module_items(
    parsed: &ParsedModule<'_>,
    offset: usize,
    sources: &dyn CompletionSources,
    module: &str,
    items: &mut Items,
) {
    let context = items.exact_name.is_none().then(|| {
        let caller = CallerScope::new(sources).caller(&CompletionContexts::new(parsed), offset);
        (caller, sources.common_module_properties(module))
    });
    let reachable = |mut site: CompletionSite| {
        let Some((caller, props)) = &context else {
            return true;
        };
        site.restrict(ModuleRole::Common, props.as_ref());
        let bridge = props.as_ref().and_then(|p| p.server_call) != Some(false);
        caller.may_call(&site, bridge)
    };
    if let Some(api) = sources.common_module_api(module) {
        for method in api.methods {
            if !reachable(method.compilation) {
                continue;
            }
            let recommendation = method_recommendation(method.area, api.boundary);
            items.add(CompletionItem {
                edit: None,
                method: Some(CompletionMethod {
                    platform_owner: None,
                    applied_owner: None,
                    name: method.name.clone(),
                    common_module: Some(module.to_owned()),
                }),
                label: method.name,
                kind: CompletionKind::Method,
                rank: 0,
                detail: Some(method.signature),
                recommendation,
            });
        }
        return;
    }
    let Some(text) = sources.common_module_text(module) else {
        return;
    };
    let parsed_target = parse(&text);
    let contexts = CompletionContexts::new(&parsed_target);
    for method in methods(&parsed_target.editor_symbols())
        .into_iter()
        .filter(|method| {
            method.is_export && reachable(contexts.at_offset(method.selection_range.start))
        })
    {
        items.push(
            &method.name,
            CompletionKind::Method,
            0,
            Some(method.signature_label()),
            Some(CompletionMethod {
                platform_owner: None,
                applied_owner: None,
                name: method.name.clone(),
                common_module: Some(module.to_owned()),
            }),
        );
    }
}

struct ModuleReturnResolver<'a> {
    sources: &'a dyn CompletionSources,
    module_names: Vec<String>,
}

impl ModuleReturnResolver<'_> {
    fn registered(&self, name: &str) -> Option<String> {
        let lower = name.to_lowercase();
        self.module_names
            .iter()
            .find(|name| name.to_lowercase() == lower)
            .cloned()
    }

    fn resolve(
        &self,
        chain: &[ReceiverSegment],
        current: &ParsedModule<'_>,
        offset: usize,
        depth: usize,
    ) -> Option<String> {
        let depth = depth.checked_sub(1)?;
        if chain.iter().any(|part| !part.indices.is_empty()) {
            return None;
        }
        let (first, rest) = chain.split_first()?;
        let mut module = if first.call {
            self.result(current, &first.name, false, depth)?
        } else {
            if has_variable_binding(current, offset, &first.name) {
                return None;
            }
            self.registered(&first.name)?
        };
        for step in rest {
            if !step.call || self.sources.cancelled() {
                return None;
            }
            let text = self.sources.common_module_text(&module)?;
            module = self.result(&parse(&text), &step.name, true, depth)?;
        }
        Some(module)
    }

    fn result(
        &self,
        parsed: &ParsedModule<'_>,
        name: &str,
        exported: bool,
        depth: usize,
    ) -> Option<String> {
        let method = find_method(&parsed.editor_symbols(), name, exported)?;
        if method.kind != EditorSymbolKind::Function {
            return None;
        }
        if let Some(module) = documented_return_module(method.description.as_deref().unwrap_or(""))
        {
            return self.registered(module);
        }
        let paths = parsed.return_receivers(&method)?;
        let mut results = paths
            .iter()
            .map(|chain| self.resolve(chain, parsed, method.range.end.saturating_sub(1), depth));
        let first = results.next()??;
        results
            .all(|result| result.as_deref() == Some(first.as_str()))
            .then_some(first)
    }
}

fn documented_return_module(description: &str) -> Option<&str> {
    let mut lines = description.lines().map(str::trim);
    lines.find(|line| {
        matches!(
            line.to_lowercase().as_str(),
            "возвращаемое значение:" | "returns:"
        )
    })?;
    let line = lines.find(|line| !line.is_empty())?;
    let (kind, name) = line.split_whitespace().next()?.split_once('.')?;
    (kind.eq_ignore_ascii_case("CommonModule") && !name.is_empty()).then_some(name)
}

/// The members `path` reaches, when it names an object or a row of a
/// tabular section. A variable takes the type of its last assignment or
/// loop before the cursor: an object created by
/// `Справочники.X.СоздатьЭлемент()`, a row of a section the loop walks.
/// A name neither declares is the module's own object: `ЭтотОбъект` in an
/// object module, `Объект` in a form.
fn object_of(
    parsed: &ParsedModule<'_>,
    offset: usize,
    path: &[String],
    sources: &dyn CompletionSources,
    depth: usize,
) -> Option<ObjectMembers> {
    let depth = depth.checked_sub(1)?;
    let [variable] = path else {
        return None;
    };
    let assigned = parsed.visible_assigned_call(offset, variable);
    let looped = parsed.loop_collection(offset, variable);
    let assigned_last = match (&assigned, &looped) {
        (Some((assigned, _)), Some((looped, _))) => assigned > looped,
        (Some(_), None) => true,
        (None, Some(_)) => false,
        (None, None) => {
            if has_variable_binding(parsed, offset, variable) {
                return None;
            }
            let owner = sources.module_owner()?;
            let lower = variable.to_lowercase();
            let names_owner = if owner.form {
                matches!(lower.as_str(), "объект" | "object")
            } else {
                matches!(lower.as_str(), "этотобъект" | "thisobject")
            };
            if names_owner && owner.form {
                let Some(form) = sources.form_attributes() else {
                    return object_members(sources, &owner.kind, &owner.name);
                };
                let mut attributes = form
                    .attributes
                    .iter()
                    .filter(|(name, _)| unica_bsl_parser::symbols::same_name(name, variable));
                let (_, ty) = attributes.next()?;
                if attributes.next().is_some() {
                    return None;
                }
                let (class, name) = ty.as_deref()?.split_once('.')?;
                let kind = class
                    .strip_suffix("Object")
                    .or_else(|| class.strip_suffix("Ref"))?;
                return owner_fields(sources, kind, name);
            }
            return names_owner
                .then(|| owner_fields(sources, &owner.kind, &owner.name))
                .flatten();
        }
    };
    if assigned_last {
        let (at, call) = assigned?;
        let [manager, name, create] = call.as_slice() else {
            return None;
        };
        let kind = manager_kind(manager).filter(|_| !has_variable_binding(parsed, at, manager))?;
        let create = create.to_lowercase();
        let creates = create.starts_with("создать") || create.starts_with("create");
        return (creates && metadata_kind_has_objects(kind))
            .then(|| object_members(sources, kind, name))
            .flatten();
    }
    let (_, collection) = looped?;
    let (owner, section) = collection.split_at(collection.len().checked_sub(1)?);
    let owner = object_of(parsed, offset, owner, sources, depth)?;
    let section = section[0].to_lowercase();
    owner
        .tabular_sections
        .into_iter()
        .find(|(name, _)| name.to_lowercase() == section)
        .map(|(name, columns)| ObjectMembers {
            attribute_types: owner
                .tabular_column_types
                .into_iter()
                .filter_map(|((section, column), ty)| (section == name).then_some((column, ty)))
                .collect(),
            tabular_column_types: BTreeMap::new(),
            attributes: columns,
            tabular_sections: Vec::new(),
        })
}

/// The members of `kind` `name`, the name matched to its registration in
/// any case, as code may spell it.
fn object_members(
    sources: &dyn CompletionSources,
    kind: &str,
    name: &str,
) -> Option<ObjectMembers> {
    let lower = name.to_lowercase();
    let registered = sources
        .metadata_names(kind)
        .into_iter()
        .find(|known| known.to_lowercase() == lower)?;
    sources.object_members(kind, &registered)
}

fn owner_fields(sources: &dyn CompletionSources, kind: &str, name: &str) -> Option<ObjectMembers> {
    let owner = sources
        .metadata_names(kind)
        .into_iter()
        .find(|known| unica_bsl_parser::symbols::same_name(known, name))?;
    let mut fields = sources.object_members(kind, &owner)?;
    fields
        .attributes
        .extend(sources.common_attribute_names(kind, &owner));
    Some(fields)
}

fn module_attribute(
    items: &mut Items,
    name: &str,
    ty: Option<&str>,
    owner: &str,
    language: Option<ScriptVariant>,
) {
    let detail = match ty {
        Some(ty) => format!("{} · Реквизит {owner}", display_type_text(ty, language)),
        None => format!("Реквизит {owner}"),
    };
    items.push(name, CompletionKind::Field, 2, Some(detail), None);
}
fn object_items(
    members: &ObjectMembers,
    rank: u8,
    language: Option<ScriptVariant>,
    items: &mut Items,
) {
    for attribute in &members.attributes {
        items.push(
            attribute,
            CompletionKind::Field,
            rank,
            Some(members.attribute_types.get(attribute).map_or_else(
                || "Реквизит".to_owned(),
                |ty| format!("{} · Реквизит", display_type_text(ty, language)),
            )),
            None,
        );
    }
    section_items(members, rank, items);
}
fn section_items(members: &ObjectMembers, rank: u8, items: &mut Items) {
    for (section, _) in &members.tabular_sections {
        items.push(
            section,
            CompletionKind::Struct,
            rank,
            Some("Табличная часть".to_owned()),
            None,
        );
    }
}

fn manager_kind(name: &str) -> Option<&'static str> {
    metadata_collection_kind(name)
        .filter(|kind| metadata_manager_kinds().any(|known| known == *kind))
}

/// Every method of a symbol tree, regions flattened.
fn methods(symbols: &[EditorSymbol]) -> Vec<EditorSymbol> {
    let mut found = Vec::new();
    for symbol in symbols {
        if symbol.kind == EditorSymbolKind::Region {
            found.extend(methods(&symbol.children));
        } else {
            found.push(symbol.clone());
        }
    }
    found
}

fn find_method(symbols: &[EditorSymbol], name: &str, exported: bool) -> Option<EditorSymbol> {
    let name = name.to_lowercase();
    symbols.iter().find_map(|symbol| {
        if symbol.kind == EditorSymbolKind::Region {
            find_method(&symbol.children, &name, exported)
        } else {
            (symbol.name.to_lowercase() == name && (!exported || symbol.is_export))
                .then(|| symbol.clone())
        }
    })
}

#[cfg(test)]
#[path = "completion_tests.rs"]
mod tests;
