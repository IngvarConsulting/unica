//! A registered object names a concrete instance of a help template. Follow
//! the help's own links for its methods and keep the metadata owner only
//! while the chain stays in that template family.
use super::{
    manager_kind, platform_items, platform_member_result, platform_member_type, CompletionSources,
    Items, ModuleRole, PlatformCatalog, PlatformType,
};
use unica_address::address::NodeKind;

pub(super) fn module_instance_type<'a>(
    catalog: &'a PlatformCatalog,
    role: ModuleRole,
    sources: &dyn CompletionSources,
) -> Option<&'a PlatformType> {
    let template = match role {
        ModuleRole::Common => return catalog.type_by_name("CommonModule"),
        ModuleRole::Form => return catalog.type_by_name("ClientApplicationForm"),
        ModuleRole::Command => return catalog.type_by_name("CommandInterfaceCommand"),
        ModuleRole::Object | ModuleRole::RecordSet | ModuleRole::ValueManager => {
            let owner = sources.caller_owner_kind()?;
            if matches!(
                owner,
                NodeKind::ExternalDataProcessor | NodeKind::ExternalReport
            ) {
                return catalog.type_by_name(owner.as_str());
            }
            owner
                .declaration()
                .generated_types?
                .iter()
                .find_map(|&(name, category)| (category == role.as_str()).then_some(name))?
        }
        _ => return None,
    };
    catalog.types.iter().find(|ty| {
        ty.en
            .split_once(".<")
            .is_some_and(|(prefix, _)| prefix == template)
    })
}

pub(super) fn collection_items(name: &str, sources: &dyn CompletionSources, items: &mut Items) {
    if let Some(ty) = sources
        .platform_catalog()
        .and_then(|catalog| collection_type(catalog, name))
    {
        platform_items(ty, None, sources, items);
    }
}

pub(super) fn current_module_type(
    sources: &dyn CompletionSources,
) -> Option<(&PlatformType, String)> {
    let role = sources.caller_role()?;
    let owner = match role {
        super::ModuleRole::Manager => sources.caller_manager_owner()?,
        super::ModuleRole::Object => sources.module_owner()?,
        _ => return None,
    };
    let catalog = sources.platform_catalog()?;
    let collection = collection_type(
        catalog,
        super::metadata_collection_names(&owner.kind)?.first()?,
    )?;
    let manager = manager_template(catalog, collection)?;
    let ty = if role == super::ModuleRole::Manager {
        manager
    } else {
        let prefix = manager.en.split_once(".<")?.0.strip_suffix("Manager")?;
        let object_prefix = format!("{prefix}Object");
        catalog.types.iter().find(|ty| {
            template_family(ty) == template_family(manager)
                && ty
                    .en
                    .split_once(".<")
                    .is_some_and(|(prefix, _)| prefix == object_prefix)
        })?
    };
    Some((ty, owner.name))
}

fn collection_type<'a>(catalog: &'a PlatformCatalog, name: &str) -> Option<&'a PlatformType> {
    platform_member_type(
        catalog,
        catalog.type_by_id("objects/Global context")?,
        name,
        false,
    )
}

pub(super) struct TypedReceiver<'a> {
    pub(super) ty: &'a PlatformType,
    pub(super) owner: Option<(&'static str, String)>,
}

impl<'a> TypedReceiver<'a> {
    pub(super) fn resolve<'b>(
        mut chain: impl Iterator<Item = (&'b str, bool)>,
        sources: &'a dyn CompletionSources,
    ) -> Option<Self> {
        let (root, false) = chain.next()? else {
            return None;
        };
        let (second, is_call) = chain.next()?;
        let kind = manager_kind(root)?;
        let catalog = sources.platform_catalog()?;
        let collection = collection_type(catalog, root)?;
        let object = (!is_call)
            .then(|| {
                let wanted = second.to_lowercase();
                sources
                    .metadata_names(kind)
                    .into_iter()
                    .find(|name| name.to_lowercase() == wanted)
            })
            .flatten();
        let mut receiver = match object {
            Some(object) => Self {
                ty: manager_template(catalog, collection)?,
                owner: Some((kind, object)),
            },
            None if !placeholder(second) => Self {
                ty: platform_member_type(catalog, collection, second, is_call)?,
                owner: None,
            },
            None => return None,
        };
        for (name, call) in chain {
            receiver = receiver.follow(catalog, name, call, sources)?;
        }
        Some(receiver)
    }

    /// Only use an iteration element as an indexed row for platform collections
    /// that also support positional lookup. Maps and structures index by key.
    pub(super) fn indexed(mut self, catalog: &'a PlatformCatalog, count: usize) -> Option<Self> {
        for _ in 0..count {
            if !matches!(
                self.ty.en.as_str(),
                "ValueTable"
                    | "ValueTreeRowCollection"
                    | "ValueList"
                    | "ValueTableColumnCollection"
            ) {
                return None;
            }
            let [element] = self.ty.collection_element.as_slice() else {
                return None;
            };
            let unica_bsl_types::TypeName::Context(id) = &element.ty else {
                return None;
            };
            self.ty = catalog.type_by_id(id)?;
            self.owner = None;
        }
        Some(self)
    }

    pub(super) fn follow(
        self,
        catalog: &'a PlatformCatalog,
        name: &str,
        call: bool,
        sources: &dyn CompletionSources,
    ) -> Option<Self> {
        let (receiver, optional) = self.follow_result(catalog, name, call, sources)?;
        (!optional).then_some(receiver)
    }

