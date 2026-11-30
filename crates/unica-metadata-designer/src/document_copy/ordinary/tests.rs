use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use unica_source_designer::v8_container::streams::writable_streams;

const NATIVE: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tests/fixtures/formats/platform_xml/2.22/document_copy/ordinary/source/Form.bin"
));
const COPY: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tests/fixtures/formats/platform_xml/2.22/document_copy/ordinary/native_copy/Form.bin"
));
const SOURCE_XML: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tests/fixtures/formats/platform_xml/2.22/document_copy/ordinary/source/Document.xml"
));
const COPY_XML: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tests/fixtures/formats/platform_xml/2.22/document_copy/ordinary/native_copy/Document.xml"
));

const REVISION: &[usize] = &[1, 10];
const QUANTITY_EDITOR: &[usize] = &[1, 2, 2, 12, 2, 2, 1, 23, 3, 1, 1, 1, 39, 0, 0];

fn body(container: &[u8]) -> String {
    let streams = writable_streams(container).unwrap();
    String::from_utf8(streams["form"].read(container).unwrap()).unwrap()
}

fn symbols() -> Symbols {
    let source = super::super::tests::native_facts(SOURCE_XML);
    let copy = super::super::tests::native_facts(COPY_XML);
    let mut symbols = Symbols::default();
    for (role, id) in source.owned_ids {
        let new = copy.owned_ids[&role.replace(".Orders", ".Orders1")];
        symbols.ids.insert(id, new.to_string());
        if role.ends_with("/TypeId") {
            symbols.type_ids.insert(id);
        }
    }
    symbols
}

