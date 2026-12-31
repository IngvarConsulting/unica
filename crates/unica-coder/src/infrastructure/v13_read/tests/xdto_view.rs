use super::*;

#[test]
fn xdto_anonymous_property_view_returns_recursive_addresses_and_bounds() {
    let fixture = RealReaderFixture::new();
    let package = fixture
        .source
        .join("XDTOPackages/EnterpriseData_1_17_3/Ext/Package.bin");
    let original = fs::read_to_string(&package).unwrap();
    let xml = original.replace(
        "</package>",
        r#"<objectType name="NestedExample">
        <property name="Rows" lowerBound="0" upperBound="-1">
            <typeDef xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" xsi:type="ObjectType">
                <property name="Basis" type="xs:string" lowerBound="0" upperBound="1"/>
                <property name="Nested"><typeDef xsi:type="ObjectType">
                    <property name="Recipient" type="xs:decimal" lowerBound="0"/>
                    <property name="Dotted.Name" type="xs:string"/>
                </typeDef></property>
            </typeDef>
        </property>
    </objectType></package>"#,
    );
    fs::write(&package, &xml).unwrap();
    let service = fixture.view_service();
    let root = "main:XDTOPackage.EnterpriseData_1_17_3.Type.NestedExample.Property.Rows";
    let read = |at: &str| {
        let result = service.view(ViewRequest::new(at).unwrap());
        assert!(result.ok, "{at}: the call failed");
        result.data.unwrap()
    };
    let rows = read(root);
    assert_eq!(rows["props"]["anonymousType"], "ObjectType");
    let bounds = rows["props"]["bounds"].clone();
    assert_eq!(bounds["lower"], "0");
    assert_eq!(bounds["upper"], "-1");
    let children = read(rows["branches"][0]["at"].as_str().unwrap());
    assert_eq!(children["items"].as_array().unwrap().len(), 2);
    let nested = read(children["items"][1]["at"].as_str().unwrap());
    assert_eq!(nested["props"]["anonymousType"], "ObjectType");
    let grandchildren = read(nested["branches"][0]["at"].as_str().unwrap());
    let recipient = read(grandchildren["items"][0]["at"].as_str().unwrap());
    let type_info = recipient["props"]["type"].clone();
    assert_eq!(type_info["local"], "decimal");
    let dotted_at = format!("{root}.Property.Nested.Property.Dotted\\.Name");
    assert_eq!(grandchildren["items"][1]["at"], dotted_at);
    let dotted = read(&dotted_at);
    assert_eq!(dotted["props"], grandchildren["items"][1]["props"]);
    let type_info = dotted["props"]["type"].clone();
    assert_eq!(type_info["local"], "string");
    assert!(dotted
        .get("limits")
        .is_none_or(|limits| limits.as_array().unwrap().is_empty()));
    assert_eq!(fs::read_to_string(&package).unwrap(), xml);
}

#[test]
fn xdto_object_view_follows_local_base_to_inherited_property_without_flattening() {
    let fixture = RealReaderFixture::new();
    let package = fixture
        .source
        .join("XDTOPackages/EnterpriseData_1_17_3/Ext/Package.bin");
    let original = fs::read_to_string(&package).unwrap();
    let xml = original.replace(
        "</package>",
        r#"<objectType name="Основа"><property name="Код" type="xs:string"/></objectType>
<objectType xmlns:tns="http://v8.1c.ru/edi/edi_stnd/EnterpriseData/1.17.3" name="Наследник" base="tns:Основа"/>
<objectType xmlns:tns="http://v8.1c.ru/edi/edi_stnd/EnterpriseData/1.17.3" name="НетОсновы" base="tns:НеСуществует"/>
</package>"#,
    );
    fs::write(&package, &xml).unwrap();
    let service = fixture.view_service();
    let result = service
        .view(ViewRequest::new("main:XDTOPackage.EnterpriseData_1_17_3.Type.Наследник").unwrap());
    assert!(result.ok, "the call failed");
    let data = result.data.unwrap();
    let base = data["props"]["baseAt"]
        .as_str()
        .expect("local base must be navigable");
    assert_eq!(base, "main:XDTOPackage.EnterpriseData_1_17_3.Type.Основа");
    let qname = data["props"]["base"].clone();
    assert_eq!(qname["local"], "Основа");
    let inherited = service.view(ViewRequest::new(&format!("{base}.Property.Код")).unwrap());
    assert!(inherited.ok, "the call failed");
    let props = inherited.data.unwrap();
    let type_info = props["props"]["type"].clone();
    assert_eq!(type_info["local"], "string");
    let missing = service
        .view(ViewRequest::new("main:XDTOPackage.EnterpriseData_1_17_3.Type.НетОсновы").unwrap());
    assert!(missing.ok, "the call failed");
    assert!(missing.data.unwrap()["props"].get("baseAt").is_none());
    assert_eq!(fs::read_to_string(package).unwrap(), xml);
}

