//! Strict owner and direct-member proof for an accounting register Balance edit.
// module: private

use crate::descriptor_comment::{descriptor_properties, direct};
use roxmltree::{Document, Node};
use std::ops::Range;
use std::path::Path;
use unica_address::source_target::MetadataAddress;
use unica_metadata::{metadata_name_eq, MetaDiagnostic, MetaDiagnosticCode, MetaEditOperation};
use unica_source_contract::proposal::{
    ApplyPlanError, ApplyPlanErrorKind, ApplyProposal, ApplySourceAuthority,
};
use unica_source_contract::SourceSetKind;
use unica_source_designer::owner::{
    prove_already_read_metadata_owner, prove_already_read_source_set_owner, MD_CLASSES_NS,
};
use unica_xml_format::read::{child_elements, direct_text};

pub(crate) fn guard(
    staged: &mut ApplyProposal<'_>,
    authority: &dyn ApplySourceAuthority,
    target: &MetadataAddress,
    relative: &Path,
    preimage: &[u8],
    edit: &MetaEditOperation,
    op_index: usize,
) -> Result<(), ApplyPlanError> {
    let MetaEditOperation::Update { elements, .. } = edit else {
        return Ok(());
    };
    if !elements.iter().any(|element| element.balance.is_some()) {
        return Ok(());
    }

    let path = format!("ops[{op_index}].args.at");
    let invalid = |message: String| {
        ApplyPlanError::new(ApplyPlanErrorKind::InvalidSource, message).at_path(path.clone())
    };
    let root_path = Path::new("Configuration.xml");
    let root = staged
        .read(root_path)
        .map_err(|error| ApplyPlanError::staging(error, path.clone()))?
        .ok_or_else(|| invalid("configuration descriptor was not found".into()))?;
    let root = prove_already_read_source_set_owner(root_path, &root, authority.source_kind())
        .map_err(|error| invalid(error.message))?;
    let owner = prove_already_read_metadata_owner(relative, preimage)
        .map_err(|error| invalid(error.message))?;
    let name = target.as_str().strip_prefix("AccountingRegister.");
    if authority.source_kind() != SourceSetKind::Configuration
        || root.is_configuration_extension()
        || !crate::dialect::root_version::is_writable(root.version())
        || root.version() != Some(authority.expected_format())
        || owner.version() != root.version()
        || owner.artifact_kind() != "AccountingRegister"
        || owner.artifact_name() != name
        || !name.is_some_and(|name| root.registers("AccountingRegister", name))
    {
        return Err(invalid("Balance requires a matching registered accounting register in the writable configuration".into()));
    }
    Ok(())
}

pub(crate) fn member_range(
    xml: &str,
    role: &str,
    name: &str,
) -> Result<Range<usize>, MetaDiagnostic> {
    let invalid = |message: String| {
        MetaDiagnostic::error(MetaDiagnosticCode::InvalidArguments, message).with_field("balance")
    };
    let document = Document::parse(xml).map_err(|error| invalid(error.to_string()))?;
    let properties = descriptor_properties(&document, "AccountingRegister").map_err(invalid)?;
    let owner = properties
        .parent()
        .expect("proved AccountingRegister Properties parent");
    let owner_name = direct(properties, "Name").map_err(invalid)?;
    if !plain_name(owner_name) {
        return Err(invalid(
            "accounting register requires a canonical Name".into(),
        ));
    }
    let members = direct(owner, "ChildObjects").map_err(invalid)?;
    let candidates: Vec<_> = child_elements(members, role)
        .into_iter()
        .filter(|member| {
            child_elements(*member, "Properties")
                .into_iter()
                .flat_map(|properties| child_elements(properties, "Name"))
                .any(|candidate| metadata_name_eq(&direct_text(candidate), name))
        })
        .collect();
    let [member] = candidates.as_slice() else {
        if candidates.is_empty() {
            return Err(MetaDiagnostic::error(
                MetaDiagnosticCode::TargetNotFound,
                format!("element `{name}` was not found"),
            )
            .with_field("name"));
        }
        return Err(invalid(format!(
            "accounting register has more than one {role} named `{name}`"
        )));
    };
    let member_name =
        direct(direct(*member, "Properties").map_err(invalid)?, "Name").map_err(invalid)?;
    if !member.has_tag_name((MD_CLASSES_NS, role)) || !plain_name(member_name) {
        return Err(invalid(format!(
            "accounting register requires a canonical {role} named `{name}`"
        )));
    }
    Ok(member.range())
}

