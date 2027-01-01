//! Перевод логического адреса метода в личность узла графа и обратно.
//!
//! Анализатор называет метод не адресом Unica, а своей личностью. Замеры
//! 12.12.2026 и 22.12.2026 на `bsl-analyzer 0.4.8`:
//!
//! | Где метод | Адрес Unica | Личность анализатора |
//! |---|---|---|
//! | общий модуль | `main:CommonModule.Общий.Method.Утилита` | `method/common/Общий/Утилита` |
//! | модуль объекта | `main:Catalog.Валюты.Module.Object.Method.ПриЗаписи` | `method/object/Catalog/Валюты/ПриЗаписи` |
//! | модуль менеджера | `main:Catalog.Валюты.Module.Manager.Method.Одноимённый` | `method/manager/Catalog/Валюты/Одноимённый` |
//! | модуль формы | `main:Catalog.Валюты.Form.Форма.Module.Form.Method.ПриОткрытии` | `method/file/…/Module.bsl::ПриОткрытии` |
//! | набор записей регистра | `main:InformationRegister.Курсы.Module.RecordSet.Method.ПриЗаписи` | `method/recordset/InformationRegister/Курсы/ПриЗаписи` |
//! | значение константы | `main:Constant.Курс.Module.ValueManager.Method.ПриЗаписи` | `method/object/Constant/Курс/ПриЗаписи` |
//! | набор записей последовательности | `main:Sequence.Партии.Module.RecordSet.Method.ПриЗаписи` | `method/file/Sequences/Партии/Ext/RecordSetModule.bsl::ПриЗаписи` |
//! | модуль сеанса | `main:Module.Session.Method.УстановкаПараметровСеанса` | `method/file/Ext/SessionModule.bsl::УстановкаПараметровСеанса` |
//!
//! Вторым сегментом идёт роль модуля в нижнем регистре. Роли, которых замер не
//! видел, **не угадываются**: перевод отказывает и называет роль. Догадка здесь
//! уже обходилась дорого — квалифицированное имя `Модуль.Метод` анализатор не
//! разрешает вовсе, и мост, построенный на догадке, молча получал бы пустоту.
//!
//! Форма `method/file` содержит путь к файлу. Наружу путь не отдаётся — решение
//! «путь не появляется в `view` и `search`» в силе, — поэтому перевод берёт его
//! у вызывающего, который уже разрешил адрес в файл, а не строит сам.

use unica_address::address::{NodeKind, QualifiedAddress};

/// Личность узла графа вызовов.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallGraphIdentity {
    /// Метод модуля, адресуемого логически: общий модуль, модуль объекта,
    /// модуль менеджера, набор записей регистра, значение константы.
    Logical {
        role: CallGraphModuleRole,
        /// Вид владельца; нет его только у общего модуля.
        owner_kind: Option<String>,
        owner: String,
        method: String,
    },
    /// Метод модуля, который анализатор называет файлом: форма, команда,
    /// набор записей последовательности, модуль сеанса.
    File { path: String, method: String },
}

/// Роль модуля в личности анализатора. Закрытый набор: роль, которой замер не
/// видел, переводом не обслуживается.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallGraphModuleRole {
    Common,
    Object,
    Manager,
    RecordSet,
    /// Анализатор пишет её как `object`: отличает только владелец `Constant`.
    ValueManager,
}

/// Виды, набор записей которых анализатор называет логически. У
/// последовательности он назван файлом, у перерасчёта не измерен.
fn is_register(kind: &str) -> bool {
    [
        NodeKind::InformationRegister,
        NodeKind::AccumulationRegister,
        NodeKind::AccountingRegister,
        NodeKind::CalculationRegister,
    ]
    .iter()
    .any(|register| register.as_str() == kind)
}