#[test]
fn document_copy_ordinary_form_matches_native_object_bindings_and_command_links() {
    let symbols = symbols();
    let src = body(NATIVE);
    let reference = body(COPY);
    let result = copy(NATIVE.to_vec(), &symbols, "first attempt", "Form").unwrap();
    let out = body(&result);
    let other = copy(NATIVE.to_vec(), &symbols, "second attempt", "Form").unwrap();
    let out_tree = syntax::parse(&out).unwrap();
    let source_tree = syntax::parse(&src).unwrap();
    let native_tree = syntax::parse(&reference).unwrap();
    let mut count = 0;
    for (old, new) in &symbols.ids {
        if src.contains(&old.to_string()) {
            assert!(reference.contains(new));
            assert!(out.contains(new));
            assert!(!out.contains(&old.to_string()));
            count += 1;
        }
    }
    assert_eq!(count, 9);
    let panel = |tree: &Value<'_>| -> Vec<String> {
        let bar = tree.at(&[1, 2, 2, 14, 2, 1]).unwrap();
        let defs = bar.at(&[7]).unwrap();
        let names = defs.at(&[11]).unwrap();
        let declared: BTreeSet<_> = (5..10)
            .map(|i| word(defs.at(&[i, 1]).unwrap()).unwrap())
            .collect();
        let used: BTreeSet<_> = (5..15)
            .step_by(2)
            .map(|i| word(names.at(&[i]).unwrap()).unwrap())
            .collect();
        assert_eq!(declared.len(), 5);
        assert_eq!(declared, used);
        let mut all: Vec<_> = used.iter().map(ToString::to_string).collect();
        all.push(word(bar.at(&[10]).unwrap()).unwrap().to_string());
        all
    };
    for old in panel(&source_tree) {
        assert!(!panel(&out_tree).contains(&old));
    }
    for fresh in panel(&out_tree) {
        assert!(!body(&other).contains(&fresh));
    }
    assert_eq!(panel(&native_tree).len(), 6);
    let mut next_symbols = Symbols::default();
    for (old, first) in &symbols.ids {
        let id = Uuid::parse_str(first).unwrap();
        next_symbols.ids.insert(id, seeded_uuid(first));
        if symbols.type_ids.contains(old) {
            next_symbols.type_ids.insert(id);
        }
    }
    let repeated = body(&copy(result.clone(), &next_symbols, "repeat", "Form").unwrap());
    let repeated_tree = syntax::parse(&repeated).unwrap();
    assert_eq!(repeated_tree.at(REVISION).unwrap().raw(), Some("4"));
    for first in panel(&out_tree) {
        assert!(!panel(&repeated_tree).contains(&first));
    }
    for (first, second) in &next_symbols.ids {
        if out.contains(&first.to_string()) {
            assert!(!repeated.contains(&first.to_string()));
            assert!(repeated.contains(second));
        }
    }
    for path in [
        REVISION,
        &[1, 2, 2, 4, 2, 2, 0, 22],
        &[1, 2, 2, 12, 2, 2, 1, 23, 2, 1, 1, 1, 32],
        &[1, 2, 2, 12, 2, 2, 1, 23, 3, 1, 1, 1, 32],
    ] {
        assert_ne!(
            source_tree.at(path).unwrap().raw(),
            native_tree.at(path).unwrap().raw()
        );
        assert_eq!(
            out_tree.at(path).unwrap().raw(),
            native_tree.at(path).unwrap().raw()
        );
        if path != REVISION {
            assert_eq!(
                repeated_tree.at(path).unwrap().raw(),
                native_tree.at(path).unwrap().raw()
            );
        }
    }
    for column in [2, 3] {
        let path = [1, 2, 2, 12, 2, 2, 1, 23, column, 1, 1, 1, 39, 0, 0];
        let decode = |tree: &Value<'_>| -> Vec<u8> {
            use std::io::Read;
            let compact = tree
                .at(&path)
                .unwrap()
                .raw()
                .unwrap()
                .strip_prefix("#base64:")
                .unwrap()
                .bytes()
                .filter(|b| !b.is_ascii_whitespace())
                .collect::<Vec<_>>();
            let decoded = STANDARD.decode(compact).unwrap();
            let mut out = Vec::new();
            flate2::read::DeflateDecoder::new(&decoded[18..])
                .read_to_end(&mut out)
                .unwrap();
            out
        };
        assert_eq!(decode(&out_tree), decode(&native_tree));
        assert_eq!(decode(&source_tree) == decode(&native_tree), column == 2);
        assert_eq!(decode(&repeated_tree), decode(&native_tree));
    }
    let external = [1, 2, 2, 10, 2, 1, 1, 1];
    assert_eq!(
        out_tree.at(&external).unwrap().raw(),
        source_tree.at(&external).unwrap().raw()
    );
    assert_eq!(
        out_tree.at(&external).unwrap().raw(),
        native_tree.at(&external).unwrap().raw()
    );
    assert!(out.contains("{\"ru\",\"Orders\"}"));
    assert_eq!(&result[..1232], &NATIVE[..1232]); // headers, table, module, padding
}

#[test]
fn document_copy_ordinary_form_preserves_user_uuid_text_and_module_bytes() {
    let symbols = symbols();
    let old = symbols
        .type_ids
        .iter()
        .find(|v| body(NATIVE).contains(&v.to_string()))
        .unwrap()
        .to_string();
    let mut fixture = NATIVE.to_vec();
    let streams = unica_source_designer::v8_container::streams::writable_streams(&fixture).unwrap();
    let old_body = body(&fixture);
    // Equal-length edits to a localized caption and module in this private fixture.
    let label = old_body.find("{\"ru\",\"Orders\"}").unwrap();
    let at = label + 7;
    let caption = old_body[at..].find('"').unwrap();
    assert_eq!(caption, 6);
    // Put the identity inside a string in a leaf with enough room.
    let quoted = old_body.find("\"ОсновныеДействияФормыСохранить\"").unwrap();
    let end = quoted + old_body[quoted + 1..].find('"').unwrap() + 1;
    let mut long = old.clone();
    while long.len() < end - quoted - 1 {
        long.push(' ');
    }
    let mut changed = old_body.clone();
    changed.replace_range(quoted + 1..end, &long);
    streams["form"]
        .overwrite(&mut fixture, changed.as_bytes())
        .unwrap();
    // The native module occupies three bytes, followed by padding to 512 bytes.
    let module_content = format!("// {old}");
    let header = 689;
    fixture[header + 2..header + 10]
        .copy_from_slice(format!("{:08x}", module_content.len()).as_bytes());
    fixture[header + 31..header + 31 + module_content.len()]
        .copy_from_slice(module_content.as_bytes());
    let result = copy(fixture, &symbols, "attempt", "Form").unwrap();
    let streams = unica_source_designer::v8_container::streams::writable_streams(&result).unwrap();
    assert_eq!(
        streams["module"].read(&result).unwrap(),
        module_content.as_bytes()
    );
    assert!(body(&result).contains(&format!("\"{long}\"")));
}

