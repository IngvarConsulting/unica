use super::*;

const MD: &str = "http://v8.1c.ru/8.3/MDClasses";

/// The descriptor with every MDClasses element under `md:` and no default
/// namespace; other namespaces keep their prefixes.
fn prefixed(source: &str) -> String {
    prefixed_as(source, "md")
}

fn prefixed_as(source: &str, prefix: &str) -> String {
    let body = source.trim_start_matches('\u{feff}');
    let offset = source.len() - body.len();
    let Ok(doc) = roxmltree::Document::parse(body) else {
        return source.to_string();
    };
    if doc.root_element().lookup_namespace_uri(None) != Some(MD) {
        return source.to_string();
    }
    let mut inserts = Vec::new();
    for node in doc
        .descendants()
        .filter(|node| node.is_element() && node.tag_name().namespace() == Some(MD))
    {
        let range = node.range();
        inserts.push(offset + range.start + 1);
        if let Some(close) = body[range.clone()].rfind("</") {
            inserts.push(offset + range.start + close + 2);
        }
    }
    inserts.sort_unstable_by(|a, b| b.cmp(a));
    let mut text = source.to_string();
    for at in inserts {
        text.insert_str(at, &format!("{prefix}:"));
    }
    text.replacen(
        &format!("xmlns=\"{MD}\""),
        &format!("xmlns:{prefix}=\"{MD}\""),
        1,
    )
}

fn unprefixed(source: &str) -> String {
    source.replace("<md:", "<").replace("</md:", "</").replacen(
        &format!("xmlns:md=\"{MD}\""),
        &format!("xmlns=\"{MD}\""),
        1,
    )
}

/// New elements get fresh UUIDs in each run; UUIDs of the original tree are
/// compared as they are.
fn masked_uuids(source: &str, known: &BTreeSet<String>) -> String {
    let bytes = source.as_bytes();
    let is_hex = |byte: &u8| byte.is_ascii_hexdigit();
    let mut text = String::with_capacity(source.len());
    let mut at = 0;
    while at < source.len() {
        let candidate = &bytes[at..(at + 36).min(bytes.len())];
        let uuid = candidate.len() == 36
            && candidate
                .iter()
                .enumerate()
                .all(|(index, byte)| match index {
                    8 | 13 | 18 | 23 => *byte == b'-',
                    _ => is_hex(byte),
                });
        if uuid && !known.contains(&source[at..at + 36]) {
            text.push_str("UUID");
            at += 36;
        } else {
            let ch = source[at..].chars().next().unwrap();
            text.push(ch);
            at += ch.len_utf8();
        }
    }
    text
}

fn element_names(source: &str) -> Vec<(Option<String>, String)> {
    let doc = roxmltree::Document::parse(source.trim_start_matches('\u{feff}')).unwrap();
    doc.descendants()
        .filter(|node| node.is_element())
        .map(|node| {
            (
                node.tag_name().namespace().map(str::to_string),
                node.tag_name().name().to_string(),
            )
        })
        .collect()
}

/// Operations whose writes are not checked here, with the reason.
const NOT_IN_MATRIX: &[(&str, &str)] = &[
    // The source_bootstrap tests and S-1921 scenarios exercise fresh descriptors.
    (
        "configuration.create",
        "creates the first configuration descriptor in an empty set",
    ),
    (
        "extension.create",
        "creates the first extension descriptor in an empty set and only reads its parent",
    ),
    (
        "extension.import",
        "publishes the complete converted tree in an empty declared extension set",
    ),
    (
        "extension.update",
        "prepares replacement of one existing extension from a verified CFE baseline",
    ),
    (
        "external.create",
        "creates the first external descriptor in an empty set",
    ),
    (
        "object.borrow",
        "borrows into an extension, which needs its own source set",
    ),
    (
        "help.create",
        "writes the help facet, not a descriptor element",
    ),
];