impl CallGraphModuleRole {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Common => "common",
            Self::Object | Self::ValueManager => "object",
            Self::Manager => "manager",
            Self::RecordSet => "recordset",
        }
    }

    fn parse(value: &str, owner_kind: Option<&str>) -> Option<Self> {
        match value {
            "common" => Some(Self::Common),
            "object" if owner_kind == Some(NodeKind::Constant.as_str()) => Some(Self::ValueManager),
            "object" => Some(Self::Object),
            "manager" => Some(Self::Manager),
            "recordset" if owner_kind.is_some_and(is_register) => Some(Self::RecordSet),
            _ => None,
        }
    }

    /// Роль модуля по написанию в адресе Unica.
    fn from_address_role(value: &str, owner_kind: NodeKind) -> Option<Self> {
        match value {
            "Object" => Some(Self::Object),
            "Manager" => Some(Self::Manager),
            "RecordSet" if is_register(owner_kind.as_str()) => Some(Self::RecordSet),
            "ValueManager" if owner_kind == NodeKind::Constant => Some(Self::ValueManager),
            _ => None,
        }
    }

    const fn address_role(self) -> Option<&'static str> {
        match self {
            Self::Common => None,
            Self::Object => Some("Object"),
            Self::Manager => Some("Manager"),
            Self::RecordSet => Some("RecordSet"),
            Self::ValueManager => Some("ValueManager"),
        }
    }
}

/// Почему перевод не состоялся. Каждый случай назван: молчаливая пустота здесь
/// хуже отказа, потому что читатель примет её за «вызовов нет».
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallGraphIdentityError {
    /// Адрес не называет метод.
    NotAMethod,
    /// Модуль живёт в файле, а путь вызывающий не дал.
    PathRequired,
    /// Роль модуля замером не покрыта.
    UnsupportedRole(String),
    /// Личность не разбирается: форма незнакома.
    Malformed(String),
}

impl CallGraphIdentity {
    /// Собрать личность из логического адреса метода.
    ///
    /// `path` — физический путь модуля, уже разрешённый вызывающим. Он нужен
    /// только модулям, которые анализатор называет файлом.
    pub fn from_address(
        address: &QualifiedAddress,
        path: Option<&str>,
    ) -> Result<Self, CallGraphIdentityError> {
        let segments = address.segments();
        let Some(method) = segments.last() else {
            return Err(CallGraphIdentityError::NotAMethod);
        };
        if method.kind() != NodeKind::Method {
            return Err(CallGraphIdentityError::NotAMethod);
        }
        let Some(method_name) = method.name() else {
            return Err(CallGraphIdentityError::NotAMethod);
        };
        let head = &segments[..segments.len() - 1];
        match head {
            // Общий модуль — сам себе модуль: сегмента `Module` у него нет.
            [owner] if owner.kind() == NodeKind::CommonModule => {
                let Some(owner_name) = owner.name() else {
                    return Err(CallGraphIdentityError::NotAMethod);
                };
                Ok(Self::Logical {
                    role: CallGraphModuleRole::Common,
                    owner_kind: None,
                    owner: owner_name.to_string(),
                    method: method_name.to_string(),
                })
            }
            [owner, module]
                if module.kind() == NodeKind::Module
                    && !matches!(
                        (owner.kind(), module.name()),
                        (NodeKind::Sequence, Some("RecordSet"))
                            | (NodeKind::CommonCommand, Some("Command"))
                    ) =>
            {
                let Some(role) = module
                    .name()
                    .and_then(|name| CallGraphModuleRole::from_address_role(name, owner.kind()))
                else {
                    return Err(CallGraphIdentityError::UnsupportedRole(
                        module.name().unwrap_or("none").to_string(),
                    ));
                };
                let Some(owner_name) = owner.name() else {
                    return Err(CallGraphIdentityError::NotAMethod);
                };
                Ok(Self::Logical {
                    role,
                    owner_kind: Some(owner.kind().as_str().to_string()),
                    owner: owner_name.to_string(),
                    method: method_name.to_string(),
                })
            }
            // Остальные измеренные модули анализатор называет файлом.
            _ => {
                let Some(path) = path else {
                    return Err(CallGraphIdentityError::PathRequired);
                };
                Ok(Self::File {
                    path: path.to_string(),
                    method: method_name.to_string(),
                })
            }
        }
    }

