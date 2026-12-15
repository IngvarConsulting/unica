use super::*;
use unica_source_contract::ACTIVE_SERIALIZATION_FORMAT;

const ROOT_ID: &str = "7bea84c6-1111-4444-8000-000000000000";
const TYPE_ID: &str = "7bea84c6-1111-4444-8000-000000000001";
const VALUE_ID: &str = "7bea84c6-1111-4444-8000-000000000002";
const ATTR_ID: &str = "7bea84c6-1111-4444-8000-000000000003";
const FORM_ID: &str = "7bea84c6-1111-4444-8000-000000000004";

fn metadata(body: &str) -> String {
    format!("\u{feff}<MetaDataObject xmlns='{MD}' xmlns:r='{XR}' xmlns:v='{V8}' xmlns:c='{CFG}' version='{ACTIVE_SERIALIZATION_FORMAT}'>\r\n{body}\r\n</MetaDataObject>")
}

fn files() -> BTreeMap<PathBuf, Vec<u8>> {
    let descriptor = metadata(&format!(concat!(
        "<Document uuid='{0}'><InternalInfo><r:GeneratedType name='DocumentRef.Orders' category='Ref'><r:TypeId>{1}</r:TypeId><r:ValueId>{2}</r:ValueId></r:GeneratedType></InternalInfo>",
        "<Properties><Name>Orders</Name><DefaultObjectForm>Document.Orders.Form.Main</DefaultObjectForm>",
        "<InputByString><r:Field>Document.Orders.StandardAttribute.Number</r:Field></InputByString>",
        "<Comment>Document.Orders.Form.Main</Comment><Synonym><v:item><v:content>c:DocumentRef.Orders</v:content></v:item></Synonym><StandardAttributes><r:StandardAttribute name='Date'><r:FillChecking>DontCheck</r:FillChecking><!-- explicit --></r:StandardAttribute></StandardAttributes></Properties>",
        "<ChildObjects><Attribute uuid='{3}'><Properties><Name>Orders</Name><Type><v:Type>c:DocumentRef.Orders</v:Type><v:Type>c:DocumentRef.OrdersOther</v:Type></Type></Properties></Attribute><Form>Main</Form><Template>Blob</Template><Template>Sheet</Template></ChildObjects></Document>"
    ),ROOT_ID,TYPE_ID,VALUE_ID,ATTR_ID));
    let form = metadata(&format!(
        "<Form uuid='{FORM_ID}'><Properties><Name>Main</Name><FormType>Managed</FormType></Properties></Form>"
    ));
    let body = format!("<Form xmlns='{FORM}' xmlns:v='{V8}' xmlns:c='{CFG}' version='{ACTIVE_SERIALIZATION_FORMAT}'><Attributes><Attribute name='Object' id='1'><Type><v:Type>c:DocumentRef.Orders</v:Type><v:TypeId>{TYPE_ID}</v:TypeId></Type></Attribute></Attributes></Form>");
    BTreeMap::from([
        ("Documents/Orders.xml".into(), descriptor.into_bytes()),
        ("Documents/Orders/Forms/Main.xml".into(), form.into_bytes()),
        ("Documents/Orders/Templates/Blob.xml".into(), metadata("<Template uuid='7bea84c6-1111-4444-8000-000000000005'><Properties><Name>Blob</Name><TemplateType>BinaryData</TemplateType></Properties></Template>").into_bytes()),
        ("Documents/Orders/Templates/Sheet.xml".into(), metadata("<Template uuid='7bea84c6-1111-4444-8000-000000000006'><Properties><Name>Sheet</Name><TemplateType>SpreadsheetDocument</TemplateType></Properties></Template>").into_bytes()),
        (
            "Documents/Orders/Forms/Main/Ext/Form.xml".into(),
            body.into_bytes(),
        ),
        (
            "Documents/Orders/Ext/ObjectModule.bsl".into(),
            b"// Document.Orders".to_vec(),
        ),
        (
            "Documents/Orders/Templates/Blob/Ext/Template.bin".into(),
            vec![0, 255, 1],
        ),
        (
            "Documents/Orders/Templates/Sheet/Ext/Template.xml".into(),
            format!("<document xmlns='http://v8.1c.ru/8.2/data/spreadsheet'><v>{TYPE_ID} c:DocumentRef.Orders</v></document>").into_bytes(),
        ),
    ])
}

