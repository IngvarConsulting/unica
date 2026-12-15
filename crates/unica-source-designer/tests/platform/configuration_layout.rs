use super::*;
use std::collections::HashSet;
#[test]
fn cf_consumers_share_the_canonical_metadata_kind_order() {
    let validate_kinds = cf_validate_child_object_types();

    assert_eq!(validate_kinds.len(), 49);
    assert_eq!(validate_kinds, cf_type_order());
    let bot_index = validate_kinds
        .iter()
        .position(|kind| *kind == "Bot")
        .expect("Bot must be a modeled metadata kind");
    assert_eq!(validate_kinds[bot_index - 1], "DefinedType");
    assert_eq!(validate_kinds[bot_index + 1], "PaletteColor");
    assert_eq!(cf_validate_child_type_dir("Bot"), Some("Bots"));
    assert_eq!(cf_type_ru_name("Bot"), "Боты");
    let source_index = validate_kinds
        .iter()
        .position(|kind| *kind == "ExternalDataSource")
        .expect("ExternalDataSource must be a modeled metadata kind");
    assert_eq!(validate_kinds[source_index - 1], "Task");
    assert_eq!(validate_kinds[source_index + 1], "IntegrationService");
    assert_eq!(
        cf_validate_child_type_dir("ExternalDataSource"),
        Some("ExternalDataSources")
    );
    assert_eq!(cf_validate_child_type_dir("SyntheticMetadata"), None);

    let directories = validate_kinds
        .iter()
        .map(|kind| cf_validate_child_type_dir(kind).expect("known kind has a directory"))
        .collect::<HashSet<_>>();
    assert_eq!(directories.len(), validate_kinds.len());
    for kind in validate_kinds {
        let directory = cf_validate_child_type_dir(kind).unwrap();
        assert_eq!(cf_edit_dir_to_type(directory), Some(*kind));
    }
}

fn exported_root_kinds(export: &str) -> Vec<&str> {
    let child_objects = &export[export.find("<ChildObjects>").unwrap()..];
    let child_objects = &child_objects[..child_objects.find("</ChildObjects>").unwrap()];
    let mut exported = Vec::<&str>::new();
    for line in child_objects.lines().skip(1) {
        let Some(tag) = line.trim().strip_prefix('<') else {
            continue;
        };
        let tag = &tag[..tag.find('>').unwrap()];
        if !exported.contains(&tag) {
            exported.push(tag);
        }
    }
    exported
}

/// Every root kind of each reference export has a place in the order, and
/// the places follow the order in which the platform writes its
/// `ChildObjects`: a kind the order misses fails here, not silently.
/// rule: INV.SOURCE.CHILD-OBJECTS-PLATFORM-ORDER
#[test]
fn the_registry_follows_the_child_objects_order_of_the_platform_export() {
    for (format, export) in [
        (
            "2.20",
            include_str!(
                "../../../../tests/fixtures/formats/platform_xml/2.20/all_kinds/src/Configuration.xml"
            ),
        ),
        (
            "2.21",
            include_str!(
                "../../../../tests/fixtures/formats/platform_xml/2.21/all_kinds/src/Configuration.xml"
            ),
        ),
        (
            "2.22",
            include_str!(
                "../../../../tests/fixtures/formats/platform_xml/2.22/all_kinds/src/Configuration.xml"
            ),
        ),
    ] {
        let exported = exported_root_kinds(export);
        for kind in crate::layout::unlaid_root_kinds() {
            assert!(exported.contains(&kind), "{format}: no {kind} in the export");
        }
        let places = exported
            .iter()
            .map(|kind| {
                crate::layout::root_child_objects_order(kind)
                    .unwrap_or_else(|| panic!("{format}: {kind} has no place in the root order"))
            })
            .collect::<Vec<_>>();
        assert!(
            places.windows(2).all(|pair| pair[0] < pair[1]),
            "{format}: {exported:?} out of the root order"
        );
    }
}