    /// Личность в том написании, которое принимает анализатор.
    pub fn to_analyzer_id(&self) -> String {
        match self {
            Self::Logical {
                role,
                owner_kind,
                owner,
                method,
            } => match owner_kind {
                Some(kind) => format!("method/{}/{kind}/{owner}/{method}", role.as_str()),
                None => format!("method/{}/{owner}/{method}", role.as_str()),
            },
            Self::File { path, method } => format!("method/file/{path}::{method}"),
        }
    }

    /// Разобрать личность, которую анализатор вернул в странице ветви.
    pub fn parse_analyzer_id(id: &str) -> Result<Self, CallGraphIdentityError> {
        let Some(rest) = id.strip_prefix("method/") else {
            return Err(CallGraphIdentityError::Malformed(id.to_string()));
        };
        if let Some(rest) = rest.strip_prefix("file/") {
            let Some((path, method)) = rest.split_once("::") else {
                return Err(CallGraphIdentityError::Malformed(id.to_string()));
            };
            return Ok(Self::File {
                path: path.to_string(),
                method: method.to_string(),
            });
        }
        let parts = rest.split('/').collect::<Vec<_>>();
        let Some(role) = parts
            .first()
            .and_then(|role| CallGraphModuleRole::parse(role, parts.get(1).copied()))
        else {
            return Err(CallGraphIdentityError::UnsupportedRole(
                parts.first().copied().unwrap_or_default().to_string(),
            ));
        };
        match (role, parts.as_slice()) {
            (CallGraphModuleRole::Common, [_, owner, method]) => Ok(Self::Logical {
                role,
                owner_kind: None,
                owner: (*owner).to_string(),
                method: (*method).to_string(),
            }),
            (_, [_, kind, owner, method]) => Ok(Self::Logical {
                role,
                owner_kind: Some((*kind).to_string()),
                owner: (*owner).to_string(),
                method: (*method).to_string(),
            }),
            _ => Err(CallGraphIdentityError::Malformed(id.to_string())),
        }
    }

    /// Логический адрес метода в названном наборе исходников.
    ///
    /// `address_for_path` переводит путь в адрес и нужен только личности,
    /// названной файлом: путь наружу не уходит, значит и в ответе ветви его
    /// быть не может.
    pub fn to_address(
        &self,
        source_set: &str,
        address_for_path: impl FnOnce(&str) -> Option<QualifiedAddress>,
    ) -> Result<QualifiedAddress, CallGraphIdentityError> {
        let raw = match self {
            Self::Logical {
                role,
                owner_kind,
                owner,
                method,
            } => match (role.address_role(), owner_kind) {
                (None, _) => format!("{source_set}:CommonModule.{owner}.Method.{method}"),
                (Some(address_role), Some(kind)) => {
                    format!("{source_set}:{kind}.{owner}.Module.{address_role}.Method.{method}")
                }
                (Some(_), None) => {
                    return Err(CallGraphIdentityError::Malformed(self.to_analyzer_id()))
                }
            },
            Self::File { path, method } => {
                let Some(module) = address_for_path(path) else {
                    return Err(CallGraphIdentityError::PathRequired);
                };
                format!("{module}.Method.{method}")
            }
        };
        QualifiedAddress::parse(&raw)
            .map_err(|error| CallGraphIdentityError::Malformed(format!("{raw}: {error}")))
    }
}

#[cfg(test)]
mod tests {
    use super::{CallGraphIdentity, CallGraphIdentityError, CallGraphModuleRole};
    use unica_address::address::QualifiedAddress;

    fn address(raw: &str) -> QualifiedAddress {
        QualifiedAddress::parse(raw).expect("измеренный адрес разбирается")
    }