#[test]
fn copies_owned_identities_once_and_preserves_non_reference_content() {
    let inputs = files();
    let output = copy_files(
        NodeKind::Document,
        "Orders",
        "OrdersCopy",
        inputs.clone(),
        "attempt",
    )
    .unwrap();
    assert_eq!(
        copy_files(
            NodeKind::Document,
            "Orders",
            "OrdersCopy",
            inputs.clone(),
            "attempt"
        )
        .unwrap(),
        output
    );
    let xml = std::str::from_utf8(&output[Path::new("Documents/OrdersCopy.xml")]).unwrap();
    let doc = Document::parse(xml).unwrap();
    let obj = child(doc.root_element(), MD, "Document").unwrap();
    let internal = child(obj, MD, "InternalInfo").unwrap();
    let generated = child(internal, XR, "GeneratedType").unwrap();
    let t = scalar(child(generated, XR, "TypeId").unwrap()).unwrap();
    let v = scalar(child(generated, XR, "ValueId").unwrap()).unwrap();
    let attribute = child(child(obj, MD, "ChildObjects").unwrap(), MD, "Attribute").unwrap();
    let form =
        std::str::from_utf8(&output[Path::new("Documents/OrdersCopy/Forms/Main.xml")]).unwrap();
    let form_doc = Document::parse(form).unwrap();
    let form = child(form_doc.root_element(), MD, "Form").unwrap();
    let ids = [
        obj.attribute("uuid").unwrap(),
        t.as_str(),
        v.as_str(),
        attribute.attribute("uuid").unwrap(),
        form.attribute("uuid").unwrap(),
    ];
    assert_eq!(ids.into_iter().collect::<BTreeSet<_>>().len(), 5);
    let old = [ROOT_ID, TYPE_ID, VALUE_ID, ATTR_ID, FORM_ID];
    assert!(ids
        .iter()
        .all(|id| Uuid::parse_str(id).is_ok() && !old.contains(id)));
    let expected = String::from_utf8(inputs[Path::new("Documents/Orders.xml")].clone())
        .unwrap()
        .replace(ROOT_ID, ids[0])
        .replace(TYPE_ID, ids[1])
        .replace(VALUE_ID, ids[2])
        .replace(ATTR_ID, ids[3])
        .replacen("<Name>Orders</Name>", "<Name>OrdersCopy</Name>", 1)
        .replace("name='DocumentRef.Orders'", "name='DocumentRef.OrdersCopy'")
        .replace(
            "<DefaultObjectForm>Document.Orders.",
            "<DefaultObjectForm>Document.OrdersCopy.",
        )
        .replace("<r:Field>Document.Orders.", "<r:Field>Document.OrdersCopy.")
        .replace(
            "<v:Type>c:DocumentRef.Orders</v:Type>",
            "<v:Type>c:DocumentRef.OrdersCopy</v:Type>",
        );
    assert_eq!(xml, expected);
    let body =
        String::from_utf8(inputs[Path::new("Documents/Orders/Forms/Main/Ext/Form.xml")].clone())
            .unwrap();
    assert_eq!(
        output[Path::new("Documents/OrdersCopy/Forms/Main/Ext/Form.xml")],
        body.replace(TYPE_ID, &t)
            .replace("c:DocumentRef.Orders", "c:DocumentRef.OrdersCopy")
            .as_bytes()
    );
    for tail in [
        "Ext/ObjectModule.bsl",
        "Templates/Blob/Ext/Template.bin",
        "Templates/Sheet/Ext/Template.xml",
    ] {
        assert_eq!(
            output[&Path::new("Documents/OrdersCopy").join(tail)],
            inputs[&Path::new("Documents/Orders").join(tail)]
        );
    }
}