/// Each metadata write operation, on a prefixed descriptor tree, writes the
/// same result as on its default-namespace form: every element stays in its
/// namespace and the bytes agree once the prefix is removed. An operation
/// without a sample here fails the inventory check below.
#[test]
fn medium_every_metadata_write_keeps_the_owner_prefix() {
    let steps: Vec<(&str, Value)> = vec![
        (
            "object.create",
            json!({"at":"main:Configuration","ops":[
                {"op":"object.create","args":{"values":{"kind":"Catalog","name":"Extra"}}}
            ]}),
        ),
        (
            "object.rename",
            json!({"at":"main:Catalog.RenameSample","ops":[
                {"op":"object.rename","args":{"values":{"newName":"RenamedSample"}}}
            ]}),
        ),
        (
            "object.copy",
            json!({"at":"main:Document","ops":[
                {"op":"object.copy","args":{"values":{"from":"main:Document.D","name":"DCopy"}}}
            ]}),
        ),
        (
            "table.add",
            json!({"at":"main:ExternalDataSource.Store","ops":[
                {"op":"table.add","args":{"items":[
                    {"name":"OtherItems","tableType":"Table","nameInDataSource":"other_items"}
                ]}}
            ]}),
        ),
        (
            "cube.add",
            json!({"at":"main:ExternalDataSource.Store","ops":[
                {"op":"cube.add","args":{"items":[{"name":"Totals","nameInDataSource":"totals"}]}}
            ]}),
        ),
        (
            "dimensionTable.add",
            json!({"at":"main:ExternalDataSource.Store.Cube.Sales","ops":[
                {"op":"dimensionTable.add","args":{"items":[{"name":"Products","nameInDataSource":"products"}]}}
            ]}),
        ),
        (
            "field.add",
            json!({"at":"main:ExternalDataSource.Store.Table.Items","ops":[
                {"op":"field.add","args":{"items":[
                    {"name":"Code","nameInDataSource":"code","type":{"variants":[{"kind":"boolean"}]}}
                ]}}
            ]}),
        ),
        (
            "function.add",
            json!({"at":"main:ExternalDataSource.Store","ops":[
                {"op":"function.add","args":{"items":[
                    {"name":"Total","returnValue":true,"expressionInDataSource":"dbo.Total(&1)", "type":{"variants":[{"kind":"boolean"}]}}
                ]}}
            ]}),
        ),
        (
            "attribute.add",
            json!({"at":"main:Catalog.A","ops":[{"op":"attribute.add","args":{"items":[
                {"name":"Text","type":{"variants":[{"kind":"string","length":10,"allowedLength":"variable"}]}}
            ]}}]}),
        ),
        (
            "attribute.set",
            json!({"at":"main:Catalog.A.Attribute.Text","ops":[
                {"op":"attribute.set","args":{"values":{"synonym":"ru = 'Подпись'","comment":"Note","newName":"Label"}}}
            ]}),
        ),
        (
            "tabularSection.add",
            json!({"at":"main:Catalog.A","ops":[{"op":"tabularSection.add","args":{"items":[{"name":"Goods"}]}}]}),
        ),
        (
            "tabularSection.set",
            json!({"at":"main:Catalog.A.TabularSection.Goods","ops":[
                {"op":"tabularSection.set","args":{"values":{"synonym":"ru = 'Товары'","comment":"Rows"}}}
            ]}),
        ),
        (
            "attribute.add",
            json!({"at":"main:Catalog.A.TabularSection.Goods","ops":[{"op":"attribute.add","args":{"items":[
                {"name":"Qty","type":{"variants":[{"kind":"string","length":5,"allowedLength":"variable"}]}}
            ]}}]}),
        ),
        (
            "attribute.copy",
            json!({"at":"main:Catalog.A.TabularSection.Goods.Attribute.Qty","ops":[
                {"op":"attribute.copy","args":{"values":{"name":"QtyCopy"}}}
            ]}),
        ),
        (
            "attribute.remove",
            json!({"at":"main:Catalog.A.TabularSection.Goods.Attribute.QtyCopy","ops":[
                {"op":"attribute.remove","args":{}}
            ]}),
        ),
        (
            "tabularSection.remove",
            json!({"at":"main:Catalog.A.TabularSection.Goods","ops":[{"op":"tabularSection.remove","args":{}}]}),
        ),
        (
            "relation.add",
            json!({"at":"main:Catalog.A","ops":[
                {"op":"relation.add","args":{"values":{"relation":"owners","targets":[{"metadataPath":"Catalog.B"}]}}}
            ]}),
        ),
        (
            "relation.replace",
            json!({"at":"main:Catalog.A","ops":[
                {"op":"relation.replace","args":{"values":{"relation":"owners","targets":[{"metadataPath":"Catalog.Extra"}]}}}
            ]}),
        ),
        (
            "relation.remove",
            json!({"at":"main:Catalog.A","ops":[
                {"op":"relation.remove","args":{"values":{"relation":"owners","targets":[{"metadataPath":"Catalog.Extra"}]}}}
            ]}),
        ),
        (
            "command.add",
            json!({"at":"main:Catalog.A","ops":[{"op":"command.add","args":{"items":[{"name":"Run"}]}}]}),
        ),
        (
            "command.set",
            json!({"at":"main:Catalog.A.Command.Run","ops":[
                {"op":"command.set","args":{"values":{"comment":"Runs"}}}
            ]}),
        ),
        (
            "command.remove",
            json!({"at":"main:Catalog.A.Command.Run","ops":[{"op":"command.remove","args":{}}]}),
        ),
        (
            "template.add",
            json!({"at":"main:Catalog.A","ops":[{"op":"template.add","args":{"items":[
                {"name":"Print","templateType":"SpreadsheetDocument"}
            ]}}]}),
        ),
        (
            "template.set",
            json!({"at":"main:Catalog.A.Template.Print","ops":[
                {"op":"template.set","args":{"values":{"comment":"Printed"}}}
            ]}),
        ),
        (
            "template.remove",
            json!({"at":"main:Catalog.A.Template.Print","ops":[{"op":"template.remove","args":{}}]}),
        ),
        (
            "predefinedItem.add",
            json!({"at":"main:Catalog.A","ops":[{"op":"predefinedItem.add","args":{"items":[
                {"id":"a1b2c3d4-1111-4111-8111-111111112489","name":"First","description":"Первый"}
            ]}}]}),
        ),
        (
            "predefinedItem.set",
            json!({"at":"main:Catalog.A.PredefinedItem.First","ops":[
                {"op":"predefinedItem.set","args":{"values":{"description":"Первый элемент"}}}
            ]}),
        ),
        (
            "predefinedItem.remove",
            json!({"at":"main:Catalog.A.PredefinedItem.First","ops":[{"op":"predefinedItem.remove","args":{}}]}),
        ),
        (
            "enumValue.add",
            json!({"at":"main:Enum.E","ops":[{"op":"enumValue.add","args":{"items":[
                {"name":"Red","synonym":"ru = 'Красный'","comment":"Value"}
            ]}}]}),
        ),
        (
            "enumValue.set",
            json!({"at":"main:Enum.E.EnumValue.Red","ops":[
                {"op":"enumValue.set","args":{"values":{"comment":"Changed","newName":"Crimson"}}}
            ]}),
        ),
        (
            "enumValue.remove",
            json!({"at":"main:Enum.E.EnumValue.Crimson","ops":[{"op":"enumValue.remove","args":{}}]}),
        ),
        (
            "dimension.add",
            json!({"at":"main:InformationRegister.R","ops":[{"op":"dimension.add","args":{"items":[{"name":"Extra"}]}}]}),
        ),
        (
            "dimension.set",
            json!({"at":"main:InformationRegister.R.Dimension.Extra","ops":[
                {"op":"dimension.set","args":{"values":{"comment":"Axis","master":false}}}
            ]}),
        ),
        (
            "resource.add",
            json!({"at":"main:InformationRegister.R","ops":[{"op":"resource.add","args":{"items":[{"name":"Value"}]}}]}),
        ),
        (
            "resource.set",
            json!({"at":"main:InformationRegister.R.Resource.Value","ops":[
                {"op":"resource.set","args":{"values":{"comment":"Amount"}}}
            ]}),
        ),
        (
            "resource.remove",
            json!({"at":"main:InformationRegister.R.Resource.Value","ops":[{"op":"resource.remove","args":{}}]}),
        ),
        (
            "dimension.remove",
            json!({"at":"main:InformationRegister.R.Dimension.Extra","ops":[{"op":"dimension.remove","args":{}}]}),
        ),
        (
            "column.add",
            json!({"at":"main:DocumentJournal.J","ops":[{"op":"column.add","args":{"items":[{"name":"Number"}]}}]}),
        ),
        (
            "column.set",
            json!({"at":"main:DocumentJournal.J.Column.Number","ops":[
                {"op":"column.set","args":{"values":{"comment":"Shown","newName":"Num"}}}
            ]}),
        ),
        (
            "column.remove",
            json!({"at":"main:DocumentJournal.J.Column.Num","ops":[{"op":"column.remove","args":{}}]}),
        ),
        (
            "content.set",
            json!({"at":"main:ExchangePlan.X","ops":[{"op":"content.set","args":{"items":[
                {"at":"main:Catalog.B","autoRecord":"Allow"}
            ]}}]}),
        ),
        (
            "object.remove",
            json!({"at":"main:Catalog.Extra","ops":[{"op":"object.remove","args":{}}]}),
        ),
        // The document is changed only by the explicit relation.
        (
            "object.create",
            json!({"at":"main:Configuration","ops":[
                {"op":"object.create","args":{"values":{"kind":"AccumulationRegister","name":"Turnover"}}},
                {"op":"resource.add","args":{"at":"main:AccumulationRegister.Turnover","items":[{"name":"Amount"}]}}
            ]}),
        ),
        (
            "relation.add",
            json!({"at":"main:Document.D","ops":[
                {"op":"relation.add","args":{"values":{"relation":"registerRecords","targets":[{"metadataPath":"AccumulationRegister.Turnover"}]}}}
            ]}),
        ),
        (
            "form.add",
            json!({"at":"main:Catalog.B","ops":[{"op":"form.add","args":{"items":[{"name":"Choose","type":"ChoiceForm"}]}}]}),
        ),
        (
            "props.set",
            json!({"at":"main:Document.D","ops":[
                {"op":"props.set","args":{"values":{"SequenceFilling":"AutoFillOff"}}}
            ]}),
        ),
    ];

    let sampled = steps
        .iter()
        .map(|(operation, _)| *operation)
        .chain(NOT_IN_MATRIX.iter().map(|(operation, _)| *operation))
        .collect::<BTreeSet<_>>();
    let registry = unica_metadata::apply_operations::MetadataOperation::ALL
        .iter()
        .map(|operation| operation.name())
        .collect::<BTreeSet<_>>();
    let missing = registry.difference(&sampled).collect::<Vec<_>>();
    assert!(
        missing.is_empty(),
        "every metadata write operation needs a sample in this matrix or a reason in NOT_IN_MATRIX: {missing:?}"
    );

    let fixture = Fixture::blank();
    let runtime = runtime();
    publish(
        &runtime,
        &fixture,
        json!({"at":"main:Configuration","ops":[
            {"op":"object.create","args":{"values":{"kind":"Catalog","name":"A"}}},
            {"op":"object.create","args":{"values":{"kind":"Catalog","name":"B"}}},
            {"op":"object.create","args":{"values":{"kind":"Catalog","name":"RenameSample"}}},
            {"op":"object.create","args":{"values":{"kind":"Document","name":"D"}}},
            {"op":"object.create","args":{"values":{"kind":"Enum","name":"E"}}},
            {"op":"object.create","args":{"values":{"kind":"ExchangePlan","name":"X"}}},
            {"op":"object.create","args":{"values":{"kind":"InformationRegister","name":"R"}}},
            {"op":"dimension.add","args":{"at":"main:InformationRegister.R","items":[{"name":"Key"}]}},
            {"op":"object.create","args":{"values":{"kind":"ExternalDataSource","name":"Store"}}},
            {"op":"table.add","args":{"at":"main:ExternalDataSource.Store","items":[
                {"name":"Items","tableType":"Table","nameInDataSource":"items"}
            ]}},
            {"op":"cube.add","args":{"at":"main:ExternalDataSource.Store","items":[
                {"name":"Sales","nameInDataSource":"sales"}
            ]}}
        ]}),
    );
    // A journal requires an existing registered document.
    publish(
        &runtime,
        &fixture,
        json!({"at":"main:Configuration","ops":[
            {"op":"object.create","args":{"values":{"kind":"DocumentJournal","name":"J"}}}
        ]}),
    );
    let original = unica_workspace::test_support::tree_snapshot(&fixture.source);
    let known = original
        .values()
        .filter_map(|bytes| std::str::from_utf8(bytes).ok())
        .flat_map(|text| {
            text.char_indices()
                .filter_map(|(at, _)| text.get(at..at + 36))
                .filter(|candidate| {
                    uuid::Uuid::parse_str(candidate).is_ok() && candidate.len() == 36
                })
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .collect::<BTreeSet<_>>();
    let run = |prefix: bool| {
        // Each pass starts with its own tree, including its directories.
        // A leftover empty object directory is a real destination conflict.
        let fixture = Fixture::blank();
        for (path, bytes) in &original {
            let text = String::from_utf8(bytes.clone()).unwrap_or_default();
            let written = if prefix && path.extension().is_some_and(|ext| ext == "xml") {
                prefixed(&text).into_bytes()
            } else {
                bytes.clone()
            };
            let destination = fixture.source.join(path);
            std::fs::create_dir_all(destination.parent().unwrap()).unwrap();
            std::fs::write(destination, written).unwrap();
        }
        let mut failures = Vec::new();
        for (operation, edit) in &steps {
            let planned = call(&runtime, &fixture, ToolIdentity::Apply, edit.clone());
            let applied = planned.ok.then(|| {
                let token = planned.data.as_ref().unwrap()["executionToken"].clone();
                call(
                    &runtime,
                    &fixture,
                    ToolIdentity::Apply,
                    json!({"executionToken": token}),
                )
            });
            if !applied.as_ref().is_some_and(|result| result.ok) {
                failures.push(format!(
                    "{operation} (prefixed: {prefix}): {}",
                    applied
                        .as_ref()
                        .map_or(&planned.summary, |result| &result.summary)
                ));
            }
        }
        let after = unica_workspace::test_support::tree_snapshot(&fixture.source);
        (after, failures)
    };
    let (plain, plain_failures) = run(false);
    assert!(
        plain_failures.is_empty(),
        "the default-namespace run must apply every sample:\n{}",
        plain_failures.join("\n")
    );
    let (with_prefix, prefix_failures) = run(true);
    let renamed = Path::new("Catalogs/RenamedSample.xml");
    let former = Path::new("Catalogs/RenameSample.xml");
    assert!(plain.contains_key(renamed));
    assert!(!plain.contains_key(former));
    assert!(!with_prefix.contains_key(former));
    let mut problems = prefix_failures;
    for (path, bytes) in &plain {
        let Some(prefixed_bytes) = with_prefix.get(path) else {
            problems.push(format!("{path:?}: missing after the prefixed run"));
            continue;
        };
        if path.extension().is_none_or(|ext| ext != "xml") {
            if prefixed_bytes != bytes {
                problems.push(format!("{path:?}: non-XML bytes differ"));
            }
            continue;
        }
        let plain_text = String::from_utf8(bytes.clone()).unwrap();
        let prefixed_text = String::from_utf8(prefixed_bytes.clone()).unwrap();
        if roxmltree::Document::parse(plain_text.trim_start_matches('\u{feff}')).is_err() {
            continue;
        }
        let original_path = if path == renamed {
            former
        } else {
            path.as_path()
        };
        let was_prefixed = original
            .get(original_path)
            .and_then(|bytes| std::str::from_utf8(bytes).ok())
            .is_some_and(|text| prefixed(text) != text);
        if was_prefixed && prefixed(&unprefixed(&prefixed_text)) != prefixed_text {
            problems.push(format!("{path:?}: the prefixed descriptor lost its prefix"));
        } else if element_names(&prefixed_text) != element_names(&plain_text) {
            problems.push(format!("{path:?}: element namespaces differ"));
        } else if masked_uuids(&unprefixed(&prefixed_text), &known)
            != masked_uuids(&plain_text, &known)
        {
            problems.push(format!("{path:?}: bytes differ once the prefix is removed"));
        }
    }
    for path in with_prefix.keys().filter(|path| !plain.contains_key(*path)) {
        problems.push(format!("{path:?}: only written by the prefixed run"));
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn root_comment_edits_preserve_a_foreign_default_namespace_in_either_declaration_order() {
    for foreign_first in [false, true] {
        let fixture = Fixture::blank();
        let runtime = runtime();
        publish(
            &runtime,
            &fixture,
            json!({"at":"main:Configuration","ops":[
                {"op":"object.create","args":{"values":{"kind":"Catalog","name":"A"}}}
            ]}),
        );
        let path = fixture.source.join("Catalogs/A.xml");
        let original = std::fs::read_to_string(&path).unwrap();
        let declaration = format!("xmlns:md=\"{MD}\"");
        let with_default = if foreign_first {
            format!("xmlns=\"urn:unrelated\" {declaration}")
        } else {
            format!("{declaration} xmlns=\"urn:unrelated\"")
        };
        let before = prefixed(&original).replacen(&declaration, &with_default, 1);
        assert!(before.contains("<md:Comment/>"));
        std::fs::write(&path, &before).unwrap();
        let request = json!({"at":"main:Catalog.A","ops":[
            {"op":"props.set","args":{"values":{"Comment":"Note"}}}
        ]});
        publish(&runtime, &fixture, request.clone());
        let expected = before.replace("<md:Comment/>", "<md:Comment>Note</md:Comment>");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), expected);
        publish(&runtime, &fixture, request);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), expected);
    }
}