#[test]
fn xdto_object_view_follows_dotted_local_base_address() {
    let fixture = RealReaderFixture::new();
    let package = fixture
        .source
        .join("XDTOPackages/EnterpriseData_1_17_3/Ext/Package.bin");
    let original = fs::read_to_string(&package).unwrap();
    let xml = original.replace(
        "</package>",
        r#"<objectType name="Base.WithDot"><property name="Код" type="xs:string"/></objectType>
<objectType xmlns:tns="http://v8.1c.ru/edi/edi_stnd/EnterpriseData/1.17.3" name="Наследник" base="tns:Base.WithDot"/>
<objectType xmlns:tns="http://v8.1c.ru/edi/edi_stnd/EnterpriseData/1.17.3" name="НетОсновы" base="tns:НеСуществует"/>
</package>"#,
    );
    fs::write(&package, &xml).unwrap();
    let service = fixture.view_service();
    let result = service
        .view(ViewRequest::new("main:XDTOPackage.EnterpriseData_1_17_3.Type.Наследник").unwrap());
    assert!(result.ok, "the call failed");
    let data = result.data.unwrap();
    let base = data["props"]["baseAt"]
        .as_str()
        .expect("local base must be navigable");
    assert_eq!(
        base,
        "main:XDTOPackage.EnterpriseData_1_17_3.Type.Base\\.WithDot"
    );
    let qname = data["props"]["base"].clone();
    assert_eq!(qname["local"], "Base.WithDot");
    let inherited = service.view(ViewRequest::new(&format!("{base}.Property.Код")).unwrap());
    assert!(inherited.ok, "the call failed");
    let props = inherited.data.unwrap();
    let type_info = props["props"]["type"].clone();
    assert_eq!(type_info["local"], "string");
    let missing = service
        .view(ViewRequest::new("main:XDTOPackage.EnterpriseData_1_17_3.Type.НетОсновы").unwrap());
    assert!(missing.ok, "the call failed");
    assert!(missing.data.unwrap()["props"].get("baseAt").is_none());
    assert_eq!(fs::read_to_string(package).unwrap(), xml);
}

#[test]
fn xdto_property_view_preserves_type_identity_and_explicit_and_effective_bounds() {
    let fixture = RealReaderFixture::new();
    let package = fixture
        .source
        .join("XDTOPackages/EnterpriseData_1_17_3/Ext/Package.bin");
    let original = fs::read_to_string(&package).unwrap();
    let xml = original.replace(
        "</package>",
        r#"<objectType name="ClusterAdministrationInfo">
  <property name="ClusterPort" type="xs:decimal"/>
  <property name="WorkServerUserName" type="xs:string" lowerBound="0" nillable="true"/>
  <property name="Ports" type="xs:decimal" lowerBound="1" upperBound="-1"/>
</objectType></package>"#,
    );
    fs::write(&package, &xml).unwrap();
    let service = fixture.view_service();
    for (name, local, lower, upper, lower_explicit, upper_explicit, unbounded) in [
        ("ClusterPort", "decimal", "1", "1", false, false, false),
        ("WorkServerUserName", "string", "0", "1", true, false, false),
        ("Ports", "decimal", "1", "-1", true, true, true),
    ] {
        let at = format!(
            "main:XDTOPackage.EnterpriseData_1_17_3.Type.ClusterAdministrationInfo.Property.{name}"
        );
        let result = service.view(ViewRequest::new(&at).unwrap());
        assert!(result.ok, "the call failed");
        let data = result.data.unwrap();
        let props = &data["props"];
        let type_info = props["type"].clone();
        assert!(
            type_info.is_object(),
            "property type arrives as nested JSON"
        );
        assert_eq!(type_info["namespace"], "http://www.w3.org/2001/XMLSchema");
        assert_eq!(type_info["local"], local);
        assert_eq!(type_info["raw"], format!("xs:{local}"));
        let bounds = props["bounds"].clone();
        assert!(bounds.is_object(), "property bounds arrive as nested JSON");
        assert_eq!(
            bounds,
            json!({
                "lower": lower, "upper": upper,
                "lowerExplicit": lower_explicit, "upperExplicit": upper_explicit,
                "unbounded": unbounded
            })
        );
        assert!(props.get("location").is_none());
    }
    assert_eq!(fs::read_to_string(package).unwrap(), xml);
}

