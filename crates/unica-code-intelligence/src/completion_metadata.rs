//! A registered object names a concrete instance of a help template. Follow
//! the help's own links for its methods and keep the metadata owner only
//! while the chain stays in that template family.
use super::{
    manager_kind, platform_items, platform_member_type, CompletionSources, Items, PlatformCatalog,
    PlatformType, ReceiverSegment,
};

pub(super) fn collection_items(name: &str, sources: &dyn CompletionSources, items: &mut Items) {
    if let Some(ty) = sources
        .platform_catalog()
        .and_then(|catalog| collection_type(catalog, name))
    {
        platform_items(ty, sources.platform_name_preference(), items);
    }
}

fn collection_type<'a>(catalog: &'a PlatformCatalog, name: &str) -> Option<&'a PlatformType> {
    platform_member_type(
        catalog,
        catalog.type_by_id("objects/Global context")?,
        name,
        false,
    )
}

pub(super) fn path_members(path: &[String], sources: &dyn CompletionSources, items: &mut Items) {
    if let Some(receiver) =
        MetadataReceiver::resolve(path.iter().map(|name| (name.as_str(), false)), sources)
    {
        receiver.items(sources, items);
    }
}

/// A recognized metadata collection consumes the expression even if one of
/// its objects or method results could not be determined.
pub(super) fn called_members(
    chain: &[ReceiverSegment],
    sources: &dyn CompletionSources,
    items: &mut Items,
) -> bool {
    let Some(root) = chain.first().filter(|root| !root.call) else {
        return false;
    };
    if manager_kind(&root.name).is_none() {
        return false;
    }
    if let Some(receiver) = MetadataReceiver::resolve(
        chain.iter().map(|step| (step.name.as_str(), step.call)),
        sources,
    ) {
        receiver.items(sources, items);
    }
    true
}

struct MetadataReceiver<'a> {
    ty: &'a PlatformType,
    owner: Option<(&'static str, String)>,
}

impl<'a> MetadataReceiver<'a> {
    fn resolve<'b>(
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
        let family = template_family(receiver.ty);
        for (name, call) in chain {
            receiver.ty = platform_member_type(catalog, receiver.ty, name, call)?;
            if template_family(receiver.ty) != family || !is_applied_template(receiver.ty) {
                receiver.owner = None;
            }
        }
        Some(receiver)
    }

    fn items(self, sources: &dyn CompletionSources, items: &mut Items) {
        if let Some((kind, object)) = self.owner.filter(|_| shows_object_fields(self.ty)) {
            if let Some(members) = sources.object_members(kind, &object) {
                super::object_items(&members, 2, items);
            }
        }
        platform_items(self.ty, sources.platform_name_preference(), items);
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

fn template_family(ty: &PlatformType) -> Option<&str> {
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