#[test]
fn typed_fill_value_and_its_document_reference_type_follow_the_same_owner() {
    let mut inputs = files();
    let path = Path::new("Documents/Orders.xml");
    let original = std::str::from_utf8(&inputs[path]).unwrap();
    let attribute = |id: &str, name: &str, owner: &str, value: Option<&str>| {
        let fill = match value {
            Some(value) => format!("<FillValue xsi:type='r:DesignTimeRef'>{value}</FillValue>"),
            None => "<FillValue xsi:type='r:DesignTimeRef'/>".to_string(),
        };
        format!("<Attribute xmlns:xsi='{XSI}' uuid='{id}'><Properties><Name>{name}</Name><Type><v:Type>c:DocumentRef.{owner}</v:Type></Type>{fill}</Properties></Attribute>")
    };
    let fields = [
        attribute(
            "00000000-0000-4000-8000-000000000010",
            "SelfRef",
            "Orders",
            Some("Document.Orders"),
        ),
        attribute(
            "00000000-0000-4000-8000-000000000011",
            "SelfEmpty",
            "Orders",
            Some("Document.Orders.EmptyRef"),
        ),
        attribute(
            "00000000-0000-4000-8000-000000000012",
            "ExternalRef",
            "Incoming",
            Some("Document.Incoming.EmptyRef"),
        ),
        attribute(
            "00000000-0000-4000-8000-000000000013",
            "Unset",
            "Orders",
            None,
        ),
    ]
    .join("");
    let added = original.replace("</ChildObjects>", &format!("{fields}</ChildObjects>"));
    inputs.insert(path.to_path_buf(), added.into_bytes());
    let output = copy_files(
        NodeKind::Document,
        "Orders",
        "OrdersCopy",
        inputs,
        "attempt",
    )
    .unwrap();
    let xml = std::str::from_utf8(&output[Path::new("Documents/OrdersCopy.xml")]).unwrap();
    let doc = Document::parse(xml.trim_start_matches('\u{feff}')).unwrap();
    for (field, owner, value) in [
        ("SelfRef", "OrdersCopy", Some("Document.OrdersCopy")),
        (
            "SelfEmpty",
            "OrdersCopy",
            Some("Document.OrdersCopy.EmptyRef"),
        ),
        (
            "ExternalRef",
            "Incoming",
            Some("Document.Incoming.EmptyRef"),
        ),
        ("Unset", "OrdersCopy", None),
    ] {
        let props = doc
            .descendants()
            .find(|p| {
                p.has_tag_name((MD, "Properties"))
                    && child(*p, MD, "Name").is_ok_and(|n| n.text() == Some(field))
            })
            .unwrap();
        assert_eq!(
            scalar(child(child(props, MD, "Type").unwrap(), V8, "Type").unwrap()).unwrap(),
            format!("c:DocumentRef.{owner}")
        );
        let fill = child(props, MD, "FillValue").unwrap();
        assert_eq!(fill.attribute((XSI, "type")), Some("r:DesignTimeRef"));
        assert_eq!(fill.text(), value);
    }
}