#[test]
fn xdto_property_view_names_facts_that_exceed_the_compact_limit() {
    let fixture = RealReaderFixture::new();
    let package = fixture
        .source
        .join("XDTOPackages/EnterpriseData_1_17_3/Ext/Package.bin");
    let original = fs::read_to_string(&package).unwrap();
    let xml = original.replace(
        "upperBound=\"3\"",
        &format!("upperBound=\"{}\"", "9".repeat(2100)),
    );
    fs::write(&package, &xml).unwrap();
    let result = fixture.view_service().view(ViewRequest::new(
        "main:XDTOPackage.EnterpriseData_1_17_3.Type.Документ_ЗаказКлиента.Property.Идентификаторы"
    ).unwrap());
    assert!(result.ok, "the call failed");
    let data = result.data.unwrap();
    assert!(data["props"]["type"].is_object());
    assert!(data["props"].get("bounds").is_none());
    assert!(
        data["limits"].as_array().unwrap().iter().any(|limit| limit
            .as_str()
            .is_some_and(|text| text.contains("bounds") && text.contains("2048"))),
        "unexpected answer"
    );
    assert_eq!(fs::read_to_string(package).unwrap(), xml);
}

#[test]
fn xdto_check_preserves_complete_native_findings_and_distinguishes_profile_limits() {
    let fixture = RealReaderFixture::new();
    install_xdto_check_fixture(&fixture);
    for (name, count, error_count) in [
        ("Control", 0, 0),
        ("Unsupported", 7, 0),
        ("Paged", 55, 0),
        ("Mixed", 56, 1),
    ] {
        let at = QualifiedAddress::parse(&format!("main:XDTOPackage.{name}")).unwrap();
        let path = fixture
            .source
            .join(format!("XDTOPackages/{name}/Ext/Package.bin"));
        let before = fs::read(&path).unwrap();
        let authority = fixture.read_authority();
        let target = MetadataAddress::parse_logical(&format!("XDTOPackage.{name}")).unwrap();
        let native = authority.read.xdto_payload(&target, None).unwrap();
        let (_, outcome) = authority.check_xdto(&at).unwrap();
        let checked = crate::application::v13::check::normalize_native_outcome(
            &at,
            "XDTOPackage",
            crate::application::v13::check::CheckValidator::Xdto,
            outcome.unwrap(),
        )
        .unwrap();
        let findings = native["findings"].as_array().unwrap();
        assert_eq!(findings.len(), count, "{name}");
        assert_eq!(checked.diagnostics().len(), count, "{name}");
        assert_eq!(checked.ok(), error_count == 0, "{name}");
        assert_eq!(
            checked
                .diagnostics()
                .iter()
                .filter(|d| d.severity() == "error")
                .count(),
            error_count,
            "{name}"
        );
        for (finding, diagnostic) in findings.iter().zip(checked.diagnostics()) {
            assert_eq!(
                finding["severity"], "error",
                "native/writer classification must remain unchanged"
            );
            assert_eq!(diagnostic.code(), finding["code"].as_str().unwrap());
            let offset = finding["location"]["bodyByteRange"]["start"]
                .as_u64()
                .unwrap();
            assert!(
                diagnostic
                    .message()
                    .contains(&format!("byte offset {offset} (0-based, BOM excluded)")),
                "{diagnostic:?}"
            );
            assert!(
                diagnostic
                    .message()
                    .contains(finding["message"].as_str().unwrap()),
                "{diagnostic:?}"
            );
            if diagnostic.code() == "unsupported_node" {
                assert_eq!(diagnostic.severity(), "warning");
                assert!(diagnostic.message().contains("Unica profile limitation"));
            }
        }
        assert_eq!(fs::read(path).unwrap(), before);
    }
}