/// A metadata kind that Unica addresses either has a place in the root
/// order or is not a root kind at all.
/// rule: INV.SOURCE.CHILD-OBJECTS-PLATFORM-ORDER
#[test]
fn every_addressed_root_kind_has_a_place_in_the_root_order() {
    use unica_address::address::NodeKind;
    const NOT_ROOT: &[NodeKind] = &[
        NodeKind::Form,
        NodeKind::Template,
        NodeKind::Command,
        NodeKind::ExternalDataProcessor,
        NodeKind::ExternalReport,
    ];
    for kind in NodeKind::metadata_kinds().iter().copied() {
        assert!(kind.is_metadata_kind(), "{}", kind.as_str());
        // A kind that declares its place in an owner lives there, not in
        // the root.
        if NOT_ROOT.contains(&kind) || kind.declaration().nested.is_some() {
            assert!(
                crate::layout::root_child_objects_order(kind.as_str()).is_none(),
                "{} is not a root kind",
                kind.as_str()
            );
            continue;
        }
        assert!(
            crate::layout::root_child_objects_order(kind.as_str()).is_some(),
            "{} has no place in the root order",
            kind.as_str()
        );
    }
}

/// rule: INV.SOURCE.CHILD-OBJECTS-PLATFORM-ORDER
#[test]
fn a_new_ws_reference_stands_before_the_web_socket_client() {
    let mut xml = concat!(
        "<MetaDataObject><Configuration><ChildObjects>
",
        "	<WSReference>A</WSReference>
",
        "	<WebSocketClient>Phone</WebSocketClient>
",
        "	<EventSubscription>OnWrite</EventSubscription>
",
        "</ChildObjects></Configuration></MetaDataObject>"
    )
    .to_string();

    assert!(
        crate::registration::cf_edit_add_child_object_text(&mut xml, "WSReference", "B").unwrap()
    );
    assert!(xml.contains(concat!(
        "	<WSReference>A</WSReference>
",
        "	<WSReference>B</WSReference>
",
        "	<WebSocketClient>Phone</WebSocketClient>
",
    )));
    assert!(crate::registration::cf_edit_add_child_object_text(
        &mut xml,
        "WebSocketClient",
        "Chat"
    )
    .unwrap());
    assert!(
        xml.contains(concat!(
            "	<WebSocketClient>Chat</WebSocketClient>
",
            "	<WebSocketClient>Phone</WebSocketClient>
",
            "	<EventSubscription>OnWrite</EventSubscription>
",
        )),
        "{xml}"
    );
}

/// rule: INV.SOURCE.CHILD-OBJECTS-PLATFORM-ORDER
#[test]
fn child_object_insertion_orders_bot_and_rejects_unknown_kinds() {
    let mut xml = concat!(
        "<MetaDataObject><Configuration><ChildObjects>\n",
        "\t<DefinedType>Money</DefinedType>\n",
        "\t<CommonCommand>Open</CommonCommand>\n",
        "</ChildObjects></Configuration></MetaDataObject>"
    )
    .to_string();

    assert!(
        crate::registration::cf_edit_add_child_object_text(&mut xml, "Bot", "Assistant").unwrap()
    );
    assert!(
        xml.find("<DefinedType>Money</DefinedType>").unwrap()
            < xml.find("<Bot>Assistant</Bot>").unwrap()
    );
    assert!(
        xml.find("<Bot>Assistant</Bot>").unwrap()
            < xml.find("<CommonCommand>Open</CommonCommand>").unwrap()
    );
    assert!(
        !crate::registration::cf_edit_add_child_object_text(&mut xml, "Bot", "Assistant").unwrap()
    );

    let before_unknown = xml.clone();
    let error = crate::registration::cf_edit_add_child_object_text(
        &mut xml,
        "SyntheticMetadata",
        "Unknown",
    )
    .expect_err("unknown metadata kinds must be rejected");
    assert!(
        error.contains("Unknown type 'SyntheticMetadata'"),
        "{error}"
    );
    assert_eq!(xml, before_unknown);
}