#[test]
fn implicit_standard_attributes_bind_their_namespaces_in_an_aliased_descriptor() {
    let xml = format!("<m:Properties xmlns:m='{MD}' xmlns:xr='urn:unrelated'><m:Name>Orders</m:Name><m:Synonym/></m:Properties>");
    let doc = Document::parse(&xml).unwrap();
    let mut edits = Edits::new();
    materialize_standard_attributes(&xml, doc.root_element(), &mut edits).unwrap();
    let [(range, value)] = edits.as_slice() else {
        panic!("one property must be inserted")
    };
    let mut next = xml.clone();
    next.replace_range(range.clone(), value);
    let updated = Document::parse(&next).unwrap();
    let attrs = child(updated.root_element(), MD, "StandardAttributes").unwrap();
    let fields: Vec<_> = attrs.children().filter(Node::is_element).collect();
    assert_eq!(fields.len(), 5);
    for field in fields {
        assert!(field.has_tag_name((XR, "StandardAttribute")));
        assert_eq!(
            child(field, XR, "FillValue")
                .unwrap()
                .attribute((XSI, "nil")),
            Some("true")
        );
    }
    assert!(next.contains("<m:Synonym/>"));
}

#[test]
fn rewrites_characteristic_fields_and_dynamic_list_main_table_only_in_their_typed_slots() {
    fn characteristics(owner: &str) -> String {
        format!(
            r#"<Characteristics xmlns:xsi="{XSI}" xmlns:xs="http://www.w3.org/2001/XMLSchema"><r:Characteristic>
<r:CharacteristicTypes from="Catalog.Tags"><r:KeyField>Catalog.Tags.StandardAttribute.Ref</r:KeyField><r:TypesFilterField>0</r:TypesFilterField><r:TypesFilterValue xsi:type="xs:string">Document.Orders.TabularSection.Rows</r:TypesFilterValue><r:DataPathField>0</r:DataPathField><r:MultipleValuesUseField>0</r:MultipleValuesUseField></r:CharacteristicTypes>
<r:CharacteristicValues from="Document.{owner}.TabularSection.Rows"><r:ObjectField>Document.{owner}.TabularSection.Rows.StandardAttribute.Ref</r:ObjectField><r:TypeField>Document.{owner}.TabularSection.Rows.Attribute.Kind</r:TypeField><r:ValueField>Document.{owner}.TabularSection.Rows.Attribute.Value</r:ValueField><r:MultipleValuesKeyField>Document.OrdersOther.Attribute.Key</r:MultipleValuesKeyField><r:MultipleValuesOrderField>0</r:MultipleValuesOrderField></r:CharacteristicValues>
</r:Characteristic></Characteristics>"#
        )
    }
    fn form(owner: &str) -> String {
        format!(
            r#"<Form xmlns="{FORM}" xmlns:f="{FORM}" xmlns:xsi="{XSI}" xmlns:v="{V8}" xmlns:cfg="{CFG}" version="{ACTIVE_SERIALIZATION_FORMAT}"><Attributes>
<Attribute name="List" id="1"><Type><v:Type>cfg:DynamicList</v:Type></Type><Settings xsi:type="f:DynamicList"><MainTable>Document.{owner}</MainTable><QueryText><![CDATA[SELECT * FROM Document.Orders]]></QueryText></Settings></Attribute>
<Attribute name="External" id="2"><Type><v:Type>cfg:DynamicList</v:Type></Type><Settings xsi:type="DynamicList"><MainTable>Document.OrdersOther</MainTable></Settings></Attribute>
</Attributes><ChildItems><Button name="This" id="3"><CommandName>Document.{owner}.StandardCommand.OpenList</CommandName></Button><Button name="Other" id="4"><CommandName>Document.OrdersOther.StandardCommand.OpenList</CommandName></Button></ChildItems></Form>"#
        )
    }
    let mut inputs = files();
    let path = Path::new("Documents/Orders.xml");
    let descriptor = std::str::from_utf8(&inputs[path]).unwrap().replacen(
        "<Properties>",
        &format!("<Properties>{}", characteristics("Orders")),
        1,
    );
    inputs.insert(path.into(), descriptor.into_bytes());
    let form_path = Path::new("Documents/Orders/Forms/Main/Ext/Form.xml");
    inputs.insert(form_path.into(), form("Orders").into_bytes());
    let output = copy_files(
        NodeKind::Document,
        "Orders",
        "Copy",
        inputs.clone(),
        "attempt",
    )
    .unwrap();
    let updated = std::str::from_utf8(&output[Path::new("Documents/Copy.xml")]).unwrap();
    assert!(updated.contains(&characteristics("Copy")));
    assert_eq!(
        output[Path::new("Documents/Copy/Forms/Main/Ext/Form.xml")],
        form("Copy").as_bytes()
    );
    inputs.insert(
        form_path.into(),
        form("Orders")
            .replace("f:DynamicList", "f:Other")
            .into_bytes(),
    );
    assert!(
        copy_files(NodeKind::Document, "Orders", "Copy", inputs, "attempt")
            .unwrap_err()
            .contains("ambiguous form DynamicList MainTable")
    );
}

