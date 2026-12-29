//! Copy normalization in the ordinary input field and bound table column.
//! The embedded editor is another v9 input field with a length-prefixed
//! UTF-8 body in a raw DEFLATE envelope.
use super::{apply_edits, syntax, Remap, Value};
use base64::{engine::general_purpose::STANDARD, Engine};
use flate2::{bufread::DeflateDecoder, write::DeflateEncoder, Compression};
use std::io::{Read, Write};

pub(super) const INPUT_FIELD: &str = "381ed624-9217-4e63-85db-c4c3cb87daae";
const HEADER: &[u8] = &[
    0x02, 0x01, 0x53, 0x4b, 0x6f, 0xf4, 0x88, 0x8d, 0xc1, 0x4e, 0xa0, 0xd5, 0xeb, 0xb6, 0xbd, 0xa0,
    0xa7, 0x0d,
];
// resource-limit: document-copy.ordinary-editor-bytes
// class: format
// unit: bytes
// scope: record
// value: 4194304
// resource: Объём распакованного вложенного редактора обычной формы.
// status: unproven
// origin: #3164
// problem: Повреждённый DEFLATE может распаковаться в большой объём памяти.
// on-reach: предпросмотр отказывает до записи из-за размера редактора
const MAX_EDITOR_BYTES: u64 = 4 * 1024 * 1024;

pub(super) fn normalize_input(
    remap: &mut Remap<'_>,
    editor: &Value<'_>,
) -> Result<(), &'static str> {
    if editor.at(&[0])?.raw() != Some("9") || editor.list()?.len() != 10 {
        return Err("unsupported ordinary input field layout");
    }
    let props = editor.at(&[2, 0])?;
    let recognized = props.list()?.len() == 46
        && props.at(&[0, 0])?.raw() == Some("21")
        && props.at(&[1])?.raw() == Some("31")
        && props.at(&[21])?.raw() == Some("\"\"")
        && props.at(&[23])?.raw() == Some("1");
    if recognized {
        let mode = props.at(&[22])?;
        let [tag, kind] = editor.at(&[1])?.list()? else {
            return Ok(());
        };
        if tag.raw() != Some("\"Pattern\"") {
            return Ok(());
        }
        let reset = match (kind.list()?, mode.raw()) {
            ([date], Some("2")) => date.raw() == Some("\"D\""),
            ([number, _, _, _], Some("1")) => number.raw() == Some("\"N\""),
            _ => false,
        };
        if reset {
            remap.replace(mode, "0".into())?;
        }
    }
    Ok(())
}

pub(super) fn column(remap: &mut Remap<'_>, column: &Value<'_>) -> Result<(), &'static str> {
    let record = column.at(&[1, 1])?;
    let props = record.at(&[1])?;
    if props.list()?.get(38).and_then(Value::raw) != Some(INPUT_FIELD) {
        return Ok(());
    }
    if record.at(&[0])?.raw() != Some("8")
        || props.at(&[0])?.raw() != Some("23")
        || props.list()?.len() != 52
    {
        return Err("unsupported ordinary table input field layout");
    }
    let width = props.at(&[32])?;
    if width.raw() == Some("-1") && record.at(&[2, 0])?.raw() == Some("0") {
        remap.replace(width, "15".into())?;
    }
    let slot = props.at(&[39, 0, 0])?;
    let raw = slot
        .raw()
        .and_then(|s| s.strip_prefix("#base64:"))
        .ok_or("missing embedded ordinary editor")?;
    let compact = raw
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect::<Vec<_>>();
    let bytes = STANDARD
        .decode(compact)
        .map_err(|_| "invalid base64 ordinary editor")?;
    let compressed = bytes
        .strip_prefix(HEADER)
        .ok_or("unknown embedded ordinary editor format")?;
    let mut decoder = DeflateDecoder::new(compressed);
    let mut content = Vec::new();
    decoder
        .by_ref()
        .take(MAX_EDITOR_BYTES + 1)
        .read_to_end(&mut content)
        .map_err(|_| "invalid compressed ordinary editor")?;
    if content.len() as u64 > MAX_EDITOR_BYTES {
        return Err("embedded ordinary editor is too large");
    }
    // The decoder rejects an incomplete stream. A complete stream must also
    // consume the entire embedded payload.
    if decoder.total_in() != compressed.len() as u64 {
        return Err("invalid length of compressed ordinary editor");
    }
    let (len, body) = content
        .split_at_checked(8)
        .ok_or("truncated embedded ordinary editor")?;
    if u64::from_le_bytes(
        len.try_into()
            .map_err(|_| "invalid ordinary editor length")?,
    ) != body.len() as u64
    {
        return Err("invalid embedded ordinary editor length");
    }
    let text = std::str::from_utf8(body).map_err(|_| "invalid text in ordinary editor")?;
    let input = syntax::parse(text)?;
    let mut nested = Remap {
        symbols: remap.symbols,
        seed: remap.seed,
        path: remap.path,
        local: Default::default(),
        positions: Default::default(),
    };
    normalize_input(&mut nested, &input)?;
    nested.remap_typed_tree(&input)?;
    if nested.positions.is_empty() {
        return Ok(());
    }
    let data = apply_edits(body, nested.positions)?;
    let mut enc = DeflateEncoder::new(HEADER.to_vec(), Compression::default());
    enc.write_all(&(data.len() as u64).to_le_bytes())
        .and_then(|()| enc.write_all(&data))
        .map_err(|_| "could not encode ordinary editor")?;
    let encoded = STANDARD.encode(
        enc.finish()
            .map_err(|_| "could not finish ordinary editor")?,
    );
    let mut result = "#base64:".to_string();
    for (i, line) in encoded.as_bytes().chunks(64).enumerate() {
        if i != 0 {
            result.push_str("\r\r\n");
        }
        result.push_str(std::str::from_utf8(line).map_err(|_| "invalid encoded ordinary editor")?);
    }
    remap.replace(slot, result)
}