    /// Соответствия взяты из замера, а не из догадки.
    ///
    /// Фикстура `tests/fixtures/bsl_analyzer/graph-identities-0.4.8.json`
    /// держит те же пары, снятые с живого анализатора: общий модуль, модуль
    /// объекта, модуль менеджера и модуль, названный файлом.
    #[test]
    fn the_four_measured_identities_translate_both_ways() {
        let measured = [
            (
                "main:CommonModule.Общий.Method.Утилита",
                "method/common/Общий/Утилита",
            ),
            (
                "main:Catalog.Валюты.Module.Object.Method.ПриЗаписи",
                "method/object/Catalog/Валюты/ПриЗаписи",
            ),
            (
                "main:Catalog.Валюты.Module.Manager.Method.Одноимённый",
                "method/manager/Catalog/Валюты/Одноимённый",
            ),
        ];
        for (raw, expected) in measured {
            let identity = CallGraphIdentity::from_address(&address(raw), None)
                .unwrap_or_else(|error| panic!("{raw}: {error:?}"));
            assert_eq!(identity.to_analyzer_id(), expected, "{raw}");
            // Обратный перевод возвращает тот же адрес: личность и адрес —
            // два написания одного предмета, а не два разных предмета.
            let parsed = CallGraphIdentity::parse_analyzer_id(expected)
                .unwrap_or_else(|error| panic!("{expected}: {error:?}"));
            assert_eq!(parsed, identity, "{expected}");
            assert_eq!(
                parsed
                    .to_address("main", |_| None)
                    .unwrap_or_else(|error| panic!("{expected}: {error:?}"))
                    .to_string(),
                raw
            );
        }
    }

    /// Имена сняты с живого `bsl-analyzer 0.4.8` 22.12.2026. Модуль значения
    /// константы анализатор пишет ролью `object`, хотя модуля объекта
    /// у константы нет: адрес обязан назвать `ValueManager`.
    #[test]
    fn measured_record_set_and_value_manager_identities_translate_both_ways() {
        for (raw, expected) in [
            (
                "main:InformationRegister.Rates.Module.RecordSet.Method.OnWrite",
                "method/recordset/InformationRegister/Rates/OnWrite",
            ),
            (
                "main:AccumulationRegister.Stock.Module.RecordSet.Method.OnWrite",
                "method/recordset/AccumulationRegister/Stock/OnWrite",
            ),
            (
                "main:AccountingRegister.Ledger.Module.RecordSet.Method.OnWrite",
                "method/recordset/AccountingRegister/Ledger/OnWrite",
            ),
            (
                "main:CalculationRegister.Payroll.Module.RecordSet.Method.OnWrite",
                "method/recordset/CalculationRegister/Payroll/OnWrite",
            ),
            (
                "main:Constant.Rate.Module.ValueManager.Method.OnWrite",
                "method/object/Constant/Rate/OnWrite",
            ),
        ] {
            let identity = CallGraphIdentity::from_address(&address(raw), None).unwrap();
            assert_eq!(identity.to_analyzer_id(), expected, "{raw}");
            let parsed = CallGraphIdentity::parse_analyzer_id(expected).unwrap();
            assert_eq!(parsed, identity, "{expected}");
            assert_eq!(
                parsed.to_address("main", |_| None).unwrap().to_string(),
                raw
            );
        }
    }

    /// Набор записей последовательности и модуль сеанса анализатор называет
    /// файлом, в отличие от набора записей регистра.
    #[test]
    fn measured_sequence_and_session_identities_need_the_module_file() {
        for (raw, path, expected) in [
            (
                "main:Sequence.Seq.Module.RecordSet.Method.OnWrite",
                "Sequences/Seq/Ext/RecordSetModule.bsl",
                "method/file/Sequences/Seq/Ext/RecordSetModule.bsl::OnWrite",
            ),
            (
                "main:Module.Session.Method.SessionParametersSetting",
                "Ext/SessionModule.bsl",
                "method/file/Ext/SessionModule.bsl::SessionParametersSetting",
            ),
        ] {
            assert_eq!(
                CallGraphIdentity::from_address(&address(raw), None),
                Err(CallGraphIdentityError::PathRequired),
                "{raw}"
            );
            let identity = CallGraphIdentity::from_address(&address(raw), Some(path)).unwrap();
            assert_eq!(identity.to_analyzer_id(), expected, "{raw}");
        }
    }