#[test]
fn admits_only_registered_document_resources_and_native_payload_shapes() {
    let mut baseline = files();
    baseline.remove(Path::new(
        "Documents/Orders/Templates/Blob/Ext/Template.bin",
    ));
    let base = Path::new("Documents/Orders");
    let help = crate::help::help_metadata_xml("ru", ACTIVE_SERIALIZATION_FORMAT);
    for (tail, bytes) in [
        ("Ext/ManagerModule.bsl", &b"// Module"[..]),
        ("Ext/Help.xml", help.as_bytes()),
        ("Ext/Help/ru.html", b"<p>Document.Orders</p>"),
        ("Ext/Help/_files/icon.png", &[0xff, 0xfe]),
        ("Forms/Main/Ext/Form/Items/Icon/Picture.png", &[0xff]),
        ("Forms/Main/Ext/Form/Module.bsl", b"// Document.Orders"),
    ] {
        baseline.insert(base.join(tail), bytes.to_vec());
    }
    let copied = copy_files(
        NodeKind::Document,
        "Orders",
        "Copy",
        baseline.clone(),
        "attempt",
    )
    .unwrap();
    for tail in [
        "Ext/Help/ru.html",
        "Ext/Help/_files/icon.png",
        "Forms/Main/Ext/Form/Items/Icon/Picture.png",
        "Ext/ManagerModule.bsl",
    ] {
        assert_eq!(
            copied[&Path::new("Documents/Copy").join(tail)],
            baseline[&base.join(tail)]
        );
    }
    for extra in [
        "notes.local",
        "Ext/ObjectModule.bsl.bak",
        "Forms/Main/notes.local",
        "Templates/Blob/Ext/Template.txt",
        "Commands/Orphan/Ext/CommandModule.bsl",
        "Ext/Help/unknown.html",
    ] {
        let mut inputs = baseline.clone();
        inputs.insert(base.join(extra), b"unregistered bytes".to_vec());
        assert!(
            copy_files(NodeKind::Document, "Orders", "Copy", inputs, "attempt")
                .unwrap_err()
                .contains("unsupported document resource"),
            "{extra}"
        );
    }
}

#[test]
fn ambiguous_or_unclassified_owned_identities_refuse_the_copy() {
    for (from, to, reason) in [
        (ATTR_ID, ROOT_ID, "duplicate owned UUID"),
        (
            "<Attribute uuid=",
            "<FutureMember uuid=",
            "unsupported document child",
        ),
        (
            "<r:GeneratedType",
            "<r:UnknownIdentity/><r:GeneratedType",
            "unsupported element in document InternalInfo",
        ),
    ] {
        let mut inputs = files();
        let descriptor = inputs.get_mut(Path::new("Documents/Orders.xml")).unwrap();
        *descriptor = std::str::from_utf8(descriptor)
            .unwrap()
            .replace(from, to)
            .into_bytes();
        if from == "<Attribute uuid=" {
            *descriptor = std::str::from_utf8(descriptor)
                .unwrap()
                .replace("</Attribute>", "</FutureMember>")
                .into_bytes();
        }
        assert!(
            copy_files(NodeKind::Document, "Orders", "Copy", inputs, "test")
                .unwrap_err()
                .contains(reason)
        );
    }
}