fn plain_name(node: Node<'_, '_>) -> bool {
    node.attributes().len() == 0
        && !node
            .children()
            .any(|part| part.is_element() || part.is_pi())
        && unica_metadata::identifier::is_1c_identifier(&direct_text(node))
}

#[cfg(test)]
mod tests {
    use unica_metadata::{
        MetaCollection, MetaDiagnostic, MetaEditOperation, MetaElementUpdateInput,
    };

    fn descriptor(dimension: &str, resource: &str) -> String {
        format!(
            "<m:MetaDataObject xmlns:m=\"http://v8.1c.ru/8.3/MDClasses\" version=\"2.20\">\r\n\
             <m:AccountingRegister uuid=\"00000000-0000-4000-8000-000000000001\"><m:Properties><m:Name>Ledger</m:Name></m:Properties>\r\n\
             <m:ChildObjects>{dimension}{resource}</m:ChildObjects>\r\n\
             </m:AccountingRegister></m:MetaDataObject>"
        )
    }

    fn member(kind: &str, uuid_last: char, balance: &str) -> String {
        format!(
            "<m:{kind} uuid=\"00000000-0000-4000-8000-00000000000{uuid_last}\"><m:Properties>\r\n\
             <m:Name>SameName</m:Name><m:Type/><m:AccountingFlag/>{balance}\r\n\
             </m:Properties></m:{kind}>"
        )
    }

    fn change(
        xml: &mut String,
        collection: MetaCollection,
        value: bool,
    ) -> Result<(), MetaDiagnostic> {
        let operation = MetaEditOperation::update_accounting_member_balance(
            collection,
            MetaElementUpdateInput {
                name: "SameName".into(),
                ..Default::default()
            },
            value,
        )?;
        let MetaEditOperation::Update { elements, .. } = operation else {
            unreachable!("typed balance uses the existing member update");
        };
        crate::edit::update_typed_element(xml, collection, None, &elements[0])
    }

    /// rule: INV.SOURCE.OBSERVED-BYTES
    #[test]
    fn balance_edit_targets_one_role_and_keeps_sibling_xml_and_noop_bytes() {
        let lexical_true = "<m:Balance>&#x20;tr&#117;e<!--retain-->&#x20;</m:Balance>";
        let dimension = member("Dimension", '2', lexical_true);
        let resource = member("Resource", '3', "<m:Balance>true</m:Balance>");
        let original = descriptor(&dimension, &resource);
        let mut edited = original.clone();
        change(&mut edited, MetaCollection::Dimensions, true).unwrap();
        assert_eq!(edited, original);
        change(&mut edited, MetaCollection::Dimensions, false).unwrap();
        let dim_post = member(
            "Dimension",
            '2',
            "<m:Balance>&#x20;false<!--retain-->&#x20;</m:Balance>",
        );
        assert_eq!(edited, descriptor(&dim_post, &resource));
        change(&mut edited, MetaCollection::Resources, false).unwrap();
        assert_eq!(
            edited,
            descriptor(
                &dim_post,
                &member("Resource", '3', "<m:Balance>false</m:Balance>")
            )
        );
    }

    /// rule: INV.SOURCE.METADATA-MUTATION-VALIDITY
    #[test]
    fn balance_edit_refuses_missing_and_unproved_direct_fields() {
        let good = member("Dimension", '2', "<m:Balance>true</m:Balance>");
        for balance in [
            "",
            "<m:Balance/>",
            "<m:Balance>unknown</m:Balance>",
            "<m:Balance xmlns:m=\"urn:foreign\">true</m:Balance>",
            "<m:Balance><m:Nested>true</m:Nested></m:Balance>",
            "<m:Balance>true</m:Balance><m:Balance>false</m:Balance>",
        ] {
            let original = descriptor(&member("Dimension", '2', balance), "");
            let mut failed = original.clone();
            let error = change(&mut failed, MetaCollection::Dimensions, false).unwrap_err();
            assert_eq!(error.field.as_deref(), Some("balance"));
            assert_eq!(failed, original);
        }
        let duplicated = descriptor(&good, &good);
        let mut failed = duplicated.clone();
        assert!(change(&mut failed, MetaCollection::Dimensions, false).is_err());
        assert_eq!(failed, duplicated);
    }
}
