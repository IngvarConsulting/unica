//! Designer writes a style value as a namespace-qualified name or a composite ID.
use roxmltree::Node;
use std::borrow::Cow;
use uuid::Uuid;

const UI: &str = "http://v8.1c.ru/8.1/data/ui";
const STYLE: &str = "http://v8.1c.ru/8.1/data/ui/style";
const PALETTE: &str = "http://v8.1c.ru/8.1/data/ui/colors/palette";
const XSI: &str = "http://www.w3.org/2001/XMLSchema-instance";

fn qname<'a, 'i>(node: Node<'a, 'i>, value: &'a str) -> (Option<&'a str>, &'a str) {
    let (prefix, local) = value
        .trim()
        .split_once(':')
        .map_or((None, value.trim()), |(p, l)| (Some(p), l));
    (node.lookup_namespace_uri(prefix), local)
}

fn color_slot(name: &str) -> bool {
    name.eq_ignore_ascii_case("color")
        || name.ends_with("Color")
        || name.ends_with("Clr")
        || matches!(
            name,
            "color"
                | "clr"
                | "bc"
                | "stc"
                | "tc"
                | "tdcb"
                | "tdcc"
                | "tdcd"
                | "tdci"
                | "txtClrH"
                | "txtClrP"
                | "contentCacheItem"
        )
}

fn font_or_border_slot(name: &str) -> bool {
    name.eq_ignore_ascii_case("font")
        || name.eq_ignore_ascii_case("border")
        || name.ends_with("Font")
        || name.ends_with("Fnt")
        || name.ends_with("Border")
        || matches!(name, "fnt" | "brd" | "brdr" | "stf" | "tf")
}

fn value<'a>(node: Node<'a, '_>) -> Option<(Cow<'a, str>, bool)> {
    let ns = node.tag_name().namespace()?;
    let platform = ns == UI
        || ns == "http://v8.1c.ru/8.1/data/core"
        || ns == crate::configuration::CF_MD_NS
        || ns.starts_with("http://v8.1c.ru/8.3/xcf/")
        || ns.starts_with("http://v8.1c.ru/8.2/data/")
        || ns.starts_with("http://v8.1c.ru/8.3/data/")
        || ns.starts_with("http://v8.1c.ru/8.2/managed-application/")
        || ns.starts_with("http://v8.1c.ru/8.3/managed-application/")
        || ns.starts_with(super::super::DATA_COMPOSITION_NAMESPACE);
    if !platform {
        return None;
    }
    let (color, font_or_border) = match node.attribute((XSI, "type")) {
        Some(t) => match qname(node, t) {
            (Some(UI), "Color") => (true, false),
            (Some(UI), "Font" | "Border") => (false, true),
            _ => return None,
        },
        None => (
            color_slot(node.tag_name().name()),
            font_or_border_slot(node.tag_name().name()),
        ),
    };
    if color {
        super::super::scalar_text(node).map(|value| (value, true))
    } else if font_or_border {
        node.attribute("ref")
            .map(|value| (Cow::Borrowed(value), false))
    } else {
        None
    }
}

pub(super) enum StyleReference<'a> {
    Id(Uuid),
    Name(&'a str),
}

pub(super) fn read<R>(
    node: Node<'_, '_>,
    use_reference: impl FnOnce(bool, StyleReference<'_>) -> R,
) -> Option<R> {
    let (raw, color) = value(node)?;
    let text = raw.trim();
    if let Some((space, id)) = text.split_once(':') {
        let palette_space = space.strip_prefix("#@");
        if palette_space.unwrap_or(space).parse::<i32>().is_ok() {
            let palette = palette_space.is_some();
            return (!palette || color)
                .then(|| Uuid::try_parse(id).ok())
                .flatten()
                .map(|id| use_reference(palette, StyleReference::Id(id)));
        }
    }
    let (ns, local) = qname(node, text);
    match ns {
        Some(STYLE) => Some(use_reference(false, StyleReference::Name(local))),
        Some(PALETTE) if color => Some(use_reference(true, StyleReference::Name(local))),
        _ => None,
    }
}

pub(super) fn blocks(node: Node<'_, '_>, name: &str, uuid: Uuid, palette: bool) -> bool {
    read(node, |is_palette, value| {
        is_palette == palette
            && match value {
                StyleReference::Id(id) => id == uuid,
                StyleReference::Name(local) => local == name,
            }
    })
    .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn color_text_and_font_or_border_attributes_resolve_the_in_scope_namespace() {
        let id = Uuid::parse_str("c3882a07-8ed1-4ef1-843c-29fff9b1887d").unwrap();
        let xml = format!(
            r#"<Form xmlns="http://v8.1c.ru/8.3/xcf/logform" xmlns:s="{STYLE}" xmlns:p="{PALETTE}" xmlns:xsi="{XSI}" xmlns:ui="{UI}" xmlns:xs="http://www.w3.org/2001/XMLSchema">
            <Font ref="s:Probe"/><TitleBorder ref="0:{id}"/>
            <TextColor>s:probe</TextColor><BackColor>p:prObe</BackColor>
            <TextColor>s:Pr<!-- literal -->obe</TextColor><BackColor>0:{id}</BackColor>
            <Value xsi:type="ui:Color">p:Probe</Value><BackColor>#@0:{id}</BackColor>
            <TextColor xmlns:s="urn:unrelated">s:Probe</TextColor><Font ref="p:Probe"/>
            <Title>s:Probe</Title><Value xsi:type="xs:string">s:Probe</Value>
            <BackColor xsi:type="xs:string">0:{id}</BackColor><TextColor>s:ProbeArchive</TextColor>
            <TextColor xmlns="urn:unrelated">s:Probe</TextColor></Form>"#
        );
        let doc = roxmltree::Document::parse(&xml).unwrap();
        for (palette, expected) in [
            (
                false,
                &["Font", "TitleBorder", "TextColor", "BackColor"][..],
            ),
            (true, &["Value", "BackColor"][..]),
        ] {
            let actual: Vec<_> = doc
                .descendants()
                .filter(|n| n.is_element() && blocks(*n, "Probe", id, palette))
                .map(|n| n.tag_name().name())
                .collect();
            assert_eq!(actual, expected);
        }
    }
}