#[test]
fn xdto_check_rejects_unreadable_sources_and_keeps_inherited_packages_opaque() {
    let fixture = RealReaderFixture::new();
    install_xdto_check_fixture(&fixture);
    let at = QualifiedAddress::parse("main:XDTOPackage.Control").unwrap();
    let path = fixture.source.join("XDTOPackages/Control/Ext/Package.bin");
    let body = fs::read(&path).unwrap();
    for invalid in [
        b"not XML".as_slice(),
        b"\xff",
        b"\xef\xbb\xbf\xef\xbb\xbf<package/>",
    ] {
        fs::write(&path, invalid).unwrap();
        let result = fixture.read_authority().check_xdto(&at);
        assert!(
            result.is_err(),
            "parse failures are not unsupported-node warnings"
        );
    }
    fs::write(&path, &body).unwrap();
    let descriptor = fixture.source.join("XDTOPackages/Control.xml");
    let original = fs::read_to_string(&descriptor).unwrap();
    for invalid in [
        original.replace("urn:sample", "urn:other"),
        original.replace("<Name>Control</Name>", "<Name>Other</Name>"),
        original.replace("http://v8.1c.ru/8.3/MDClasses", "urn:foreign"),
    ] {
        fs::write(&descriptor, invalid).unwrap();
        assert!(fixture.read_authority().check_xdto(&at).is_err());
    }
    fs::write(&descriptor, &original).unwrap();
    let config = fixture.source.join("Configuration.xml");
    let original_config = fs::read_to_string(&config).unwrap();
    fs::write(
        &config,
        original_config.replace("<XDTOPackage>Control</XDTOPackage>", ""),
    )
    .unwrap();
    assert_eq!(
        fixture.read_authority().check_xdto(&at).unwrap_err().code(),
        RefusalCode::NotFound
    );
    fs::write(&config, original_config).unwrap();
    fs::write(&descriptor,original.replace("</Properties>","<ExtendedConfigurationObject>99999999-9999-4999-8999-999999999999</ExtendedConfigurationObject></Properties>")).unwrap();
    fs::remove_file(&path).unwrap();
    assert!(fixture
        .extension_read_authority()
        .check_xdto(&at)
        .unwrap()
        .1
        .is_none());
    fixture.cancellation.cancel();
    assert_eq!(
        fixture.read_authority().check_xdto(&at).unwrap_err().code(),
        RefusalCode::Cancelled
    );
}

#[test]
fn xdto_check_refuses_linked_descriptor_and_package_resources() {
    use crate::composition::testing::{create_file_link_fixture_for_test, FileLinkFixtureOutcome};
    for relative in [
        "XDTOPackages/Control.xml",
        "XDTOPackages/Control/Ext/Package.bin",
    ] {
        let fixture = RealReaderFixture::new();
        install_xdto_check_fixture(&fixture);
        let path = fixture.source.join(relative);
        let bytes = fs::read(&path).unwrap();
        let foreign = fixture.root.path().join("foreign.xml");
        fs::write(&foreign, bytes).unwrap();
        fs::remove_file(&path).unwrap();
        let outcome = create_file_link_fixture_for_test(&foreign, &path).unwrap();
        if outcome != FileLinkFixtureOutcome::Created {
            unica_process::test_support::skip_without_host_capability(
                unica_process::test_support::HostCapability::Symlink,
                "creating a file link needs the symlink privilege",
            );
            return;
        }
        let at = QualifiedAddress::parse("main:XDTOPackage.Control").unwrap();
        assert_eq!(
            fixture.read_authority().check_xdto(&at).unwrap_err().code(),
            RefusalCode::ProviderUnavailable,
            "{relative}"
        );
    }
}