#[test]
fn registrations_and_managed_form_bodies_must_agree_with_the_disk_image() {
    for (file, reason) in [
        (
            "Forms/Main.xml",
            "missing registered document child descriptor",
        ),
        (
            "Templates/Sheet.xml",
            "missing registered document child descriptor",
        ),
        ("Forms/Main/Ext/Form.xml", "missing managed form body"),
        (
            "Templates/Sheet/Ext/Template.xml",
            "missing template primary resource",
        ),
    ] {
        let mut inputs = files();
        inputs.remove(&Path::new("Documents/Orders").join(file));
        assert!(
            copy_files(NodeKind::Document, "Orders", "Copy", inputs, "test")
                .unwrap_err()
                .contains(reason)
        );
    }
    let form = Path::new("Documents/Orders/Forms/Main.xml");
    let mut inputs = files();
    let ordinary = std::str::from_utf8(&inputs[form])
        .unwrap()
        .replace("Managed", "Ordinary");
    inputs.insert(form.to_owned(), ordinary.into_bytes());
    assert!(
        copy_files(NodeKind::Document, "Orders", "Copy", inputs, "test")
            .unwrap_err()
            .contains("ordinary Form.bin")
    );
    for role in ["Form", "Template"] {
        let mut inputs = files();
        let kind = if role == "Form" {
            "<FormType>Managed</FormType>"
        } else {
            "<TemplateType>BinaryData</TemplateType>"
        };
        let extra=metadata(&format!("<{role} uuid='910f2aa1-d206-4052-b8f8-f2b9d05990b7'><Properties><Name>Orphan</Name>{kind}</Properties></{role}>"));
        inputs.insert(
            format!("Documents/Orders/{role}s/Orphan.xml").into(),
            extra.into_bytes(),
        );
        assert!(
            copy_files(NodeKind::Document, "Orders", "Copy", inputs, "test")
                .unwrap_err()
                .contains("unregistered document child descriptor")
        );
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct NativeFacts {
    pub(super) owned_ids: BTreeMap<String, Uuid>,
    types: Vec<String>,
    references: Vec<String>,
    form_ids: Vec<(String, String, String)>,
}

pub(super) fn native_facts(bytes: &[u8]) -> NativeFacts {
    let doc = Document::parse(std::str::from_utf8(bytes).unwrap()).unwrap();
    let mut facts = NativeFacts::default();
    for node in doc.descendants().filter(Node::is_element) {
        if let Some(id) = node.attribute("uuid") {
            let mut names = node
                .ancestors()
                .filter(|n| n.attribute("uuid").is_some())
                .map(|owner| {
                    format!(
                        "{}.{}",
                        owner.tag_name().name(),
                        scalar(property_name(owner).unwrap()).unwrap()
                    )
                })
                .collect::<Vec<_>>();
            names.reverse();
            assert!(facts
                .owned_ids
                .insert(names.join("/"), Uuid::parse_str(id).unwrap())
                .is_none());
        }
        if node.has_tag_name((XR, "GeneratedType")) {
            let name = node.attribute("name").unwrap();
            facts
                .types
                .push(format!("{name}/{}", node.attribute("category").unwrap()));
            for slot in ["TypeId", "ValueId"] {
                let scalar = scalar(child(node, XR, slot).unwrap()).unwrap();
                assert!(facts
                    .owned_ids
                    .insert(format!("{name}/{slot}"), Uuid::parse_str(&scalar).unwrap())
                    .is_none());
            }
        }
        if node.has_tag_name((V8, "Type"))
            || node.has_tag_name((XR, "Field"))
            || node.has_tag_name((MD, "DefaultObjectForm"))
        {
            facts.references.push(format!(
                "{}={}",
                node.tag_name().name(),
                scalar(node).unwrap()
            ));
        }
        if let Some(id) = node.attribute("id") {
            facts.form_ids.push((
                node.tag_name().name().into(),
                node.attribute("name").unwrap_or_default().into(),
                id.into(),
            ));
        }
    }
    facts
}

/// The native Designer copy supplies the expected object identities' roles,
/// generated type names, metadata references and form-local IDs.
#[test]
fn copied_document_matches_the_native_designer_copy() {
    macro_rules! snapshot {
        ($stage:literal,$name:literal,$tail:literal) => {
            include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../tests/fixtures/formats/platform_xml/2.22/document_copy/",
                $stage,
                "/Documents/",
                $name,
                $tail
            ))
            .as_slice()
        };
    }
    macro_rules! pair {
        ($tail:literal) => {
            (
                $tail,
                snapshot!("src", "Orders", $tail),
                snapshot!("native_copy", "OrdersCopy", $tail),
            )
        };
    }
    let xmls = [
        pair!(".xml"),
        pair!("/Forms/AddressProbeDocumentForm.xml"),
        pair!("/Forms/AddressProbeDocumentForm/Ext/Form.xml"),
        pair!("/Templates/Blob.xml"),
    ];
    let inputs = xmls
        .iter()
        .map(|(tail, src, _)| {
            (
                PathBuf::from(format!("Documents/Orders{tail}")),
                src.to_vec(),
            )
        })
        .collect();
    let output = copy_files(
        NodeKind::Document,
        "Orders",
        "OrdersCopy",
        inputs,
        "independent native comparison",
    )
    .unwrap();
    let mut source_ids = BTreeSet::new();
    let mut new_ids = BTreeSet::new();
    let mut native_ids = BTreeSet::new();
    for (tail, before, after) in xmls {
        let bytes = &output[&PathBuf::from(format!("Documents/OrdersCopy{tail}"))];
        if tail == ".xml" {
            // Compare every element, value, attribute, and the placement with the native dump.
            let properties = |bytes: &[u8]| {
                let text = std::str::from_utf8(bytes).unwrap();
                let doc = Document::parse(text).unwrap();
                let object = child(doc.root_element(), MD, "Document").unwrap();
                let properties = child(object, MD, "Properties").unwrap();
                let attributes = child(properties, MD, "StandardAttributes").unwrap();
                let previous = attributes
                    .prev_siblings()
                    .skip(1)
                    .find(Node::is_element)
                    .unwrap();
                let following = attributes
                    .next_siblings()
                    .skip(1)
                    .find(Node::is_element)
                    .unwrap();
                (
                    previous.tag_name().name().to_string(),
                    text[attributes.range()].replace("\r\n", "\n"),
                    following.tag_name().name().to_string(),
                )
            };
            assert_eq!(properties(bytes), properties(after));
            let text = std::str::from_utf8(bytes).unwrap();
            let doc = Document::parse(text).unwrap();
            let object = child(doc.root_element(), MD, "Document").unwrap();
            let synonym = child(child(object, MD, "Properties").unwrap(), MD, "Synonym").unwrap();
            assert_eq!(&text[synonym.range()], "<Synonym/>");
        }
        let copy = native_facts(bytes);
        let expected = native_facts(after);
        assert_eq!(copy.types, expected.types, "{tail}");
        assert_eq!(copy.references, expected.references, "{tail}");
        assert_eq!(copy.form_ids, expected.form_ids, "{tail}");
        assert!(
            copy.owned_ids.keys().eq(expected.owned_ids.keys()),
            "{tail}"
        );
        for id in copy.owned_ids.into_values() {
            assert!(new_ids.insert(id), "{tail}");
        }
        native_ids.extend(expected.owned_ids.into_values());
        source_ids.extend(native_facts(before).owned_ids.into_values());
    }
    assert_eq!(source_ids.len(), new_ids.len());
    assert!(!new_ids.is_empty());
    assert!(source_ids.is_disjoint(&new_ids));
    assert!(native_ids.is_disjoint(&new_ids));
}
