use super::{MetadataAddress, ProviderReadAuthority, RefusalCode, RefusalDetail, ViewError};
use crate::infrastructure::v13_large_configuration::{RegistrationIndex, SETTLE_WINDOW};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, Weak};
use std::time::SystemTime;
use unica_bsl::projection::MethodArea;
use unica_bsl_parser::{parse, EditorSymbol, EditorSymbolKind};
use unica_source_contract::read::{FileIdentity, FileStamp};

#[derive(Debug, PartialEq, Eq)]
pub struct CompletionApiMethod {
    pub compilation: unica_bindings::projection::CompletionSite,
    pub name: String,
    pub signature: String,
    pub area: Option<MethodArea>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct CompletionModuleApi {
    pub methods: Vec<CompletionApiMethod>,
    /// The distinct areas of callable exports, including an unclassified area.
    pub areas: Vec<Option<MethodArea>>,
}

/// The compact API of each module observed by an editor workspace.
/// Saved sources and editor buffers have independent cache entries.
#[derive(Default)]
pub struct CompletionModuleApiCache {
    modules: Mutex<HashMap<ModuleKey, RetainedModuleApi>>,
}

#[derive(PartialEq, Eq, Hash)]
struct ModuleKey {
    root: FileIdentity,
    relative: PathBuf,
}

#[derive(Default)]
struct RetainedModuleApi {
    saved: Option<(Option<FileStamp>, Arc<CompletionModuleApi>)>,
    buffer: Option<(Weak<str>, Arc<CompletionModuleApi>)>,
}

#[derive(Debug)]
pub enum CompletionApiLookup {
    Missing,
    Pending,
    Ready(Arc<CompletionModuleApi>),
}

/// One completion request's registration observation for this source set.
/// Bulk callers share it across module lookups.
pub struct CompletionModuleApiReader<'a> {
    authority: &'a ProviderReadAuthority,
    registrations: Option<Arc<RegistrationIndex>>,
    registered_common_modules: Option<HashSet<String>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ApiRead {
    Cached,
    Load,
}

impl ProviderReadAuthority {
    pub fn completion_module_api_reader(
        &self,
        checkpoint: &dyn Fn() -> Result<(), ViewError>,
    ) -> Result<CompletionModuleApiReader<'_>, ViewError> {
        let registrations = if self.is_external_source_set() {
            None
        } else {
            Some(self.artifacts.registrations(&self.root, checkpoint)?)
        };
        Ok(CompletionModuleApiReader {
            authority: self,
            registrations,
            registered_common_modules: None,
        })
    }

    /// Reads the API of a registered common module in the admitted source set.
    pub fn completion_module_api(
        &self,
        cache: &CompletionModuleApiCache,
        target: &MetadataAddress,
        checkpoint: &dyn Fn() -> Result<(), ViewError>,
    ) -> Result<Option<Arc<CompletionModuleApi>>, ViewError> {
        self.completion_module_api_reader(checkpoint)?
            .load(cache, target, checkpoint)
    }
}