/// rule: INV.SOURCE.METADATA-NODE-PROPERTIES
#[test]
fn medium_external_source_writes_keep_namespaces_when_the_owner_uses_a_value_prefix() {
    const CORE: &str = "http://v8.1c.ru/8.1/data/core";
    const XS: &str = "http://www.w3.org/2001/XMLSchema";
    const XSI: &str = "http://www.w3.org/2001/XMLSchema-instance";
    const CONFIG: &str = "http://v8.1c.ru/8.1/data/enterprise/current-config";
    const ROOT: &str = "main:ExternalDataSource.Store";
    const TABLE: &str = "main:ExternalDataSource.Store.Table.Items";
    const CUBE: &str = "main:ExternalDataSource.Store.Cube.Sales";

    fn expanded<'a>(context: roxmltree::Node<'a, '_>, value: &'a str) -> (&'a str, &'a str) {
        let (prefix, local) = value.split_once(':').expect("emitted value is a QName");
        (context.lookup_namespace_uri(Some(prefix)).unwrap(), local)
    }

    fn with_collision(path: &Path, prefix: &str) {
        let source = std::fs::read_to_string(path).unwrap();
        let original_palette = source
            .replace(&format!("xmlns:{prefix}="), &format!("xmlns:old_{prefix}="))
            .replace(&format!("{prefix}:"), &format!("old_{prefix}:"));
        let changed = prefixed_as(&original_palette, prefix);
        assert!(changed.contains(&format!("<{prefix}:MetaDataObject")));
        std::fs::write(path, changed.as_bytes()).unwrap();
    }

    for prefix in ["v8", "xs", "xsi", "cfg"] {
        let fixture = Fixture::blank();
        let runtime = runtime();
        publish(
            &runtime,
            &fixture,
            json!({"at":"main:Configuration","ops":[
                {"op":"object.create","args":{"values":{"kind":"ExternalDataSource","name":"Store"}}},
                {"op":"table.add","args":{"at":ROOT,"items":[
                    {"name":"Items","tableType":"Table","nameInDataSource":"items"}
                ]}},
                {"op":"cube.add","args":{"at":ROOT,"items":[{"name":"Sales","nameInDataSource":"sales"}]}},
                {"op":"dimensionTable.add","args":{"at":CUBE,"items":[
                    {"name":"Products","nameInDataSource":"products"}
                ]}}
            ]}),
        );
        let descriptor = fixture
            .source
            .join("ExternalDataSources/Store/Tables/Items.xml");
        let cube = fixture
            .source
            .join("ExternalDataSources/Store/Cubes/Sales.xml");
        with_collision(&descriptor, prefix);
        with_collision(&cube, prefix);
        let parent = fixture.source.join("ExternalDataSources/Store.xml");
        let parent_before = std::fs::read(&parent).unwrap();

        publish(
            &runtime,
            &fixture,
            json!({"at":ROOT,"ops":[
                {"op":"field.add","args":{"at":TABLE,"items":[
                    {"name":"Code","nameInDataSource":"code","type":{"variants":[
                        {"kind":"string","length":10,"allowedLength":"variable"}
                    ]}}
                ]}},
                {"op":"dimension.add","args":{"at":CUBE,"items":[
                    {"name":"Product","type":"main:ExternalDataSource.Store.Cube.Sales.DimensionTable.Products"}
                ]}}
            ]}),
        );

        let text = std::fs::read_to_string(&descriptor).unwrap();
        let doc = roxmltree::Document::parse(text.trim_start_matches('\u{feff}')).unwrap();
        let field = doc
            .descendants()
            .find(|node| node.has_tag_name((MD, "Field")))
            .unwrap();
        assert!(doc.input_text()[field.range()].starts_with(&format!("<{prefix}:Field")));
        let fill = field
            .descendants()
            .find(|node| node.has_tag_name((MD, "FillValue")))
            .unwrap();
        assert_eq!(
            expanded(fill, fill.attribute((XSI, "type")).unwrap()),
            (XS, "string")
        );
        let ty = field
            .descendants()
            .find(|node| node.has_tag_name((CORE, "Type")))
            .unwrap();
        assert_eq!(expanded(ty, ty.text().unwrap()), (XS, "string"));

        let cube_text = std::fs::read_to_string(&cube).unwrap();
        let cube_doc =
            roxmltree::Document::parse(cube_text.trim_start_matches('\u{feff}')).unwrap();
        let dim = cube_doc
            .descendants()
            .find(|node| node.has_tag_name((MD, "Dimension")))
            .unwrap();
        assert!(cube_doc.input_text()[dim.range()].starts_with(&format!("<{prefix}:Dimension")));
        let ty = dim
            .descendants()
            .find(|node| node.has_tag_name((CORE, "Type")))
            .unwrap();
        assert_eq!(
            expanded(ty, ty.text().unwrap()),
            (
                CONFIG,
                "ExternalDataSourceCubeDimensionTableRef.Store.Sales.Products"
            )
        );

        let edit = json!({"at":TABLE,"ops":[{"op":"props.set","args":{
            "at":format!("{TABLE}.Field.Code"),"values":{"Type":{"variants":[
                {"kind":"string","length":20,"allowedLength":"variable"}
            ]}}
        }}]});
        publish(&runtime, &fixture, edit.clone());
        let edited = std::fs::read_to_string(&descriptor).unwrap();
        let doc = roxmltree::Document::parse(edited.trim_start_matches('\u{feff}')).unwrap();
        let length = doc
            .descendants()
            .find(|node| node.has_tag_name((CORE, "Length")))
            .unwrap();
        assert_eq!(length.text(), Some("20"));
        let ty = doc
            .descendants()
            .find(|node| node.has_tag_name((CORE, "Type")))
            .unwrap();
        assert_eq!(expanded(ty, ty.text().unwrap()), (XS, "string"));
        publish(&runtime, &fixture, edit);
        assert_eq!(std::fs::read_to_string(&descriptor).unwrap(), edited);
        assert_eq!(std::fs::read_to_string(&cube).unwrap(), cube_text);
        assert_eq!(std::fs::read(&parent).unwrap(), parent_before);
    }
}