#[test]
fn xdto_restricted_value_view_returns_named_and_anonymous_facets() {
    let fixture = RealReaderFixture::new();
    let package = fixture
        .source
        .join("XDTOPackages/EnterpriseData_1_17_3/Ext/Package.bin");
    let original = fs::read_to_string(&package).unwrap();
    let document = roxmltree::Document::parse(original.trim_start_matches('\u{feff}')).unwrap();
    let namespace = document
        .root_element()
        .attribute("targetNamespace")
        .unwrap();
    let source =
        include_str!("../../../../../../tests/fixtures/xdto/restricted-values/Package.bin")
            .replace("urn:unica:anonymous", namespace);
    fs::write(&package, source.as_bytes()).unwrap();
    let service = fixture.view_service();
    for (suffix, facets, anonymous, base) in [
        ("Type.КодПримера", json!({"maxLength":10}), false, "string"),
        (
            "Type.СуммаПримера",
            json!({"totalDigits":5,"fractionDigits":2,"minInclusive":"0","maxInclusive":"999.99"}),
            false,
            "decimal",
        ),
        (
            "Type.Пример.Property.АнонимныйКод",
            json!({"maxLength":10}),
            true,
            "string",
        ),
    ] {
        let result = service.view(
            ViewRequest::new(&format!("main:XDTOPackage.EnterpriseData_1_17_3.{suffix}")).unwrap(),
        );
        assert!(result.ok, "the call failed");
        let data = result.data.unwrap();
        let props = &data["props"];
        assert_eq!(props["facets"], facets);
        let actual_base = &props["base"];
        assert!(actual_base.is_object(), "base arrives as nested JSON");
        assert_eq!(actual_base["local"], base);
        assert_eq!(actual_base["namespace"], "http://www.w3.org/2001/XMLSchema");
        if anonymous {
            assert_eq!(props["anonymousType"], "ValueType");
        }
    }
    assert_eq!(fs::read(&package).unwrap(), source.as_bytes());
}

#[test]
fn xdto_restricted_value_view_reports_oversized_facets() {
    let fixture = RealReaderFixture::new();
    let package = fixture
        .source
        .join("XDTOPackages/EnterpriseData_1_17_3/Ext/Package.bin");
    let original = fs::read_to_string(&package).unwrap();
    let document = roxmltree::Document::parse(original.trim_start_matches('\u{feff}')).unwrap();
    let namespace = document
        .root_element()
        .attribute("targetNamespace")
        .unwrap();
    let source =
        include_str!("../../../../../../tests/fixtures/xdto/restricted-values/Package.bin")
            .replace("urn:unica:anonymous", namespace)
            .replace("999.99", &"9".repeat(3000))
            .replace(
                "base=\"xs:string\" maxLength=\"10\"",
                &format!("base=\"xs:decimal\" maxInclusive=\"{}\"", "9".repeat(3000)),
            );
    fs::write(&package, source.as_bytes()).unwrap();
    let service = fixture.view_service();
    for suffix in ["Type.СуммаПримера", "Type.Пример.Property.АнонимныйКод"]
    {
        let result = service.view(
            ViewRequest::new(&format!("main:XDTOPackage.EnterpriseData_1_17_3.{suffix}")).unwrap(),
        );
        assert!(result.ok, "the call failed");
        let data = result.data.unwrap();
        assert!(data["props"].get("facets").is_none());
        assert!(data["limits"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v.as_str().is_some_and(|s| s.contains("facets"))));
    }
    assert_eq!(fs::read(&package).unwrap(), source.as_bytes());
}

const CONTRACT: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tests/fixtures/acceptance/workspace-xdto-definition/src/XDTOPackages/Contracts/Ext/Package.bin"
));
const ROOT: &str = "main:XDTOPackage.EnterpriseData_1_17_3";