    /// Модуль формы анализатор называет файлом, и путь берётся у вызывающего.
    ///
    /// Наружу путь не уходит: решение «путь не появляется в `view` и `search`»
    /// в силе, поэтому обратный перевод требует резолвера, а без него
    /// отказывает названным случаем, а не подставляет путь в ответ.
    #[test]
    fn the_file_identity_needs_the_resolver_and_never_leaks_the_path() {
        let form_method = address("main:Catalog.Валюты.Form.Форма.Module.Form.Method.ПриОткрытии");
        assert_eq!(
            CallGraphIdentity::from_address(&form_method, None),
            Err(CallGraphIdentityError::PathRequired),
            "без пути личность формы не собирается"
        );
        let identity = CallGraphIdentity::from_address(
            &form_method,
            Some("Catalogs/Валюты/Forms/Форма/Ext/Form/Module.bsl"),
        )
        .expect("с путём собирается");
        assert_eq!(
            identity.to_analyzer_id(),
            "method/file/Catalogs/Валюты/Forms/Форма/Ext/Form/Module.bsl::ПриОткрытии"
        );

        let parsed = CallGraphIdentity::parse_analyzer_id(&identity.to_analyzer_id())
            .expect("личность файла разбирается");
        assert_eq!(
            parsed.to_address("main", |_| None),
            Err(CallGraphIdentityError::PathRequired),
            "без резолвера адрес не выдумывается"
        );
        assert_eq!(
            parsed
                .to_address("main", |path| {
                    assert_eq!(path, "Catalogs/Валюты/Forms/Форма/Ext/Form/Module.bsl");
                    Some(address("main:Catalog.Валюты.Form.Форма.Module.Form"))
                })
                .expect("с резолвером адрес собирается")
                .to_string(),
            "main:Catalog.Валюты.Form.Форма.Module.Form.Method.ПриОткрытии"
        );
    }

    #[test]
    fn common_command_method_uses_the_measured_file_identity() {
        let method = address("main:CommonCommand.RecalcStock.Module.Command.Method.RecalcAtServer");
        assert_eq!(
            CallGraphIdentity::from_address(&method, None),
            Err(CallGraphIdentityError::PathRequired)
        );
        let path = "CommonCommands/RecalcStock/Ext/CommandModule.bsl";
        let id = CallGraphIdentity::from_address(&method, Some(path)).unwrap();
        assert_eq!(
            id.to_analyzer_id(),
            "method/file/CommonCommands/RecalcStock/Ext/CommandModule.bsl::RecalcAtServer"
        );
    }

    /// Роль, которой замер не видел, не угадывается.
    ///
    /// Как анализатор называет модуль общей формы, не мерено. Перевод
    /// отказывает и называет роль, потому что догадка здесь уже обходилась
    /// молчаливой пустотой. Модуль значения измерен только у константы.
    #[test]
    fn an_unmeasured_role_refuses_instead_of_guessing() {
        assert_eq!(
            CallGraphIdentity::from_address(
                &address("main:CommonForm.Форма.Module.Form.Method.ПриОткрытии"),
                None
            ),
            Err(CallGraphIdentityError::UnsupportedRole("Form".to_string()))
        );
        assert_eq!(
            CallGraphIdentity::from_address(
                &address("main:Catalog.Валюты.Module.ValueManager.Method.ПриЗаписи"),
                None
            ),
            Err(CallGraphIdentityError::UnsupportedRole(
                "ValueManager".to_string()
            ))
        );
        assert_eq!(
            CallGraphIdentity::parse_analyzer_id("method/form/CommonForm/Форма/X"),
            Err(CallGraphIdentityError::UnsupportedRole("form".to_string()))
        );
        for unmeasured in ["Recalculation/Base", "Sequence/Seq"] {
            assert_eq!(
                CallGraphIdentity::parse_analyzer_id(&format!(
                    "method/recordset/{unmeasured}/OnWrite"
                )),
                Err(CallGraphIdentityError::UnsupportedRole(
                    "recordset".to_string()
                )),
                "{unmeasured}"
            );
        }
        assert_eq!(
            CallGraphIdentity::from_address(&address("main:CommonModule.Общий"), None),
            Err(CallGraphIdentityError::NotAMethod)
        );
        assert!(matches!(
            CallGraphIdentity::parse_analyzer_id("module/common/Общий"),
            Err(CallGraphIdentityError::Malformed(_))
        ));
        assert_eq!(CallGraphModuleRole::Common.as_str(), "common");
    }
}
