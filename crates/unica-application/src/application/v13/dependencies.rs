use serde_json::{json, Map, Value};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Component {
    Vanessa,
    Yaxunit,
    Runner,
    Analyzer,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FrameworkPin {
    pub tag: &'static str,
    pub asset: &'static str,
    pub asset_sha256: &'static str,
    pub artifact_sha256: &'static str,
    pub suffix: &'static str,
}

const DEFAULT_YAXUNIT_PIN: FrameworkPin = FrameworkPin {
    tag: "25.12",
    asset: "YAxUnit-25.12.cfe",
    asset_sha256: "805a2277c997a3c24be0b0d080696479e91e4a15ed7e27aaf3991a7346522d70",
    artifact_sha256: "805a2277c997a3c24be0b0d080696479e91e4a15ed7e27aaf3991a7346522d70",
    suffix: "cfe",
};

const YAXUNIT_PINS: &[FrameworkPin] = &[
    DEFAULT_YAXUNIT_PIN,
    FrameworkPin {
        tag: "25.04",
        asset: "YAxUnit-25.04.cfe",
        asset_sha256: "b41de0fab1716258c7cd79aef09ebeedc4a1f4454f2c6fbca9c7ab666fa2dd69",
        artifact_sha256: "b41de0fab1716258c7cd79aef09ebeedc4a1f4454f2c6fbca9c7ab666fa2dd69",
        suffix: "cfe",
    },
];

#[derive(Debug, Eq, PartialEq)]
pub struct RequestedDependency {
    pub component: Component,
    pub pin: Option<FrameworkPin>,
}

#[derive(Debug)]
pub enum InstallRequestError {
    BadComponents(&'static str),
    BadVersion,
    UnsupportedVersionSelection,
    PinUnavailable,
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
            Self::Yaxunit => Some(DEFAULT_YAXUNIT_PIN),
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

pub fn parse_request(
    args: &Map<String, Value>,
) -> Result<Vec<RequestedDependency>, InstallRequestError> {
    use InstallRequestError::*;

    let items = args
        .get("components")
        .and_then(Value::as_array)
        .filter(|items| !items.is_empty() && items.len() <= Component::ALL.len())
        .filter(|_| {
            args.keys()
                .all(|key| matches!(key.as_str(), "components" | "version"))
        })
        .ok_or(BadComponents(
            "pass a nonempty list of component identifiers in components",
        ))?;
    let mut selected = Vec::with_capacity(items.len());
    for item in items {
        let component = item
            .as_str()
            .and_then(Component::named)
            .ok_or(BadComponents("components must name supported dependencies"))?;
        if selected.contains(&component) {
            return Err(BadComponents("components must not repeat a dependency"));
        }
        selected.push(component);
    }

    if let Some(version) = args.get("version") {
        let version = version.as_str().ok_or(BadVersion)?;
        if selected.as_slice() != [Component::Yaxunit] {
            return Err(UnsupportedVersionSelection);
        }
        let pin = YAXUNIT_PINS
            .iter()
            .copied()
            .find(|pin| pin.tag == version)
            .ok_or(PinUnavailable)?;
        return Ok(vec![RequestedDependency {
            component: Component::Yaxunit,
            pin: Some(pin),
        }]);
    }
    Ok(selected
        .into_iter()
        .map(|component| RequestedDependency {
            component,
            pin: component.framework(),
        })
        .collect())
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

    /// rule: CTR.WIRE.DEPENDENCY-INSTALL
    #[test]
    fn exact_yaxunit_version_selects_its_confirmed_pin() {
        let parse = |arguments: Value| parse_request(arguments.as_object().unwrap()).unwrap();
        let default = parse(json!({"components":["yaxunit"]}));
        let current = parse(json!({"components":["yaxunit"],"version":"25.12"}));
        assert_eq!(current, default);
        let previous = parse(json!({"components":["yaxunit"],"version":"25.04"}));
        let previous = previous[0].pin.unwrap();
        assert_eq!(previous.tag, "25.04");
        assert_eq!(previous.asset, "YAxUnit-25.04.cfe");
        assert_ne!(
            previous.artifact_sha256,
            current[0].pin.unwrap().artifact_sha256
        );
    }

    #[test]
    fn install_requires_unique_closed_component_ids() {
        let accepted = json!({"components":["vanessa","yaxunit","v8-runner","bsl-analyzer"]});
        assert_eq!(
            parse_request(accepted.as_object().unwrap())
                .unwrap()
                .into_iter()
                .map(|dependency| dependency.component)
                .collect::<Vec<_>>(),
            Component::ALL
        );
        for invalid in [
            json!({}),
            json!({"components":[]}),
            json!({"components":["vanessa","vanessa"]}),
            json!({"components":["latest"]}),
            json!({"components":["yaxunit"],"url":"https://example.invalid/tool"}),
            json!({"components":["https://example.invalid/tool"]}),
        ] {
            assert!(
                parse_request(invalid.as_object().unwrap()).is_err(),
                "{invalid}"
            );
        }
    }
}