fn install_contract(fixture: &RealReaderFixture, xml: &str) -> PathBuf {
    let path = fixture
        .source
        .join("XDTOPackages/EnterpriseData_1_17_3/Ext/Package.bin");
    fs::write(
        &path,
        xml.replace(
            "urn:sample",
            "http://v8.1c.ru/edi/edi_stnd/EnterpriseData/1.17.3",
        ),
    )
    .unwrap();
    path
}

fn reference_name(node: roxmltree::Node<'_, '_>, raw: &str) -> serde_json::Value {
    let (prefix, local) = raw
        .split_once(':')
        .map_or((None, raw), |(p, l)| (Some(p), l));
    let mut name =
        json!({"raw":raw,"local":local,"namespace":node.lookup_namespace_uri(prefix).unwrap()});
    if let Some(prefix) = prefix {
        name["prefix"] = json!(prefix);
    }
    name
}

// Восстанавливаем XML-дерево из ссылок parentOrder и сверяем каждый уровень
// отдельно от того, как читатель формирует и делит последовательность строк.
fn verify_declaration(node: roxmltree::Node<'_, '_>, rows: &[serde_json::Value], next: &mut usize) {
    let order = *next + 1;
    let declaration = &rows[*next];
    *next += 1;
    assert_eq!(declaration["kind"], node.tag_name().name());
    for key in ["name", "variety"] {
        assert_eq!(declaration[key].as_str(), node.attribute(key));
    }
    for key in ["base", "itemType"] {
        assert_eq!(
            declaration.get(key).cloned(),
            node.attribute(key).map(|name| reference_name(node, name))
        );
    }

    for attr in node.attributes() {
        match attr.name() {
            "name" | "variety" | "base" | "itemType" | "type" => (),
            "memberTypes" => {
                for member in attr.value().split_whitespace() {
                    let item = &rows[*next];
                    *next += 1;
                    assert_eq!(item["parentOrder"], order);
                    assert_eq!(item["kind"], "memberType");
                    assert_eq!(item["qname"], reference_name(node, member));
                }
            }
            key => {
                let item = &rows[*next];
                *next += 1;
                assert_eq!(item["parentOrder"], order);
                assert_eq!(item["kind"], key);
                assert_eq!(item["value"], attr.value());
            }
        }
    }

    for child in node.children().filter(roxmltree::Node::is_element) {
        let item = &rows[*next];
        assert_eq!(item["parentOrder"], order);
        if child.tag_name().name() == "typeDef" {
            verify_declaration(child, rows, next);
        } else {
            *next += 1;
            assert_eq!(item["kind"], child.tag_name().name());
            assert_eq!(
                item["value"],
                child.attribute("value").or(child.text()).unwrap()
            );
        }
    }
}

