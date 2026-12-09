//! Designer stores XDTO references under the namespace URI of the package.
use crate::configuration::{CF_MD_NS, CF_XR_NS};
use roxmltree::Node;
use std::path::Path;
use unica_xml_format::read::parse_metadata_image;

const XDTO_NS: &str = "http://v8.1c.ru/8.1/xdto";
const XSI_NS: &str = "http://www.w3.org/2001/XMLSchema-instance";
const XS_NS: &str = "http://www.w3.org/2001/XMLSchema";

fn direct<'a>(node: Node<'a, 'a>, local: &str) -> Option<Node<'a, 'a>> {
    let mut children = node
        .children()
        .filter(|n| n.has_tag_name((CF_MD_NS, local)));
    let child = children.next()?;
    children.next().is_none().then_some(child)
}

fn scalar(node: Node<'_, '_>) -> Option<String> {
    (!node.children().any(|n| n.is_element())).then(|| {
        node.children()
            .filter(Node::is_text)
            .filter_map(|n| n.text())
            .collect::<String>()
    })
}

pub(crate) fn package_namespace(bytes: &[u8], name: &str) -> Result<String, String> {
    let (_, doc) = parse_metadata_image(bytes)?;
    let root = doc.root_element();
    let properties = root
        .has_tag_name((CF_MD_NS, "MetaDataObject"))
        .then_some(root)
        .and_then(|root| direct(root, "XDTOPackage"))
        .and_then(|package| direct(package, "Properties"))
        .filter(|props| direct(*props, "Name").and_then(scalar).as_deref() == Some(name))
        .ok_or_else(|| format!("cannot identify XDTOPackage.{name}"))?;
    direct(properties, "Namespace")
        .and_then(scalar)
        .map(|value| value.trim().to_owned())
        .filter(|ns| !ns.is_empty())
        .ok_or_else(|| format!("XDTOPackage.{name} has no unambiguous Namespace"))
}

fn uses_qname(node: Node<'_, '_>, raw: &str, namespace: &str) -> bool {
    let raw = raw.trim();
    let (prefix, local) = raw
        .split_once(':')
        .map_or((None, raw), |(p, l)| (Some(p), l));
    !local.is_empty()
        && !local.contains(':')
        && node.lookup_namespace_uri(prefix) == Some(namespace)
}

fn package_reference(
    bytes: &[u8],
    namespace: &str,
    own: bool,
) -> Result<Option<&'static str>, String> {
    let (_, doc) = parse_metadata_image(bytes)?;
    let root = doc.root_element();
    let declared = root
        .attribute("targetNamespace")
        .map(str::trim)
        .filter(|value| !value.is_empty() && root.has_tag_name((XDTO_NS, "package")))
        .ok_or("expected an XDTO package with a targetNamespace")?;
    if own {
        return if declared == namespace {
            Ok(None)
        } else {
            Err("package targetNamespace differs from the descriptor Namespace".into())
        };
    }
    if declared == namespace {
        return Ok(Some("targetNamespace"));
    }
    for node in root
        .descendants()
        .filter(|n| n.is_element() && n.tag_name().namespace() == Some(XDTO_NS))
    {
        let attrs: &[&str] = match node.tag_name().name() {
            "import"
                if node.parent_element() == Some(root)
                    && node.attribute("namespace").map(str::trim) == Some(namespace) =>
            {
                return Ok(Some("import"));
            }
            "property" => &["type", "ref"],
            "objectType" => &["base"],
            "valueType" | "typeDef" => {
                if node.attribute("memberTypes").is_some_and(|members| {
                    members
                        .split_ascii_whitespace()
                        .any(|member| uses_qname(node, member, namespace))
                }) {
                    return Ok(Some("memberTypes"));
                }
                &["base", "itemType"]
            }
            _ => continue,
        };
        if attrs.iter().any(|attr| {
            node.attribute(*attr)
                .is_some_and(|raw| uses_qname(node, raw, namespace))
        }) {
            return Ok(Some("QName"));
        }
    }
    Ok(None)
}

// Match direct children all the way to the metadata document root. A field
// with the same local name in a different part of the descriptor is data.
fn web_property_owner(node: Node<'_, '_>, mut chain: &[(&str, &str)]) -> bool {
    let mut current = node;
    while let Some((tag, tail)) = chain.split_first() {
        let Some(parent) = current.parent_element().filter(|n| n.has_tag_name(*tag)) else {
            return false;
        };
        current = parent;
        chain = tail;
    }
    current.parent_element().is_some_and(|n| {
        n == node.document().root_element() && n.has_tag_name((CF_MD_NS, "MetaDataObject"))
    })
}