/// rule: INV.SOURCE.CHILD-OBJECTS-PLATFORM-ORDER
#[test]
fn a_copied_document_follows_the_last_document_and_keeps_the_owner_bytes() {
    let owner = concat!(
        "\u{feff}<m:MetaDataObject xmlns:m=\"http://v8.1c.ru/8.3/MDClasses\">\r\n",
        "<m:Configuration>\r\n",
        "<ChildObjects xmlns=\"urn:vendor\"><Document>Foreign</Document></ChildObjects>\r\n",
        "<m:ChildObjects xmlns=\"urn:vendor\">\r\n",
        "  <m:Document>Zulu</m:Document>\r\n",
        "  <!-- keep the original registration order -->\r\n",
        "  <m:Document>Beta</m:Document>\r\n",
        "  <Document>Alpha</Document>\r\n",
        "  <m:DocumentJournal>Journal</m:DocumentJournal>\r\n",
        "</m:ChildObjects></m:Configuration></m:MetaDataObject>",
    );
    let image = crate::registration::copied_object_registration_image(
        owner.as_bytes(),
        "Document",
        "Zulu",
        "Alpha",
        0,
    )
    .unwrap()
    .unwrap();
    let expected = owner.replace(
        "  <Document>Alpha</Document>",
        "  <m:Document>Alpha</m:Document>\r\n  <Document>Alpha</Document>",
    );
    assert_eq!(image, expected.as_bytes());
    let evidence = crate::owner::prove_already_read_source_set_owner(
        std::path::Path::new("Configuration.xml"),
        &image,
        unica_source_contract::SourceSetKind::Configuration,
    )
    .unwrap();
    let registered: Vec<_> = evidence.registrations().collect();
    assert_eq!(
        registered,
        [
            ("Document", "Zulu"),
            ("Document", "Beta"),
            ("Document", "Alpha"),
            ("DocumentJournal", "Journal")
        ]
    );

    let ambiguous = owner.replace("</m:Configuration>", "<m:ChildObjects/></m:Configuration>");
    assert!(crate::registration::copied_object_registration_image(
        ambiguous.as_bytes(),
        "Document",
        "Zulu",
        "Alpha",
        0
    )
    .is_err());
}

#[test]
fn child_object_insertion_preserves_crlf_for_existing_and_self_closing_lists() {
    let mut populated = concat!(
        "<MetaDataObject>\r\n",
        "\t<Configuration>\r\n",
        "\t\t<ChildObjects>\r\n",
        "\t\t\t<Catalog>Items</Catalog>\r\n",
        "\t\t</ChildObjects>\r\n",
        "\t</Configuration>\r\n",
        "</MetaDataObject>"
    )
    .to_string();

    assert!(
        crate::registration::cf_edit_add_child_object_text(&mut populated, "Report", "Sales")
            .unwrap()
    );
    assert!(populated.contains(concat!(
        "\t\t\t<Catalog>Items</Catalog>\r\n",
        "\t\t\t<Report>Sales</Report>\r\n",
        "\t\t</ChildObjects>"
    )));
    assert!(!populated.replace("\r\n", "").contains('\n'));

    let mut empty = concat!(
        "<MetaDataObject>\r\n",
        "\t<Configuration>\r\n",
        "\t\t<ChildObjects/>\r\n",
        "\t</Configuration>\r\n",
        "</MetaDataObject>"
    )
    .to_string();
    assert!(
        crate::registration::cf_edit_add_child_object_text(&mut empty, "Role", "User").unwrap()
    );
    assert!(empty.contains(concat!(
        "\t\t<ChildObjects>\r\n",
        "\t\t\t<Role>User</Role>\r\n",
        "\t\t</ChildObjects>"
    )));
    assert!(!empty.replace("\r\n", "").contains('\n'));
}

