use serde_json::{json, Map, Value};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Component {
    Vanessa,
    Yaxunit,
    Runner,
    Analyzer,
}

pub struct FrameworkPin {
    pub tag: &'static str,
    pub asset: &'static str,
    pub asset_sha256: &'static str,
    pub artifact_sha256: &'static str,
    pub suffix: &'static str,
}

impl Component {
    pub const ALL: [Self; 4] = [Self::Vanessa, Self::Yaxunit, Self::Runner, Self::Analyzer];

    pub const fn name(self) -> &'static str {
        match self {
            Self::Vanessa => "vanessa",
            Self::Yaxunit => "yaxunit",
            Self::Runner => "v8-runner",
            Self::Analyzer => "bsl-analyzer",
        }
    }

    pub fn named(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|component| component.name() == name)
    }

    pub const fn framework(self) -> Option<FrameworkPin> {
        match self {
            Self::Vanessa => Some(FrameworkPin {
                tag: "1.2.043.1",
                asset: "vanessa-automation-single.1.2.043.1.zip",
                asset_sha256: "4ba7dd9dca006b92084a09bbc0a22351988cf466ff48c63af5456dad03f7e0f0",
                artifact_sha256: "d0ab6fa4df0e10082caeb1a9951f9ec1803d334cec6daef521fc52d315c0cec2",
                suffix: "epf",
            }),
            Self::Yaxunit => Some(FrameworkPin {
                tag: "25.12",
                asset: "YAxUnit-25.12.cfe",
                asset_sha256: "805a2277c997a3c24be0b0d080696479e91e4a15ed7e27aaf3991a7346522d70",
                artifact_sha256: "805a2277c997a3c24be0b0d080696479e91e4a15ed7e27aaf3991a7346522d70",
                suffix: "cfe",
            }),
            Self::Runner | Self::Analyzer => None,
        }
    }
}

pub const INSTALL_TOOL: &str = "unica.dependencies.install";

pub fn components_input() -> Value {
    json!({
        "type": "array",
        "minItems": 1,
        "maxItems": Component::ALL.len(),
        "uniqueItems": true,
        "items": {"type": "string", "enum": Component::ALL.map(Component::name)},
        "description": "One or more component IDs. Unica selects each version and checksum."
    })
}

pub fn parse_request(args: &Map<String, Value>) -> Result<Vec<Component>, &'static str> {
    let items = args
        .get("components")
        .and_then(Value::as_array)
        .filter(|items| !items.is_empty() && items.len() <= Component::ALL.len())
        .filter(|_| args.len() == 1)
        .ok_or("pass a nonempty list of component identifiers in components")?;
    let mut selected = Vec::with_capacity(items.len());
    for item in items {
        let component = item
            .as_str()
            .and_then(Component::named)
            .ok_or("components must name supported dependencies")?;
        if selected.contains(&component) {
            return Err("components must not repeat a dependency");
        }
        selected.push(component);
    }
    Ok(selected)
}

pub fn install_action(component: Component) -> Value {
    json!({
        "tool": INSTALL_TOOL,
        "args": {"components": [component.name()]},
        "reason": format!("Install the pinned {} dependency", component.name())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_requires_unique_closed_component_ids() {
        let accepted = json!({"components":["vanessa","yaxunit","v8-runner","bsl-analyzer"]});
        assert_eq!(
            parse_request(accepted.as_object().unwrap()).unwrap(),
            Component::ALL
        );
        for invalid in [
            json!({}),
            json!({"components":[]}),
            json!({"components":["vanessa","vanessa"]}),
            json!({"components":["latest"]}),
            json!({"components":["yaxunit"],"version":"25.12"}),
            json!({"components":["https://example.invalid/tool"]}),
        ] {
            assert!(
                parse_request(invalid.as_object().unwrap()).is_err(),
                "{invalid}"
            );
        }
    }
}