impl CompletionModuleApiReader<'_> {
    /// Read the registrations once for a batch over this source-set revision.
    pub fn prepare_registration_batch(
        &mut self,
        checkpoint: &dyn Fn() -> Result<(), ViewError>,
    ) -> Result<(), ViewError> {
        if let Some(index) = &self.registrations {
            let names = index.names_for_kind("CommonModule", checkpoint)?;
            self.registered_common_modules = Some(names.into_iter().collect());
        }
        Ok(())
    }

    /// Looks up a prior observation without parsing a module on a cache miss.
    pub fn cached(
        &self,
        cache: &CompletionModuleApiCache,
        target: &MetadataAddress,
        checkpoint: &dyn Fn() -> Result<(), ViewError>,
    ) -> Result<CompletionApiLookup, ViewError> {
        self.read(cache, target, checkpoint, ApiRead::Cached)
    }

    /// Uses the module's saved file or this session's open buffer.
    pub fn load(
        &self,
        cache: &CompletionModuleApiCache,
        target: &MetadataAddress,
        checkpoint: &dyn Fn() -> Result<(), ViewError>,
    ) -> Result<Option<Arc<CompletionModuleApi>>, ViewError> {
        Ok(match self.read(cache, target, checkpoint, ApiRead::Load)? {
            CompletionApiLookup::Ready(api) => Some(api),
            CompletionApiLookup::Missing | CompletionApiLookup::Pending => None,
        })
    }

    fn read(
        &self,
        cache: &CompletionModuleApiCache,
        target: &MetadataAddress,
        mut checkpoint: &dyn Fn() -> Result<(), ViewError>,
        mode: ApiRead,
    ) -> Result<CompletionApiLookup, ViewError> {
        checkpoint()?;
        let mut parts = target.segments();
        let (Some("CommonModule"), Some(name), Some("Module"), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(ViewError::new(
                RefusalCode::BadValue,
                "completion API expects a common module source address",
            ));
        };
        let Some(registrations) = &self.registrations else {
            return Ok(CompletionApiLookup::Missing);
        };
        let registered = match &self.registered_common_modules {
            Some(names) => names.contains(name),
            None => registrations.contains("CommonModule", name, checkpoint)?,
        };
        if !registered {
            return Ok(CompletionApiLookup::Missing);
        }
        let authority = self.authority;
        let key = ModuleKey {
            root: authority.root.identity(),
            relative: authority.module_relative(target)?,
        };
        if mode == ApiRead::Cached
            && !cache
                .modules
                .lock()
                .is_ok_and(|modules| modules.contains_key(&key))
        {
            return Ok(CompletionApiLookup::Pending);
        }
        let owner =
            MetadataAddress::parse_logical(&format!("CommonModule.{name}")).map_err(|error| {
                ViewError::detailed(RefusalDetail::SourceUnreadable, error.to_string())
            })?;
        let evidence = authority
            .metadata_owner_evidence(&owner, &mut checkpoint)
            .map_err(|error| {
                if error.code() == RefusalCode::NotFound {
                    ViewError::detailed(
                        RefusalDetail::SourceUnreadable,
                        format!("descriptor of registered module {name} is absent"),
                    )
                } else {
                    error
                }
            })?;
        if evidence.artifact_kind() != "CommonModule" || evidence.artifact_name() != Some(name) {
            return Err(ViewError::detailed(
                RefusalDetail::SourceUnreadable,
                format!(
                    "metadata descriptor identity does not match `{}`",
                    owner.as_str()
                ),
            ));
        }
        if let Some(buffer) = authority.open_buffer(&key.relative) {
            let identity = Arc::downgrade(&buffer.text);
            if let Some(api) = cache.modules.lock().ok().and_then(|modules| {
                let (found, api) = modules.get(&key)?.buffer.as_ref()?;
                found.ptr_eq(&identity).then(|| Arc::clone(api))
            }) {
                return Ok(CompletionApiLookup::Ready(api));
            }
            if mode == ApiRead::Cached {
                return Ok(CompletionApiLookup::Pending);
            }
            let api = Arc::new(module_api(&buffer.text));
            checkpoint()?;
            if let Ok(mut modules) = cache.modules.lock() {
                modules.entry(key).or_default().buffer = Some((identity, Arc::clone(&api)));
            }
            return Ok(CompletionApiLookup::Ready(api));
        }
        let stamp = || {
            authority
                .root
                .relative_file_stamp(&key.relative)
                .map_err(|error| {
                    ViewError::detailed(RefusalDetail::SourceUnreadable, error.to_string())
                })
        };
        let observed = stamp()?;
        if let Some(api) = cache.modules.lock().ok().and_then(|modules| {
            let (found, api) = modules.get(&key)?.saved.as_ref()?;
            (*found == observed).then(|| Arc::clone(api))
        }) {
            return Ok(CompletionApiLookup::Ready(api));
        }
        if mode == ApiRead::Cached {
            return Ok(CompletionApiLookup::Pending);
        }
        let Some(before) = observed else {
            let api = Arc::default();
            if let Ok(mut modules) = cache.modules.lock() {
                modules.entry(key).or_default().saved = Some((None, Arc::clone(&api)));
            }
            return Ok(CompletionApiLookup::Ready(api));
        };
        let settled = before.settled(SystemTime::now(), SETTLE_WINDOW);
        let Some(bytes) =
            authority.read_optional_relative_with_checkpoint(&key.relative, &mut checkpoint)?
        else {
            return Err(ViewError::new(
                RefusalCode::ConcurrentChange,
                "source disappeared while its completion API was read",
            ));
        };
        let source = std::str::from_utf8(&bytes).map_err(|_| {
            ViewError::detailed(RefusalDetail::SourceUnreadable, "BSL module is not UTF-8")
        })?;
        let api = Arc::new(module_api(source));
        checkpoint()?;
        if stamp()? != Some(before) {
            return Err(ViewError::new(
                RefusalCode::ConcurrentChange,
                "source changed while its completion API was read",
            ));
        }
        if settled {
            if let Ok(mut modules) = cache.modules.lock() {
                modules.entry(key).or_default().saved = Some((Some(before), Arc::clone(&api)));
            }
        }
        Ok(CompletionApiLookup::Ready(api))
    }
}