#[test]
fn document_copy_ordinary_form_refuses_bad_pages_unknown_layout_and_unbound_commands() {
    let symbols = symbols();
    for (at, delta) in [(16, b'!'), (1232, b'!')] {
        let mut bytes = NATIVE.to_vec();
        bytes[at] = delta;
        assert!(copy(bytes, &symbols, "attempt", "Form").is_err());
    }
    let mut duplicate = NATIVE.to_vec();
    duplicate.copy_within(51..55, 63);
    assert!(copy(duplicate, &symbols, "attempt", "Form").is_err());
    for (needle, replacement) in [
        ("#base64:AgFT", "#base64:BAD!"),
        ("{27,", "{99,"),
        (
            "},416df4bf-9e5d-4942-bd45-003d3d1fdd6c",
            "},016df4bf-9e5d-4942-bd45-003d3d1fdd6c",
        ),
    ] {
        let mut bytes = NATIVE.to_vec();
        let streams =
            unica_source_designer::v8_container::streams::writable_streams(&bytes).unwrap();
        let text = body(&bytes);
        assert!(text.contains(needle));
        streams["form"]
            .overwrite(&mut bytes, text.replacen(needle, replacement, 1).as_bytes())
            .unwrap();
        assert!(copy(bytes, &symbols, "attempt", "Form").is_err());
    }
}

#[test]
fn document_copy_ordinary_form_checks_the_whole_embedded_editor_stream() {
    use std::io::Write;

    let text = body(NATIVE);
    let tree = syntax::parse(&text).unwrap();
    let slot = tree.at(QUANTITY_EDITOR).unwrap();
    let encoded = slot.raw().unwrap().strip_prefix("#base64:").unwrap();
    let bytes = STANDARD
        .decode(encoded.split_ascii_whitespace().collect::<String>())
        .unwrap();
    // This fixture still inflates to all 547 payload bytes without its last
    // compressed byte, but no longer contains a complete DEFLATE stream.
    let truncated = &bytes[..bytes.len() - 1];
    let mut trailing = bytes.clone();
    trailing.push(0);
    let mut invalid_record =
        flate2::write::DeflateEncoder::new(bytes[..18].to_vec(), flate2::Compression::default());
    let incomplete_input = "\u{feff}{9}";
    invalid_record
        .write_all(&(incomplete_input.len() as u64).to_le_bytes())
        .unwrap();
    invalid_record
        .write_all(incomplete_input.as_bytes())
        .unwrap();
    let invalid_record = invalid_record.finish().unwrap();
    for (content, reason) in [
        (truncated, "invalid compressed ordinary editor"),
        (
            trailing.as_slice(),
            "invalid length of compressed ordinary editor",
        ),
        (
            invalid_record.as_slice(),
            "unsupported ordinary input field layout",
        ),
    ] {
        let mut malformed = text.clone();
        malformed.replace_range(
            slot.range().unwrap(),
            &format!("#base64:{}", STANDARD.encode(content)),
        );
        let mut source = NATIVE.to_vec();
        writable_streams(&source).unwrap()["form"]
            .overwrite(&mut source, malformed.as_bytes())
            .unwrap();
        assert_eq!(copy(source, &symbols(), "attempt", "Form"), Err(reason));
    }
}

