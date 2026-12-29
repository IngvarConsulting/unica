use std::path::Path;

use unica_source_contract::debug_source::DebugServerUrl;

/// Scope understood by the pinned runner's scoped YAxUnit command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum YaxunitScope {
    All,
    Module(String),
    Procedure { module: String, name: String },
    Rerun(Vec<String>),
}

/// Builds a runner request from named selectors. No connection strings or
/// caller-supplied CLI switches cross this boundary.
pub fn yaxunit_argv(
    config: &Path,
    infobase: &str,
    source_set: &str,
    scope: &YaxunitScope,
    debug: Option<&DebugServerUrl>,
) -> Result<Vec<String>, &'static str> {
    if !identifier(infobase) || !identifier(source_set) {
        return Err("YAxUnit requires a named infobase and source set");
    }
    let mut args = vec![
        "--config".into(),
        config
            .to_str()
            .ok_or("YAxUnit requires a UTF-8 project path")?
            .into(),
        "--infobase".into(),
        infobase.into(),
        "--json-message".into(),
        "test".into(),
        "yaxunit".into(),
        "--full".into(),
        "--source-set".into(),
        source_set.into(),
    ];
    if let Some(debug) = debug {
        args.extend(["--debug".into(), debug.to_string()]);
    }
    match scope {
        YaxunitScope::All => args.push("all".into()),
        YaxunitScope::Module(module) if identifier(module) => {
            args.extend(["module".into(), module.clone()]);
        }
        YaxunitScope::Procedure { module, name } if identifier(module) && identifier(name) => {
            args.extend(["procedure".into(), module.clone(), name.clone()]);
        }
        YaxunitScope::Rerun(tests)
            if !tests.is_empty() && tests.iter().all(|test| test_id(test)) =>
        {
            args.push("rerun".into());
            for test in tests {
                args.extend(["--test".into(), test.clone()]);
            }
        }
        _ => return Err("YAxUnit requires valid module, procedure or failed test identifiers"),
    }
    Ok(args)
}

fn identifier(value: &str) -> bool {
    let mut chars = value.chars();
    chars
        .next()
        .is_some_and(|first| first == '_' || first.is_alphabetic())
        && chars.all(|ch| ch == '_' || ch == '-' || ch.is_alphanumeric())
}

fn test_id(value: &str) -> bool {
    let mut parts = value.split('.');
    matches!((parts.next(), parts.next(), parts.next(), parts.next()),
        (Some(module), Some(method), context, None)
            if identifier(module) && identifier(method) && context.is_none_or(identifier))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_the_named_target_debug_endpoint_and_native_method() {
        let debug = DebugServerUrl::parse("http://127.0.0.1:1550").unwrap();
        let args = yaxunit_argv(
            Path::new("v8project.yaml"),
            "qa",
            "Tests",
            &YaxunitScope::Procedure {
                module: "Проверка".into(),
                name: "Выполняется".into(),
            },
            Some(&debug),
        )
        .unwrap();
        assert_eq!(
            args,
            [
                "--config",
                "v8project.yaml",
                "--infobase",
                "qa",
                "--json-message",
                "test",
                "yaxunit",
                "--full",
                "--source-set",
                "Tests",
                "--debug",
                "http://127.0.0.1:1550",
                "procedure",
                "Проверка",
                "Выполняется",
            ]
        );
    }

    #[test]
    fn refuses_direct_connections_and_repeats_each_test_selector() {
        let config = Path::new("v8project.yaml");
        assert!(yaxunit_argv(config, "File=demo", "Tests", &YaxunitScope::All, None).is_err());
        let args = yaxunit_argv(
            config,
            "qa",
            "Tests",
            &YaxunitScope::Rerun(vec![
                "Первый.Проверка.Сервер".into(),
                "Второй.Ошибка".into(),
            ]),
            None,
        )
        .unwrap();
        assert_eq!(
            &args[10..],
            [
                "rerun",
                "--test",
                "Первый.Проверка.Сервер",
                "--test",
                "Второй.Ошибка"
            ]
        );
        assert!(yaxunit_argv(
            config,
            "qa",
            "Tests",
            &YaxunitScope::Rerun(vec!["--debug".into()]),
            None
        )
        .is_err());
    }
}