#[test]
fn child_object_insertion_preserves_cr_only_line_boundaries() {
    let mut xml = concat!(
        "<MetaDataObject>\r",
        "\t<Configuration>\r",
        "\t\t<ChildObjects>\r",
        "\t\t\t<Catalog>Items</Catalog>\r",
        "\t\t</ChildObjects>\r",
        "\t</Configuration>\r",
        "</MetaDataObject>"
    )
    .to_string();

    assert!(
        crate::registration::cf_edit_add_child_object_text(&mut xml, "Role", "Reader").unwrap()
    );

    assert!(
        xml.contains(concat!(
            "\t\t\t<Role>Reader</Role>\r",
            "\t\t\t<Catalog>Items</Catalog>\r",
            "\t\t</ChildObjects>"
        )),
        "{xml:?}"
    );
    assert!(!xml.contains('\n'));
}

#[test]
fn child_object_insertion_targets_only_the_root_metadata_child_objects() {
    let mut xml = concat!(
        "\u{feff}<MetaDataObject>\r\n",
        "\t<Configuration>\r\n",
        "\t\t<Properties>\r\n",
        "\t\t\t<!-- <ChildObjects><Role>CommentTrap</Role></ChildObjects> -->\r\n",
        "\t\t\t<Nested><ChildObjects><Role>NestedTrap</Role></ChildObjects></Nested>\r\n",
        "\t\t</Properties>\r\n",
        "\t\t<ChildObjects>\r\n",
        "\t\t\t<Catalog>Items</Catalog>\r\n",
        "\t\t</ChildObjects>\r\n",
        "\t</Configuration>\r\n",
        "</MetaDataObject>"
    )
    .to_string();

    assert!(
        crate::registration::cf_edit_add_child_object_text(&mut xml, "Role", "Reader").unwrap()
    );

    assert!(xml.contains("<Nested><ChildObjects><Role>NestedTrap</Role></ChildObjects></Nested>"));
    assert!(xml.contains(concat!(
        "\t\t<ChildObjects>\r\n",
        "\t\t\t<Role>Reader</Role>\r\n",
        "\t\t\t<Catalog>Items</Catalog>\r\n",
        "\t\t</ChildObjects>"
    )));
    assert_eq!(xml.matches("<Role>Reader</Role>").count(), 1);
    assert!(!xml.replace("\r\n", "").contains('\n'));
}

/// A palette colour, a kind of 8.5.1 and later, is registered where the
/// platform export of each line puts it: adding it to the export without it
/// gives the export byte for byte.
/// rule: INV.SOURCE.CHILD-OBJECTS-PLATFORM-ORDER
#[test]
fn a_palette_color_is_registered_where_the_platform_export_puts_it() {
    for export in [
        include_str!(
            "../../../../tests/fixtures/formats/platform_xml/2.21/all_kinds/src/Configuration.xml"
        ),
        include_str!(
            "../../../../tests/fixtures/formats/platform_xml/2.22/all_kinds/src/Configuration.xml"
        ),
    ] {
        let line = "\t\t\t<PaletteColor>Probe</PaletteColor>\r\n";
        let line = if export.contains(line) {
            line
        } else {
            &line[..line.len() - 2]
        };
        let mut without = export.replacen(line, "", 1);
        assert_ne!(without, export, "the export registers its palette colour");
        assert!(crate::registration::cf_edit_add_child_object_text(
            &mut without,
            "PaletteColor",
            "Probe"
        )
        .unwrap());
        assert_eq!(without, export);
    }
}

/// A queue, a kind of 8.5.4 and later, is registered where the platform
/// export puts it: adding it to the export without it gives the export byte
/// for byte.
/// rule: INV.SOURCE.CHILD-OBJECTS-PLATFORM-ORDER
#[test]
fn a_queue_is_registered_where_the_platform_export_puts_it() {
    let export = include_str!(
        "../../../../tests/fixtures/formats/platform_xml/2.22/all_kinds/src/Configuration.xml"
    );
    let line = "\t\t\t<Queue>Probe</Queue>\r\n";
    let line = if export.contains(line) {
        line
    } else {
        &line[..line.len() - 2]
    };
    let mut without = export.replacen(line, "", 1);
    assert_ne!(without, export, "the export registers its queue");
    assert!(
        crate::registration::cf_edit_add_child_object_text(&mut without, "Queue", "Probe").unwrap()
    );
    assert_eq!(without, export);
}
