//! Existing registered subsystem topology facts and role/membership semantics.
use crate::subsystem::{EffectiveSubsystemRole, SubsystemAddress};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use unica_address::address::{NodeKind, QualifiedAddress};
use unica_address::source_target::{MetadataAddress, TargetKind};
use uuid::Uuid;
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubsystemTopology {
    pub roots: Vec<SubsystemTopologyNode>,
    pub dependency_paths: Vec<PathBuf>,
    pub dependency_documents: Vec<SubsystemTopologyDependencyDocument>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubsystemTopologyDependencyDocument {
    pub path: PathBuf,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubsystemTopologyNode {
    pub address: SubsystemAddress,
    pub name: String,
    pub role: EffectiveSubsystemRole,
    pub content: Vec<ContentReference>,
    pub children: Vec<SubsystemTopologyNode>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContentReference {
    MetadataAddress(MetadataAddress),
    Uuid(Uuid),
    /// A nested subsystem in the content (`Subsystem.A.Subsystem.B`): the
    /// platform allows it, and it names no object outside the subsystem tree.
    Subsystem(SubsystemAddress),
}

impl ContentReference {
    fn matches(&self, identity: &MetadataObjectIdentity) -> bool {
        match self {
            Self::MetadataAddress(address) => address == &identity.address,
            Self::Uuid(uuid) => uuid == &identity.uuid,
            Self::Subsystem(_) => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetadataObjectIdentity {
    pub address: MetadataAddress,
    pub uuid: Uuid,
}

/// Only direct declarations are edges for descent. A missing list of
/// references differs from a declared, empty one.
pub struct DirectSubsystemContent {
    pub references: Option<Vec<String>>,
    pub children: Vec<String>,
}

/// A canonical logical path, or the original reference when it has no
/// object kind. Keep the validation result through to projection.
#[derive(serde::Serialize)]
pub struct SubtreeTarget {
    reference: String,
    kind: Option<&'static str>,
    subsystems: Vec<String>,
}

#[derive(Default)]
pub struct SubtreeContent {
    pub targets: Vec<SubtreeTarget>,
    pub missing: Vec<String>,
    positions: HashMap<String, usize>,
}

/// Only an object can be a member. A collection, a module terminal and
/// a structural branch can all be valid view addresses without being objects.
pub fn content_target(source_set: &str, reference: &str) -> Option<(String, &'static str)> {
    let at = QualifiedAddress::parse(&format!("{source_set}:{reference}")).ok()?;
    let parts = at.segments();
    if parts.is_empty() || parts.iter().any(|part| part.name().is_none()) {
        return None;
    }
    let path = at.logical_path();
    if parts.iter().all(|part| part.kind() == NodeKind::Subsystem)
        || MetadataAddress::parse_logical(&path)
            .is_ok_and(|object| object.target_kind() == TargetKind::MetadataObject)
    {
        Some((path, parts.last()?.kind().as_str()))
    } else {
        None
    }
}

impl SubtreeContent {
    /// Append in registration order. Calls for one subsystem are contiguous,
    /// so only the last source can be a repeated direct inclusion.
    pub fn include(&mut self, source_set: &str, source: String, references: Option<Vec<String>>) {
        let Some(references) = references else {
            self.missing.push(source);
            return;
        };
        for reference in references {
            // Merge kind aliases before counting and paging. Unaddressable
            // values retain their original spelling for the diagnostic.
            let (reference, kind) = match content_target(source_set, &reference) {
                Some((path, kind)) => (path, Some(kind)),
                None => (reference, None),
            };
            let position = self.positions.entry(reference.clone()).or_insert_with(|| {
                self.targets.push(SubtreeTarget {
                    reference,
                    kind,
                    subsystems: Vec::new(),
                });
                self.targets.len() - 1
            });
            let sources = &mut self.targets[*position].subsystems;
            if sources.last() != Some(&source) {
                sources.push(source.clone());
            }
        }
    }
}

impl SubsystemTopology {
    pub fn dependency_paths(&self) -> &[PathBuf] {
        &self.dependency_paths
    }

    pub fn dependency_documents(&self) -> &[SubsystemTopologyDependencyDocument] {
        &self.dependency_documents
    }

    pub fn functional_addresses(&self) -> Vec<SubsystemAddress> {
        functional_addresses_in(&self.roots)
    }

    pub fn interface_addresses(&self) -> Vec<SubsystemAddress> {
        interface_addresses_in(&self.roots)
    }

    pub fn interface_memberships(&self, object_ref: &str) -> Vec<SubsystemAddress> {
        self.memberships_by_metadata_address(object_ref, EffectiveSubsystemRole::Interface)
    }

    pub fn functional_memberships(&self, object_ref: &str) -> Vec<SubsystemAddress> {
        self.memberships_by_metadata_address(object_ref, EffectiveSubsystemRole::Functional)
    }

    pub fn interface_memberships_for(
        &self,
        identity: &MetadataObjectIdentity,
    ) -> Vec<SubsystemAddress> {
        collect_addresses(
            &self.roots,
            EffectiveSubsystemRole::Interface,
            Some(MembershipSelector::Identity(identity)),
        )
    }

    pub fn functional_memberships_for(
        &self,
        identity: &MetadataObjectIdentity,
    ) -> Vec<SubsystemAddress> {
        collect_addresses(
            &self.roots,
            EffectiveSubsystemRole::Functional,
            Some(MembershipSelector::Identity(identity)),
        )
    }

    fn memberships_by_metadata_address(
        &self,
        object_ref: &str,
        role: EffectiveSubsystemRole,
    ) -> Vec<SubsystemAddress> {
        let Ok(address) = MetadataAddress::parse_logical(object_ref) else {
            return Vec::new();
        };
        collect_addresses(
            &self.roots,
            role,
            Some(MembershipSelector::MetadataAddress(&address)),
        )
    }
}

/// Prefix of the library description module (`ОбновлениеИнформационнойБазыБСП`
/// and its siblings). A root that holds such a module is a library root by
/// the 1C development standards convention, not by a platform property.
pub const STANDARD_LIBRARY_MODULE_PREFIX: &str = "CommonModule.ОбновлениеИнформационнойБазы";

/// One subsystem that has an object in its content: `direct` for the
/// subsystem that lists the object, not for its ancestors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubsystemMembership {
    pub address: SubsystemAddress,
    pub direct: bool,
}

/// A library root by the standards convention and the module that marks it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryRoot {
    pub address: SubsystemAddress,
    pub module: MetadataAddress,
}

impl SubsystemTopology {
    /// Every subsystem that holds `address` (or `uuid`) in its content, and
    /// the ancestors of each, in topology order. A subsystem that lists the
    /// object itself is direct even when it is also an ancestor of another.
    pub fn memberships_of(
        &self,
        address: &MetadataAddress,
        uuid: Option<Uuid>,
    ) -> Vec<SubsystemMembership> {
        fn visit(
            nodes: &[SubsystemTopologyNode],
            holds: &dyn Fn(&ContentReference) -> bool,
            ancestors: &mut Vec<SubsystemAddress>,
            output: &mut Vec<SubsystemMembership>,
        ) {
            for node in nodes {
                if node.content.iter().any(holds) {
                    for ancestor in ancestors.iter() {
                        if !output.iter().any(|known| &known.address == ancestor) {
                            output.push(SubsystemMembership {
                                address: ancestor.clone(),
                                direct: false,
                            });
                        }
                    }
                    match output
                        .iter_mut()
                        .find(|known| known.address == node.address)
                    {
                        Some(known) => known.direct = true,
                        None => output.push(SubsystemMembership {
                            address: node.address.clone(),
                            direct: true,
                        }),
                    }
                }
                ancestors.push(node.address.clone());
                visit(&node.children, holds, ancestors, output);
                ancestors.pop();
            }
        }
        let holds = |reference: &ContentReference| match reference {
            ContentReference::MetadataAddress(actual) => actual == address,
            ContentReference::Uuid(actual) => Some(*actual) == uuid,
            ContentReference::Subsystem(_) => false,
        };
        let mut output = Vec::new();
        visit(&self.roots, &holds, &mut Vec::new(), &mut output);
        output
    }

    /// Library roots by the standards convention: top-level subsystems outside the
    /// command interface whose tree holds a `ОбновлениеИнформационнойБазы…`
    /// common module. Without such a module there are no roots.
    pub fn library_roots(&self) -> Vec<LibraryRoot> {
        fn module_in(node: &SubsystemTopologyNode) -> Option<MetadataAddress> {
            node.content
                .iter()
                .find_map(|reference| match reference {
                    ContentReference::MetadataAddress(address)
                        if address.as_str().starts_with(STANDARD_LIBRARY_MODULE_PREFIX) =>
                    {
                        Some(address.clone())
                    }
                    _ => None,
                })
                .or_else(|| node.children.iter().find_map(module_in))
        }
        self.roots
            .iter()
            .filter(|root| root.role == EffectiveSubsystemRole::Functional)
            .filter_map(|root| {
                module_in(root).map(|module| LibraryRoot {
                    address: root.address.clone(),
                    module,
                })
            })
            .collect()
    }
}

/// Functional scope for one metadata object in one source set.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SubsystemCompletionMembership {
    direct: HashSet<SubsystemAddress>,
    libraries: HashSet<SubsystemAddress>,
}

impl SubsystemCompletionMembership {
    pub fn same_subsystem(&self, other: &Self) -> bool {
        !self.direct.is_disjoint(&other.direct)
    }

    pub fn same_library(&self, other: &Self) -> bool {
        !self.libraries.is_disjoint(&other.libraries)
    }
}

/// Inverse lookup for completion. One source set owns all addresses in this index.
/// An object may be listed by logical address, UUID, or both.
#[derive(Default)]
pub struct SubsystemMembershipIndex {
    addresses: HashMap<MetadataAddress, SubsystemCompletionMembership>,
    uuids: HashMap<Uuid, SubsystemCompletionMembership>,
}

impl SubsystemMembershipIndex {
    pub fn from_topology(topology: &SubsystemTopology) -> Self {
        let libraries: HashSet<_> = topology
            .library_roots()
            .into_iter()
            .map(|root| root.address)
            .collect();
        let mut index = Self::default();
        for root in &topology.roots {
            index.visit(root, libraries.get(&root.address));
        }
        index
    }

    fn visit(&mut self, node: &SubsystemTopologyNode, library: Option<&SubsystemAddress>) {
        let functional = node.role == EffectiveSubsystemRole::Functional;
        if functional || library.is_some() {
            for reference in &node.content {
                let membership = match reference {
                    ContentReference::MetadataAddress(address) => {
                        self.addresses.entry(address.clone()).or_default()
                    }
                    ContentReference::Uuid(uuid) => self.uuids.entry(*uuid).or_default(),
                    ContentReference::Subsystem(_) => continue,
                };
                if functional {
                    membership.direct.insert(node.address.clone());
                }
                if let Some(library) = library {
                    membership.libraries.insert(library.clone());
                }
            }
        }
        for child in &node.children {
            self.visit(child, library);
        }
    }

    pub fn has_uuid_memberships(&self) -> bool {
        !self.uuids.is_empty()
    }

    pub fn membership(
        &self,
        address: &MetadataAddress,
        uuid: Option<Uuid>,
    ) -> SubsystemCompletionMembership {
        let mut membership = self.addresses.get(address).cloned().unwrap_or_default();
        if let Some(by_uuid) = uuid.and_then(|uuid| self.uuids.get(&uuid)) {
            membership.direct.extend(by_uuid.direct.iter().cloned());
            membership
                .libraries
                .extend(by_uuid.libraries.iter().cloned());
        }
        membership
    }
}

pub fn functional_addresses_in(nodes: &[SubsystemTopologyNode]) -> Vec<SubsystemAddress> {
    collect_addresses(nodes, EffectiveSubsystemRole::Functional, None)
}

pub fn interface_addresses_in(nodes: &[SubsystemTopologyNode]) -> Vec<SubsystemAddress> {
    collect_addresses(nodes, EffectiveSubsystemRole::Interface, None)
}

fn collect_addresses(
    nodes: &[SubsystemTopologyNode],
    role: EffectiveSubsystemRole,
    content_item: Option<MembershipSelector<'_>>,
) -> Vec<SubsystemAddress> {
    fn visit(
        nodes: &[SubsystemTopologyNode],
        role: EffectiveSubsystemRole,
        content_item: Option<MembershipSelector<'_>>,
        output: &mut Vec<SubsystemAddress>,
    ) {
        for node in nodes {
            if node.role == role
                && content_item
                    .is_none_or(|item| node.content.iter().any(|value| item.matches(value)))
            {
                output.push(node.address.clone());
            }
            visit(&node.children, role, content_item, output);
        }
    }

    let mut output = Vec::new();
    visit(nodes, role, content_item, &mut output);
    output
}

#[derive(Clone, Copy)]
enum MembershipSelector<'a> {
    Identity(&'a MetadataObjectIdentity),
    MetadataAddress(&'a MetadataAddress),
}

impl MembershipSelector<'_> {
    fn matches(self, reference: &ContentReference) -> bool {
        match self {
            Self::Identity(identity) => reference.matches(identity),
            Self::MetadataAddress(expected) => {
                matches!(reference, ContentReference::MetadataAddress(actual) if actual == expected)
            }
        }
    }
}

#[cfg(test)]
mod completion_tests {
    use super::*;

    fn module(name: &str) -> MetadataAddress {
        MetadataAddress::parse_logical(&format!("CommonModule.{name}")).unwrap()
    }

    fn node(
        address: &str,
        role: EffectiveSubsystemRole,
        modules: &[&str],
        children: Vec<SubsystemTopologyNode>,
    ) -> SubsystemTopologyNode {
        SubsystemTopologyNode {
            address: SubsystemAddress::parse(address).unwrap(),
            name: address.rsplit('.').next().unwrap().to_owned(),
            role,
            content: modules
                .iter()
                .map(|name| ContentReference::MetadataAddress(module(name)))
                .collect(),
            children,
        }
    }

    #[test]
    fn completion_uses_direct_functional_memberships_and_all_library_roots() {
        use EffectiveSubsystemRole::{Functional, Interface};

        let uuid = Uuid::from_u128(17);
        let mut purchasing = node(
            "Store.Purchasing",
            Functional,
            &["Orders", "Shared"],
            vec![],
        );
        purchasing.content.push(ContentReference::Uuid(uuid));
        let sales = node("Store.Sales", Functional, &["Sales"], vec![]);
        let store = node(
            "Store",
            Functional,
            &["ОбновлениеИнформационнойБазыStore"],
            vec![purchasing, sales],
        );
        let billing = node(
            "Billing",
            Functional,
            &["ОбновлениеИнформационнойБазыBilling", "Shared", "Billing"],
            vec![],
        );
        let command_interface = node("Menu", Interface, &["Orders", "External"], vec![]);
        let index = SubsystemMembershipIndex::from_topology(&SubsystemTopology {
            roots: vec![store, billing, command_interface],
            dependency_paths: vec![],
            dependency_documents: vec![],
        });
        let get = |name| index.membership(&module(name), None);
        let orders = get("Orders");
        let sales = get("Sales");
        let shared = get("Shared");
        let billing = get("Billing");
        let external = get("External");
        let by_uuid = index.membership(&module("RegisteredByUuid"), Some(uuid));

        assert!(orders.same_subsystem(&shared));
        assert!(orders.same_subsystem(&by_uuid));
        assert!(sales.same_library(&by_uuid));
        assert!(!sales.same_subsystem(&orders));
        assert!(!orders.same_library(&billing));
        assert!(shared.same_library(&sales));
        assert!(shared.same_library(&billing));
        assert!(!orders.same_subsystem(&external));
        assert!(!orders.same_library(&external));
    }
}