fn web_references(
    bytes: &[u8],
    namespace: &str,
    owner: &str,
    set: &str,
) -> Result<Vec<String>, String> {
    let (_, doc) = parse_metadata_image(bytes)?;
    let mut refs = Vec::new();
    for n in doc.descendants().filter(Node::is_element) {
        let tag = n.tag_name();
        let property = match (tag.namespace(), tag.name()) {
            (Some(CF_XR_NS), "Value")
                if web_property_owner(
                    n,
                    &[
                        (CF_XR_NS, "Item"),
                        (CF_MD_NS, "XDTOPackages"),
                        (CF_MD_NS, "Properties"),
                        (CF_MD_NS, "WebService"),
                    ],
                ) && n.attribute((XSI_NS, "type")).is_some_and(|raw| {
                    raw.trim().rsplit(':').next() == Some("string") && uses_qname(n, raw, XS_NS)
                }) && scalar(n).is_some_and(|s| s.trim() == namespace) =>
            {
                "XDTOPackages"
            }
            (Some(CF_MD_NS), "XDTOReturningValueType" | "XDTOValueType") => {
                let owner_path: &[(&str, &str)] = if tag.name() == "XDTOValueType" {
                    &[
                        (CF_MD_NS, "Properties"),
                        (CF_MD_NS, "Parameter"),
                        (CF_MD_NS, "ChildObjects"),
                        (CF_MD_NS, "Operation"),
                        (CF_MD_NS, "ChildObjects"),
                        (CF_MD_NS, "WebService"),
                    ]
                } else {
                    &[
                        (CF_MD_NS, "Properties"),
                        (CF_MD_NS, "Operation"),
                        (CF_MD_NS, "ChildObjects"),
                        (CF_MD_NS, "WebService"),
                    ]
                };
                if !web_property_owner(n, owner_path)
                    || !scalar(n).is_some_and(|s| uses_qname(n, &s, namespace))
                {
                    continue;
                }
                tag.name()
            }
            _ => continue,
        };
        let at = crate::remove::nested_referrer(set, owner, n);
        let entry = format!("`{at}` → {property}");
        if !refs.contains(&entry) {
            refs.push(entry);
        }
    }
    Ok(refs)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Input {
    SelectedBody,
    OtherBody,
    Descriptor,
    WebService,
}

impl Input {
    pub(crate) fn classify(path: &Path, selected: &str) -> Result<Option<Self>, &'static str> {
        let mut parts = path.iter();
        let Some(dir) = parts.next().and_then(|part| part.to_str()) else {
            return Ok(None);
        };
        let package = dir.eq_ignore_ascii_case("XDTOPackages");
        if !package && !dir.eq_ignore_ascii_case("WebServices") {
            return Ok(None);
        }
        let (Some(owner), third, fourth, None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Ok(None);
        };
        let body = package
            && third.is_some_and(|part| part.eq_ignore_ascii_case("Ext"))
            && fourth.is_some_and(|part| part.eq_ignore_ascii_case("Package.bin"));
        let descriptor = third.is_none()
            && path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("xml"));
        if !body && !descriptor {
            return Ok(None);
        }
        let canonical_dir = if package {
            "XDTOPackages"
        } else {
            "WebServices"
        };
        if dir != canonical_dir
            || (body && !path.ends_with("Ext/Package.bin"))
            || (descriptor && path.extension().is_some_and(|ext| ext != "xml"))
        {
            return Err("XDTO reference input has a noncanonical Designer path");
        }
        Ok(if body {
            Some(if owner == selected {
                Self::SelectedBody
            } else {
                Self::OtherBody
            })
        } else if !package {
            Some(Self::WebService)
        } else if path.file_stem().is_some_and(|stem| stem == selected) {
            None
        } else {
            Some(Self::Descriptor)
        })
    }

    pub(crate) fn references(
        self,
        path: &Path,
        bytes: &[u8],
        namespace: &str,
        set: &str,
    ) -> Result<Vec<String>, String> {
        let (owner, _) = crate::remove::meta_remove_referrer(path);
        let property = match self {
            Self::SelectedBody | Self::OtherBody => {
                package_reference(bytes, namespace, self == Self::SelectedBody)?
            }
            Self::Descriptor => {
                let other = path
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                    .unwrap_or_default();
                (package_namespace(bytes, other)? == namespace).then_some("Namespace")
            }
            Self::WebService => return web_references(bytes, namespace, &owner, set),
        };
        Ok(property
            .into_iter()
            .map(|prop| format!("`{set}:{owner}` → {prop}"))
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn xdto_remove_requires_one_namespace_matching_the_body() {
        let descriptor = |fields: &str| {
            format!(
                r#"<MetaDataObject xmlns="{CF_MD_NS}"><XDTOPackage><Properties><Name>Orders</Name>{fields}</Properties></XDTOPackage></MetaDataObject>"#
            )
        };
        for fields in [
            "",
            "<Namespace>urn:one</Namespace><Namespace>urn:two</Namespace>",
            "<Namespace><Name>urn:one</Name></Namespace>",
        ] {
            assert!(package_namespace(descriptor(fields).as_bytes(), "Orders").is_err());
        }
        let ns = package_namespace(
            descriptor("<Namespace>urn:<!--ignore-->one</Namespace>").as_bytes(),
            "Orders",
        )
        .unwrap();
        let body = format!(r#"<package xmlns="{XDTO_NS}" targetNamespace="urn:one"/>"#);
        assert!(
            package_reference(body.as_bytes(), &ns, true)
                .unwrap()
                .is_none()
        );
        assert!(package_reference(body.as_bytes(), "urn:other", true).is_err());
        assert_eq!(
            package_reference(body.as_bytes(), &ns, false).unwrap(),
            Some("targetNamespace")
        );
        let importing = format!(
            r#"<package xmlns="{XDTO_NS}" targetNamespace=" urn:two "><import namespace=" urn:one "/></package>"#
        );
        assert_eq!(
            package_reference(importing.as_bytes(), &ns, false).unwrap(),
            Some("import")
        );
    }

    #[test]
    fn xdto_remove_checks_list_items_and_each_member_of_a_union() {
        let package = |child: &str| {
            format!(
                r#"<s:package xmlns:s="{XDTO_NS}" xmlns="urn:removed" xmlns:k="urn:keep" targetNamespace="urn:neighbor">{child}</s:package>"#
            )
        };
        for (entry, property) in [
            (
                r#"<s:valueType name="Codes" variety="List" itemType="Code"/>"#,
                "QName",
            ),
            (
                r#"<s:valueType name="Values" variety="Union" memberTypes="k:First&#x9;Second k:Third"/>"#,
                "memberTypes",
            ),
            (
                r#"<s:valueType name="Nested"><s:typeDef variety="List" itemType="Code"/></s:valueType>"#,
                "QName",
            ),
            (
                r#"<s:valueType name="Nested"><s:typeDef memberTypes="k:First Second"/></s:valueType>"#,
                "memberTypes",
            ),
        ] {
            assert_eq!(
                package_reference(package(entry).as_bytes(), "urn:removed", false).unwrap(),
                Some(property)
            );
        }
        let control =
            package(r#"<s:valueType xmlns="urn:keep" name="Other" memberTypes="One k:Two"/>"#);
        assert!(
            package_reference(control.as_bytes(), "urn:removed", false)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn xdto_remove_resolves_web_service_qnames_and_ignores_unused_bindings() {
        let doc = format!(
            r#"<MetaDataObject xmlns="{CF_MD_NS}" xmlns:x="urn:one"><WebService><Properties><Comment>urn:one</Comment></Properties><ChildObjects>
        <Operation><Properties><Name>Read</Name><XDTOReturningValueType>x:Result</XDTOReturningValueType></Properties><ChildObjects>
        <Parameter><Properties><Name>Input</Name><XDTOValueType>x:Request</XDTOValueType></Properties></Parameter></ChildObjects></Operation>
        </ChildObjects></WebService></MetaDataObject>"#
        );
        let refs = web_references(doc.as_bytes(), "urn:one", "WebService.Orders", "main").unwrap();
        assert_eq!(refs.len(), 2);
        assert!(refs[0].ends_with("XDTOReturningValueType"));
        assert!(refs[1].ends_with("XDTOValueType"));
        assert!(
            web_references(
                doc.replace("x:Result", "String")
                    .replace("x:Request", "String")
                    .as_bytes(),
                "urn:one",
                "WebService.Orders",
                "main"
            )
            .unwrap()
            .is_empty()
        );
    }
}