#[test]
fn xdto_definition_matches_xml_across_owners_scopes_and_pages() {
    let fixture = RealReaderFixture::new();
    let xml = CONTRACT.replace("</package>", r#"
       <valueType name="Date" base="xs:date" minInclusive="2026-01-02Z"/>
       <property name="Version"><typeDef xsi:type="ValueType" base="xs:string" minLength="1" maxLength="100"/></property>
       <property name="List"><typeDef xsi:type="ValueType" variety="List" itemType="xs:string"/></property>
       <property name="Union"><typeDef xsi:type="ValueType" variety="Union" memberTypes="xs:date xs:boolean"/></property>
       </package>"#);
    let path = install_contract(&fixture, &xml);
    let bytes = fs::read(&path).unwrap();
    let doc = roxmltree::Document::parse(std::str::from_utf8(&bytes).unwrap()).unwrap();
    let service = fixture.view_service();
    let mut owners = 0;
    for root in doc.descendants().filter(|n| {
        n.is_element()
            && (n.tag_name().name() == "valueType"
                || n.attribute(("http://www.w3.org/2001/XMLSchema-instance", "type"))
                    .is_some_and(|t| t.ends_with("ValueType")))
    }) {
        let mut at = ROOT.to_owned();
        for part in root.ancestors().collect::<Vec<_>>().into_iter().rev() {
            if let Some(name) = part.attribute("name") {
                at.push_str(if part.tag_name().name() == "property" {
                    ".Property."
                } else {
                    ".Type."
                });
                at.push_str(&name.replace('.', r"\."));
            }
        }
        let owner = service.view(ViewRequest::new(&at).unwrap());
        assert!(owner.ok, "{at}: {owner:?}");
        let data = owner.data.unwrap();
        assert!(data["props"].get("definition").is_none());
        assert!(data["props"].to_string().len() <= 2048);
        let branch = &data["branches"][0];
        assert_eq!(branch["at"], format!("{at}.Definition"), "{data}");

        let mut rows = Vec::new();
        let mut cursor = None;
        loop {
            let mut request = ViewRequest::new(branch["at"].as_str().unwrap())
                .unwrap()
                .with_limit(1)
                .unwrap();
            if let Some(value) = cursor.take() {
                request = request.with_cursor(value);
            }
            let result = service.view(request);
            assert!(result.ok, "{result:?}");
            let page = result.data.unwrap();
            let items = page["items"].as_array().unwrap();
            assert_eq!(items.len(), 1);
            rows.extend_from_slice(items);
            cursor = result.cursor;
            if cursor.is_none() {
                break;
            }
        }

        assert_eq!(rows.len(), branch["count"].as_u64().unwrap() as usize);
        assert!(rows[0].get("parentOrder").is_none());
        for (index, row) in rows.iter().enumerate() {
            assert_eq!(row["sourceOrder"], index + 1);
            assert!(
                row.get("problem").is_none() && row.get("at").is_none(),
                "{row}"
            );
        }
        let mut next = 0;
        verify_declaration(root, &rows, &mut next);
        assert_eq!(next, rows.len());
        owners += 1;
    }
    assert_eq!(owners, 11);
    assert_eq!(fs::read(path).unwrap(), bytes);
}

#[test]
fn xdto_definition_preserves_damaged_and_independent_facts() {
    let fixture = RealReaderFixture::new();
    let xml = CONTRACT.replace("</package>", r#"
       <valueType name="Broken" variety="List" memberTypes="bad:Name xs:string" minLength="" maxLength="-2" length="0"/>
       <valueType name="Number" base="xs:decimal" minInclusive="1e3" maxInclusive=".020"/>
       <x:valueType name="Default" xmlns="urn:default" base="Code" variety="Unknown"/>
       </package>"#);
    install_contract(&fixture, &xml);
    let service = fixture.view_service();
    let rows = |name: &str| {
        let result =
            service.view(ViewRequest::new(&format!("{ROOT}.Type.{name}.Definition")).unwrap());
        assert!(result.ok, "{result:?}");
        result.data.unwrap()["items"].clone()
    };
    let broken = rows("Broken");
    assert_eq!(broken[1]["qname"]["raw"], "bad:Name");
    assert!(broken[1]["qname"].get("namespace").is_none());
    assert_eq!(broken[2]["qname"]["local"], "string");
    for (index, expected) in ["", "-2", "0"].iter().enumerate() {
        assert_eq!(broken[index + 3]["value"], *expected);
    }
    for (index, problem) in [true, true, false, true, true, false].iter().enumerate() {
        assert_eq!(broken[index].get("problem").is_some(), *problem, "{broken}");
    }
    let number = rows("Number");
    assert_eq!(number[1]["value"], "1e3");
    assert!(number[1]["problem"].is_string());
    assert_eq!(number[2]["value"], ".020");
    assert!(number[2].get("problem").is_none());
    let default = rows("Default");
    assert_eq!(default[0]["base"]["namespace"], "urn:default");
    assert!(default[0]["problem"].is_string());
    assert_eq!(default.as_array().unwrap().len(), 1);
}

#[test]
fn xdto_definition_distinguishes_empty_literals_from_unsupported_attributes() {
    let fixture = RealReaderFixture::new();
    let xml = CONTRACT.replace(
        "</package>",
        r#"
       <valueType name="Literals" base="xs:string">
         <enumeration value=""/>
         <enumeration p:value="abc"/>
         <pattern val="0|1"/>
         <pattern value="kept" p:extra="unsupported"/>
         <enumeration value="last"/>
       </valueType>
       </package>"#,
    );
    install_contract(&fixture, &xml);
    let response = fixture
        .view_service()
        .view(ViewRequest::new(&format!("{ROOT}.Type.Literals.Definition")).unwrap());
    assert!(response.ok, "{response:?}");

    let data = response.data.unwrap();
    let rows = data["items"].as_array().unwrap();
    assert_eq!(rows.len(), 6);
    assert_eq!(rows[1]["value"], "");
    assert!(rows[1].get("problem").is_none());
    for row in &rows[2..=4] {
        assert!(row["problem"].is_string(), "{row}");
    }
    assert_eq!(rows[4]["value"], "kept");
    assert_eq!(rows[5]["value"], "last");
    assert!(rows[5].get("problem").is_none());
}

#[test]
fn xdto_definition_is_terminal_and_requires_one_value_owner() {
    let fixture = RealReaderFixture::new();
    let xml = CONTRACT.replace("</package>", r#"
       <property name="Foreign"><typeDef xsi:type="p:ValueType" base="xs:string"/></property>
       <property name="Twice"><typeDef xsi:type="ValueType"/><typeDef xsi:type="ValueType"/></property>
       <property name="Duplicate"><typeDef xsi:type="ValueType" base="xs:boolean"/></property>
       <property name="Duplicate"><typeDef xsi:type="ValueType" base="xs:string"/></property>
       </package>"#);
    install_contract(&fixture, &xml);
    let service = fixture.view_service();
    for suffix in [
        "Definition",
        "Namespace.Definition",
        "Type.Definition",
        "Property.Definition",
        "Type.ContentType.Definition.more",
        "Type.ContentType.Definition.Property",
        "Type.Envelope.Definition",
        "Type.Envelope.Property.Payload.Definition",
        "Type.Envelope.Property.Payload.Property.Reference.Definition",
        "Property.Foreign.Definition",
        "Property.Twice.Definition",
        "Property.Duplicate.Definition",
    ] {
        if let Ok(request) = ViewRequest::new(&format!("{ROOT}.{suffix}")) {
            let result = service.view(request);
            assert!(!result.ok, "{suffix}: {result:?}");
        }
    }
}

#[test]
fn xdto_definition_replays_whole_oversize_row_and_binds_cursor() {
    let fixture = RealReaderFixture::new();
    let pattern = "Ж".repeat(36_000);
    let xml = CONTRACT.replace(
        r#"<enumeration value=""/>"#,
        &format!(r#"<pattern value="{pattern}"/>"#),
    );
    let path = install_contract(&fixture, &xml);
    let service = fixture.view_service();
    let request = |name: &str, limit| {
        ViewRequest::new(&format!("{ROOT}.Type.{name}.Definition"))
            .unwrap()
            .with_limit(limit)
            .unwrap()
    };
    let first = service.view(request("ContentType", 4));
    assert!(first.ok, "{first:?}");
    let cursor = first.cursor.unwrap();
    assert!(
        !service
            .view(request("languageType", 4).with_cursor(cursor.clone()))
            .ok
    );
    assert!(
        !service
            .view(request("ContentType", 3).with_cursor(cursor.clone()))
            .ok
    );

    fs::write(path, CONTRACT).unwrap();
    let second = request("ContentType", 4).with_cursor(cursor);
    let page = service.view(second.clone());
    let replay = service.view(second);
    assert!(page.ok, "{page:?}");
    assert_eq!(page.data, replay.data);
    assert_eq!(page.cursor, replay.cursor);
    let data = page.data.unwrap();
    assert_eq!(data["items"].as_array().unwrap().len(), 1);
    assert_eq!(data["items"][0]["value"], pattern);
    let end = service.view(request("ContentType", 4).with_cursor(page.cursor.unwrap()));
    assert_eq!(end.data.unwrap()["items"][1]["sourceOrder"], 4);
    assert!(end.cursor.is_none());
}