    pub(super) fn follow_result(
        mut self,
        catalog: &'a PlatformCatalog,
        name: &str,
        call: bool,
        sources: &dyn CompletionSources,
    ) -> Option<(Self, bool)> {
        let family = template_family(self.ty);
        let (ty, optional) =
            if let Some(result) = platform_member_result(catalog, self.ty, name, call) {
                result
            } else {
                let (kind, owner) = self.owner.as_ref()?;
                if call
                    || !self.is_manager(sources)
                    || !sources
                        .predefined_names(kind, owner)
                        .iter()
                        .any(|item| unica_bsl_parser::symbols::same_name(item, name))
                {
                    return None;
                }
                (manager_template(catalog, self.ty)?, false)
            };
        self.ty = ty;
        if template_family(self.ty) != family || !is_applied_template(self.ty) {
            self.owner = None;
        }
        Some((self, optional))
    }

    pub(super) fn type_name(&self) -> String {
        self.localized_type_name(false)
    }

    pub(super) fn localized_type_name(&self, english: bool) -> String {
        let name = if (english && !self.ty.en.is_empty()) || self.ty.ru.is_empty() {
            &self.ty.en
        } else {
            &self.ty.ru
        };
        match (&self.owner, name.split_once(".<")) {
            (Some((_, owner)), Some((prefix, _))) => format!("{prefix}.{owner}"),
            _ => name.to_owned(),
        }
    }

    fn is_manager(&self, sources: &dyn CompletionSources) -> bool {
        let Some((kind, _)) = &self.owner else {
            return false;
        };
        let Some(catalog) = sources.platform_catalog() else {
            return false;
        };
        super::metadata_collection_names(kind)
            .and_then(|names| names.first().copied())
            .and_then(|root| collection_type(catalog, root))
            .and_then(|collection| manager_template(catalog, collection))
            .is_some_and(|manager| manager.id == self.ty.id)
    }

    fn catalog_manager_text(&self, sources: &dyn CompletionSources) -> Option<String> {
        let (kind, name) = self.owner.as_ref()?;
        if *kind != "Catalog" {
            return None;
        }
        let catalog = sources.platform_catalog()?;
        let collection =
            collection_type(catalog, super::metadata_collection_names(kind)?.first()?)?;
        if self.ty.id != manager_template(catalog, collection)?.id {
            return None;
        }
        sources.manager_module_text(kind, name)
    }

    pub(super) fn items(
        self,
        parsed: &super::ParsedModule<'_>,
        offset: usize,
        sources: &dyn CompletionSources,
        items: &mut Items,
    ) {
        if let Some((kind, owner)) = self.owner.as_ref().filter(|_| self.is_manager(sources)) {
            for item in sources.predefined_names(kind, owner) {
                items.push(&item, super::CompletionKind::Property, 0, None, None);
            }
        }
        let applied_name = self.owner.as_ref().map(|(_, name)| name.as_str());
        if let Some((kind, object)) = self.owner.as_ref().filter(|_| shows_object_fields(self.ty)) {
            if let Some(members) = super::owner_fields(sources, kind, object) {
                super::object_items(&members, 2, sources.display_language(), items);
            }
        }
        if let Some(text) = self.catalog_manager_text(sources) {
            let target = super::parse(&text);
            let visibility = items.exact_name.is_none().then(|| {
                (
                    super::CallerScope::new(sources)
                        .caller(&super::CompletionContexts::new(parsed), offset),
                    super::CompletionContexts::new(&target),
                )
            });
            for method in super::methods(&target.editor_symbols())
                .into_iter()
                .filter(|method| method.is_export)
            {
                if let Some((caller, contexts)) = &visibility {
                    let mut site = contexts.at_offset(method.selection_range.start);
                    site.restrict(super::ModuleRole::Manager, None);
                    if !caller.may_call(&site, false) {
                        continue;
                    }
                }
                items.push(
                    &method.name,
                    super::CompletionKind::Method,
                    0,
                    Some(method.signature_label()),
                    None,
                );
            }
        }
        platform_items(self.ty, applied_name, sources, items);
    }
}

fn manager_template<'a>(
    catalog: &'a PlatformCatalog,
    collection: &'a PlatformType,
) -> Option<&'a PlatformType> {
    // The help property `<Имя справочника>` links to the manager. The same
    // convention is used by the other metadata collection pages.
    let mut templates = collection
        .properties
        .iter()
        .filter(|property| placeholder(&property.ru) || placeholder(&property.en))
        .filter_map(|property| {
            let [reference] = property.types.as_slice() else {
                return None;
            };
            let unica_bsl_types::TypeName::Context(id) = &reference.ty else {
                return None;
            };
            catalog.type_by_id(id)
        })
        .filter(|ty| is_applied_template(ty));
    let template = templates.next()?;
    templates.next().is_none().then_some(template)
}

pub(super) fn placeholder(name: &str) -> bool {
    name.starts_with('<') && name.ends_with('>')
}

fn is_applied_template(ty: &PlatformType) -> bool {
    ty.en.contains(".<") || ty.ru.contains(".<")
}

pub(super) fn template_family(ty: &PlatformType) -> Option<&str> {
    ty.id.rsplit_once('/').map(|(parent, _)| parent)
}

fn shows_object_fields(ty: &PlatformType) -> bool {
    ty.en
        .split_once(".<")
        .is_some_and(|(prefix, _)| prefix.ends_with("Object") || prefix.ends_with("Ref"))
        || ty
            .ru
            .split_once(".<")
            .is_some_and(|(prefix, _)| prefix.ends_with("Объект") || prefix.ends_with("Ссылка"))
}