/// Use the editor's tolerant syntax tree and the same normative area names
/// as the Method view. The closest enclosing normative region wins.
fn module_api(source: &str) -> CompletionModuleApi {
    fn visit(
        symbols: &[EditorSymbol],
        contexts: &unica_bindings::projection::CompletionContexts,
        area: Option<MethodArea>,
        methods: &mut Vec<CompletionApiMethod>,
    ) {
        for symbol in symbols {
            if symbol.kind == EditorSymbolKind::Region {
                let area = MethodArea::from_region_name(&symbol.name).or(area);
                visit(&symbol.children, contexts, area, methods);
            } else if symbol.is_export {
                methods.push(CompletionApiMethod {
                    compilation: contexts.at_offset(symbol.selection_range.start),
                    name: symbol.name.clone(),
                    signature: symbol.signature_label(),
                    area,
                });
            }
        }
    }
    let mut api = CompletionModuleApi::default();
    let parsed = parse(source.trim_start_matches('\u{feff}'));
    visit(
        &parsed.editor_symbols(),
        &unica_bindings::projection::CompletionContexts::new(&parsed),
        None,
        &mut api.methods,
    );
    for method in &api.methods {
        if !api.areas.contains(&method.area) {
            api.areas.push(method.area);
        }
    }
    api
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn api_uses_only_registered_modules_and_keeps_each_buffer_out_of_other_sessions() {
        use std::{fs, path::Path};
        use unica_source_contract::SourceSetKind;
        use unica_workspace::documents::{DocumentOverlay, DocumentText};

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        fs::write(
            root.join("Configuration.xml"),
            r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.20"><Configuration><Properties><Name>Store</Name></Properties><ChildObjects><CommonModule>Shared</CommonModule></ChildObjects></Configuration></MetaDataObject>"#,
        ).unwrap();
        let relative = Path::new("CommonModules/Shared/Ext/Module.bsl");
        let orphan = Path::new("CommonModules/Orphan/Ext/Module.bsl");
        for path in [relative, orphan] {
            fs::create_dir_all(root.join(path).parent().unwrap()).unwrap();
            fs::write(
                root.join(path),
                "Процедура СДиска() Экспорт\nКонецПроцедуры\n",
            )
            .unwrap();
        }
        fs::write(
            root.join("CommonModules/Shared.xml"),
            r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.20"><CommonModule uuid="99999999-9999-4999-8999-999999999999"><Properties><Name>Shared</Name></Properties></CommonModule></MetaDataObject>"#,
        ).unwrap();

        let module = MetadataAddress::parse_logical("CommonModule.Shared.Module").unwrap();
        let orphan = MetadataAddress::parse_logical("CommonModule.Orphan.Module").unwrap();
        let overlay = DocumentOverlay::default();
        for (session, source) in [
            ("first", "Процедура Первый() Экспорт\nКонецПроцедуры\n"),
            ("second", "Процедура Второй() Экспорт\nКонецПроцедуры\n"),
        ] {
            overlay
                .put(
                    session,
                    "main",
                    relative,
                    DocumentText {
                        version: 1,
                        text: Arc::from(source),
                    },
                )
                .unwrap();
        }
        let root_handle = Arc::new(unica_workspace::read::open_source_directory(&root).unwrap());
        let reader = |session| {
            ProviderReadAuthority::new(
                "main",
                "actor-main",
                SourceSetKind::Configuration,
                Arc::clone(&root_handle),
            )
            .with_documents(overlay.session_documents(session, "main").unwrap())
        };
        let cache = CompletionModuleApiCache::default();
        let api = |read: &ProviderReadAuthority| {
            read.completion_module_api(&cache, &module, &|| Ok(()))
                .unwrap()
                .unwrap()
        };

        let first = reader("first");
        let mut api_reader = first.completion_module_api_reader(&|| Ok(())).unwrap();
        api_reader.prepare_registration_batch(&|| Ok(())).unwrap();
        assert!(matches!(
            api_reader.cached(&cache, &orphan, &|| Ok(())).unwrap(),
            CompletionApiLookup::Missing
        ));
        assert!(matches!(
            api_reader.cached(&cache, &module, &|| Ok(())).unwrap(),
            CompletionApiLookup::Pending
        ));
        let first_api = api(&first);
        let CompletionApiLookup::Ready(cached) =
            api_reader.cached(&cache, &module, &|| Ok(())).unwrap()
        else {
            panic!("warm editor snapshot is absent");
        };
        assert!(Arc::ptr_eq(&first_api, &cached));
        assert_eq!(first_api.methods[0].name, "Первый");
        assert!(Arc::ptr_eq(&first_api, &api(&first)));
        assert_eq!(api(&reader("second")).methods[0].name, "Второй");
        assert_eq!(api(&first).methods[0].name, "Первый");

        let disk = reader("agent");
        assert_eq!(api(&disk).methods[0].name, "СДиска");
        assert!(disk
            .completion_module_api(&cache, &orphan, &|| Ok(()))
            .unwrap()
            .is_none());
        fs::write(
            root.join(relative),
            "Процедура ИзмененоНаДиске() Экспорт\nКонецПроцедуры\n",
        )
        .unwrap();
        assert_eq!(api(&disk).methods[0].name, "ИзмененоНаДиске");

        fs::write(
            root.join("Configuration.xml"),
            r#"<MetaDataObject xmlns="http://v8.1c.ru/8.3/MDClasses" version="2.20"><Configuration><Properties><Name>Store</Name></Properties><ChildObjects/></Configuration></MetaDataObject>"#,
        )
        .unwrap();
        let mut next_request = first.completion_module_api_reader(&|| Ok(())).unwrap();
        next_request.prepare_registration_batch(&|| Ok(())).unwrap();
        assert!(matches!(
            next_request.cached(&cache, &module, &|| Ok(())).unwrap(),
            CompletionApiLookup::Missing
        ));
    }

    #[test]
    fn exported_api_preserves_the_nearest_normative_area_and_typed_signature() {
        let api = module_api(
            "#Область ПрограммныйИнтерфейс\n\
             #Область Запросы\n\
             Функция Найти(Знач Имя, Значение = 3) Экспорт\nКонецФункции\n\
             Процедура ТолькоВнутриМодуля()\nКонецПроцедуры\n\
             #КонецОбласти\n\
             #Область СлужебныеПроцедурыИФункции\n\
             Процедура Сбросить() Экспорт\nКонецПроцедуры\n\
             #КонецОбласти\n\
             #КонецОбласти\n\
             Процедура БезОбласти() Экспорт\nКонецПроцедуры\n",
        );
        assert_eq!(
            api.methods
                .iter()
                .map(|method| (method.name.as_str(), method.area))
                .collect::<Vec<_>>(),
            [
                ("Найти", Some(MethodArea::Public)),
                ("Сбросить", Some(MethodArea::Private)),
                ("БезОбласти", None),
            ]
        );
        assert_eq!(
            api.methods[0].signature,
            "Найти(Знач Имя, Значение = 3) Экспорт"
        );
    }
}
