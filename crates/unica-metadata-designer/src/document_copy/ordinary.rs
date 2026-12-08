//! Ordinary form v27, as produced by Designer. The form contains three
//! different identity spaces: document types, data bindings, and local UI
//! commands. Only their structural slots are eligible for replacing bytes.
mod editor;
mod syntax;

use super::{seeded_uuid, Symbols};
use std::collections::{BTreeMap, BTreeSet};
use syntax::Value;
use uuid::Uuid;

const COMMAND_BAR: &str = "e69bf21d-97b2-4f37-86db-675aea9ec2cb";
const DOCUMENT_LAYOUT: &str = "09ccdc77-ea1a-4a6d-ab1c-3435eada2433";
const TABLE_FIELD: &str = "ea83fe3a-ac3c-4cce-8045-3dddf35b28b1";
const TABLE_COLUMN: &str = "c2cf1953-2796-4fe2-b78c-ff84140b124e";
const COMMAND_GROUP: &str = "b78f2e80-ec68-11d4-9dcf-0050bae2bc79";
const STANDARD_SOURCE: &str = "9d0a2e40-b978-11d4-84b6-008048da06df";

fn word(v: &Value<'_>) -> Result<Uuid, &'static str> {
    v.raw()
        .filter(|s| s.len() == 36)
        .and_then(|s| Uuid::parse_str(s).ok())
        .ok_or("invalid ordinary form UUID")
}

fn counted<'a, 'i>(record: &'a Value<'i>) -> Result<&'a [Value<'i>], &'static str> {
    let (count, items) = record
        .list()?
        .split_first()
        .ok_or("missing ordinary form count")?;
    if count.number()? != items.len() {
        return Err("ordinary form record count does not match");
    }
    Ok(items)
}

struct Remap<'a> {
    symbols: &'a Symbols,
    seed: &'a str,
    path: &'a str,
    local: BTreeMap<Uuid, String>,
    positions: BTreeMap<usize, (usize, String)>,
}