#[test]
fn document_copy_rejects_a_known_table_editor_with_an_unknown_layout() {
    let mut text = body(NATIVE);
    let last = syntax::parse(&text)
        .unwrap()
        .at(&[1, 2, 2, 12, 2, 2, 1, 23, 3, 1, 1, 1, 51])
        .unwrap()
        .range()
        .unwrap()
        .end;
    text.insert_str(last, ",0");
    let mut source = NATIVE.to_vec();
    writable_streams(&source).unwrap()["form"]
        .overwrite(&mut source, text.as_bytes())
        .unwrap();
    assert_eq!(
        copy(source, &symbols(), "attempt", "Form"),
        Err("unsupported ordinary table input field layout")
    );
}

#[test]
fn document_copy_ordinary_form_grows_when_the_revision_crosses_a_digit_boundary() {
    let mut fixture = COPY.to_vec();
    let mut text = body(&fixture);
    let counter = syntax::parse(&text)
        .unwrap()
        .at(REVISION)
        .unwrap()
        .range()
        .unwrap();
    text.replace_range(counter, "9");
    writable_streams(&fixture).unwrap()["form"]
        .overwrite(&mut fixture, text.as_bytes())
        .unwrap();
    let result = copy(fixture, &Symbols::default(), "repeat", "Form").unwrap();
    let after = body(&result);
    assert_eq!(after.len(), text.len() + 1);
    assert_eq!(
        syntax::parse(&after).unwrap().at(REVISION).unwrap().raw(),
        Some("10")
    );
    assert_eq!(&result[..1232], &COPY[..1232]);
}

#[test]
fn document_copy_relocates_a_growing_stream_without_touching_another_stream() {
    let mut fixture = NATIVE.to_vec();
    // Physically place the module beyond the form, using its genuine TOC entry.
    let module = fixture[689..689 + 31 + 512].to_vec();
    let late_module = u32::try_from(fixture.len()).unwrap();
    fixture.extend_from_slice(&module);
    fixture[63..67].copy_from_slice(&late_module.to_le_bytes());
    let result = copy(fixture, &symbols(), "attempt", "Form").unwrap();
    let canonical = copy(NATIVE.to_vec(), &symbols(), "attempt", "Form").unwrap();
    assert_eq!(body(&result), body(&canonical));
    assert_eq!(
        &result[late_module as usize..late_module as usize + module.len()],
        module
    );
    let mut fixture = result;
    let table = writable_streams(&fixture).unwrap();
    let smaller = "valid truncated stream";
    table["form"]
        .overwrite(&mut fixture, smaller.as_bytes())
        .unwrap();
    let table = writable_streams(&fixture).unwrap();
    assert_eq!(table["form"].read(&fixture).unwrap(), smaller.as_bytes());
    assert_eq!(table["module"].read(&fixture).unwrap(), [0xEF, 0xBB, 0xBF]);
}

#[test]
fn document_copy_keeps_neutral_custom_controls_but_rejects_unclassified_owner_bindings() {
    let symbols = symbols();
    let fixture = NATIVE.to_vec();
    let native = body(&fixture);
    let mut source = fixture.clone();
    let streams = unica_source_designer::v8_container::streams::writable_streams(&source).unwrap();
    // A control class outside the specialized set with an unchanged shape.
    let custom = "4f1b1410-5dd5-4650-86f0-2af8e50b3710";
    let text = native.replacen(editor::INPUT_FIELD, custom, 1);
    streams["form"]
        .overwrite(&mut source, text.as_bytes())
        .unwrap();
    let copied = copy(source.clone(), &symbols, "attempt", "Form").unwrap();
    assert!(body(&copied).contains(custom));
    let unclassified = text.replacen(
        custom,
        &symbols.type_ids.iter().next().unwrap().to_string(),
        1,
    );
    streams["form"]
        .overwrite(&mut source, unclassified.as_bytes())
        .unwrap();
    assert!(copy(source, &symbols, "attempt", "Form").is_err());
}