impl Remap<'_> {
    fn replace(&mut self, slot: &Value<'_>, value: String) -> Result<(), &'static str> {
        let range = slot.range().ok_or("invalid ordinary form edit slot")?;
        if self
            .positions
            .insert(range.start, (range.end, value))
            .is_some()
        {
            return Err("ambiguous ordinary form edit slot");
        }
        Ok(())
    }

    fn types(&mut self, node: &Value<'_>) -> Result<(), &'static str> {
        let Value::List(fields) = node else {
            return Ok(());
        };
        if fields.first().and_then(Value::raw) != Some("\"Pattern\"") {
            return Ok(());
        }
        for value in &fields[1..] {
            let entry = value.list()?;
            if entry.first().and_then(Value::raw) == Some("\"#\"") {
                let [_, slot] = entry else {
                    return Err("invalid ordinary form type reference");
                };
                let id = word(slot)?;
                if self.symbols.type_ids.contains(&id) {
                    self.replace(slot, self.symbols.ids[&id].clone())?;
                }
            }
        }
        Ok(())
    }

    fn binding(&mut self, slot: &Value<'_>) -> Result<(), &'static str> {
        let items = slot.list()?;
        if let [tag, id] = items {
            if tag.raw() == Some("0") {
                let uuid = word(id)?;
                if let Some(value) = self.symbols.ids.get(&uuid) {
                    self.replace(id, value.clone())?;
                }
            }
        }
        Ok(())
    }

    fn declare_local(&mut self, slot: &Value<'_>) -> Result<Uuid, &'static str> {
        let id = word(slot)?;
        let new = seeded_uuid(&format!(
            "ordinary-form-command\0{}\0{}\0{id}",
            self.seed, self.path
        ));
        if id.is_nil()
            || self.symbols.ids.contains_key(&id)
            || self.local.insert(id, new.clone()).is_some()
        {
            return Err("duplicate ordinary form local identity");
        }
        self.replace(slot, new)?;
        Ok(id)
    }

    fn command_bar(&mut self, panel: &Value<'_>) -> Result<(), &'static str> {
        if panel.at(&[8])?.raw() != Some(COMMAND_GROUP) || panel.at(&[9])?.raw() != Some("4") {
            return Err("unsupported ordinary form command bar");
        }
        let commands = panel.at(&[7])?;
        if commands.at(&[0])?.raw() != Some("5") {
            return Err("unsupported ordinary form command definitions");
        }
        let count = commands.at(&[4])?.number()?;
        let rest = commands
            .list()?
            .get(5..)
            .ok_or("missing command declarations")?;
        let (defs, groups) = rest
            .split_at_checked(count)
            .ok_or("invalid ordinary form command count")?;
        let mut declared = BTreeSet::new();
        for def in defs {
            if def.at(&[0])?.raw() != Some("8") || def.at(&[2])?.raw() != Some("1") {
                return Err("unknown ordinary form command declaration");
            }
            word(def.at(&[3])?)?;
            declared.insert(self.declare_local(def.at(&[1])?)?);
        }
        let (group_count, groups) = groups
            .split_first()
            .ok_or("missing ordinary form command groups")?;
        if group_count.number()? != groups.len() {
            return Err("invalid ordinary form command group count");
        }
        for group in groups {
            if group.at(&[0])?.raw() != Some("5") || group.at(&[1])?.raw() != Some(COMMAND_GROUP) {
                return Err("unknown ordinary form command group");
            }
            let uses = group.at(&[4])?.number()?;
            let entries = &group.list()?[5..];
            let pairs = entries
                .get(..uses.checked_mul(2).ok_or("invalid command uses")?)
                .ok_or("incomplete command uses")?;
            for [command, presentation] in pairs.as_chunks::<2>().0 {
                let id = word(command)?;
                if !declared.contains(&id) || presentation.at(&[0])?.raw() != Some("8") {
                    return Err("unresolved local command");
                }
                self.replace(command, self.local[&id].clone())?;
            }
        }
        match panel.at(&[11])?.raw() {
            Some("1") => {
                self.declare_local(panel.at(&[10])?)?;
            }
            Some("0") if panel.at(&[10])?.raw() == Some(STANDARD_SOURCE) => {}
            _ => return Err("unknown ordinary form command source"),
        }
        Ok(())
    }

    fn apply(&mut self, form: &Value<'_>) -> Result<(), &'static str> {
        if form.at(&[0])?.raw() != Some("27") || form.at(&[1, 0])?.raw() != Some("18") {
            return Err("unsupported ordinary form version");
        }
        let layout = form.at(&[1])?;
        if layout.list()?.len() == 14 && layout.at(&[2, 0])?.raw() == Some(DOCUMENT_LAYOUT) {
            let revision = layout.at(&[10])?;
            let next = revision
                .number()?
                .checked_add(1)
                .ok_or("ordinary form revision overflow")?;
            self.replace(revision, next.to_string())?;
        }
        for control in counted(form.at(&[1, 2, 2])?)? {
            match control.at(&[0])?.raw() {
                Some(editor::INPUT_FIELD) => editor::normalize_input(self, control.at(&[2])?)?,
                Some(COMMAND_BAR) => self.command_bar(control.at(&[2, 1])?)?,
                Some(TABLE_FIELD) => {
                    let cols = counted(control.at(&[2, 2, 1, 23])?)?;
                    for col in cols {
                        if col.at(&[0])?.raw() != Some(TABLE_COLUMN) {
                            return Err("unknown ordinary form column");
                        }
                        self.binding(col.at(&[1, 1, 2])?)?;
                        editor::column(self, col)?;
                    }
                }
                _ => {
                    // Other controls retain their payload. The typed pattern visitor and
                    // the final unclassified-identity check still inspect these subtrees.
                    word(control.at(&[0])?)?;
                }
            }
        }
        for binding in counted(form.at(&[2, 3])?)? {
            let path = counted(binding.at(&[1])?)?;
            for segment in path {
                self.binding(segment)?;
            }
        }
        self.remap_typed_tree(form)
    }

    fn remap_typed_tree(&mut self, form: &Value<'_>) -> Result<(), &'static str> {
        form.visit(&mut |node| self.types(node))?;
        // A new version can introduce another kind of data binding. A known
        // owned UUID in an unclassified atom must not silently point back.
        form.visit(&mut |node| {
            if let Ok(uuid) = word(node) {
                if (self.symbols.ids.contains_key(&uuid) || self.local.contains_key(&uuid))
                    && node
                        .range()
                        .is_some_and(|r| !self.positions.contains_key(&r.start))
                {
                    return Err("unclassified owned identity in ordinary form");
                }
            }
            Ok(())
        })
    }
}

pub(super) fn copy(
    mut bytes: Vec<u8>,
    symbols: &Symbols,
    seed: &str,
    path: &str,
) -> Result<Vec<u8>, &'static str> {
    let streams = unica_source_designer::v8_container::streams::writable_streams(&bytes)?;
    let body = streams.get("form").ok_or("missing ordinary form stream")?;
    if streams
        .keys()
        .any(|name| name != "form" && name != "module")
    {
        return Err("unknown ordinary form stream");
    }
    let text = body.read(&bytes)?;
    let form =
        syntax::parse(std::str::from_utf8(&text).map_err(|_| "invalid ordinary form text")?)?;
    let mut remap = Remap {
        symbols,
        seed,
        path,
        local: BTreeMap::new(),
        positions: BTreeMap::new(),
    };
    remap.apply(&form)?;
    let edited = apply_edits(&text, remap.positions)?;
    body.overwrite(&mut bytes, &edited)?;
    Ok(bytes)
}

fn apply_edits(
    text: &[u8],
    edits: BTreeMap<usize, (usize, String)>,
) -> Result<Vec<u8>, &'static str> {
    let mut result = Vec::with_capacity(text.len());
    let mut offset = 0;
    for (start, (end, replacement)) in edits {
        result.extend_from_slice(text.get(offset..start).ok_or("overlapping form changes")?);
        result.extend_from_slice(replacement.as_bytes());
        offset = end;
    }
    result.extend_from_slice(text.get(offset..).ok_or("invalid form range")?);
    Ok(result)
}

#[cfg(test)]
mod tests;
