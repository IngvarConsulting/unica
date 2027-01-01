use crate::infrastructure::platform::current_target_id;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use unica_artifact_delivery::engine::BundledToolError;
use unica_artifact_delivery::engine::EngineStage;
use unica_artifact_delivery::engine::InstallMode;
use unica_artifact_delivery::engine::MissingEngine;

use unica_artifact_delivery::engine::BundledTool;
use unica_source_contract::read::FileStamp;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BundledManifest {
    #[serde(default)]
    tools: Vec<ManifestTool>,
    /// Байтовая личность внешнего артефакта для текущей цели. В исходном
    /// checkout карта может отсутствовать: там бинарии собираются рядом с
    /// плагином и кеш доставки не используется.
    #[serde(default)]
    artifact_assets: BTreeMap<String, ManifestArtifactAsset>,
    target_triple: Option<String>,
    /// Плейсхолдер исходного чекаута: инструменты там собираются на месте.
    #[serde(default)]
    source_manifest: bool,
    source_lock_sha256: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ManifestArtifactAsset {
    sha256: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ManifestTool {
    name: String,
    version: Option<String>,
    /// Из какого архива приходит инструмент. Несколько инструментов делят
    /// один: `archive-tools` несёт два. Отсутствует — артефакт зовётся как
    /// инструмент.
    artifact: Option<String>,
    binaries: Option<BTreeMap<String, ManifestBinary>>,
    binary_path: Option<String>,
    #[serde(default)]
    delivered_path: Option<String>,
    sha256: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ManifestBinary {
    target_triple: Option<String>,
    /// Где файл лежит в дереве плагина.
    binary_path: String,
    /// Где файл лежит внутри доставленного артефакта.
    ///
    /// Раскладку задаёт издатель поставки, а не плагин, и совпадать они не
    /// обязаны. Отсутствует, пока доставки не было: дерево разработки собирает
    /// инструменты на месте и раскладку выбирает само.
    #[serde(default)]
    delivered_path: Option<String>,
    sha256: String,
}

impl ManifestBinary {
    /// Путь внутри доставленного артефакта.
    fn delivered(&self) -> &str {
        self.delivered_path.as_deref().unwrap_or(&self.binary_path)
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ToolsLock {
    targets: BTreeMap<String, LockTarget>,
    tools: Vec<LockTool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LockTarget {
    exe: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LockTool {
    name: String,
    version: Option<String>,
    binary_name: String,
    #[serde(default)]
    assets: BTreeMap<String, serde_json::Value>,
}

/// Почему запись манифеста не дала бинарь: шаг поставки и текст для
/// предупреждения предпросмотра.
type ManifestBinaryError = (EngineStage, String);

pub fn bundled_tool_version(plugin_root: &Path, tool_name: &str) -> Result<String, String> {
    let manifest_path = selected_manifest_path(plugin_root);
    if let Ok(text) = fs::read_to_string(&manifest_path) {
        let manifest: BundledManifest = serde_json::from_str(&text)
            .map_err(|error| format!("invalid Unica third-party manifest: {error}"))?;
        if let Some(version) = manifest
            .tools
            .iter()
            .find(|tool| tool.name == tool_name)
            .and_then(|tool| tool.version.clone())
        {
            return Ok(version);
        }
    }
    let lock_path = plugin_root.join("third-party").join("tools.lock.json");
    let text = fs::read_to_string(&lock_path)
        .map_err(|error| format!("failed to read Unica tools lock: {error}"))?;
    let lock: ToolsLock = serde_json::from_str(&text)
        .map_err(|error| format!("invalid Unica tools lock: {error}"))?;
    lock.tools
        .into_iter()
        .find(|tool| tool.name == tool_name)
        .and_then(|tool| tool.version)
        .ok_or_else(|| format!("tool {tool_name} has no pinned version"))
}

/// Каталог, куда bootstrap ставит артефакты по имени и неизменяемой личности
/// поставки. В дереве разработки переменной нет, и поиск идёт прежним путём —
/// рядом с плагином.
const ARTIFACT_CACHE_ENV: &str = "UNICA_ARTIFACT_CACHE";

pub fn resolve_bundled_tool(
    plugin_root: &Path,
    tool_name: &str,
    verify: bool,
) -> Result<BundledTool, BundledToolError> {
    resolve_bundled_tool_with_root(plugin_root, tool_name, verify).map(|(tool, _)| tool)
}

/// Returns the installation root selected for this binary (cache or plugin).
pub fn resolve_bundled_tool_with_root(
    plugin_root: &Path,
    tool_name: &str,
    verify: bool,
) -> Result<(BundledTool, PathBuf), BundledToolError> {
    resolve_for_host(plugin_root, tool_name, verify.into())
}

/// Для вызовов, которые могут ждать между сверкой SHA-256 и запуском.
/// Метка относится к дескриптору, с которого прочитаны проверенные байты.
pub fn resolve_stamped_tool(
    plugin_root: &Path,
    tool_name: &str,
    accepts_version: &dyn Fn(&str) -> bool,
) -> Result<(BundledTool, FileStamp), BundledToolError> {
    let stamp = std::cell::Cell::new(None);
    let (tool, _) = resolve_for_host(
        plugin_root,
        tool_name,
        Verification::Stamped(&stamp, accepts_version),
    )?;
    let stamp = stamp
        .get()
        .ok_or_else(|| BundledToolError::Io("missing verified file stamp".into()))?;
    Ok((tool, stamp))
}

#[derive(Clone, Copy)]
enum Verification<'a> {
    Skip,
    Required,
    Stamped(
        &'a std::cell::Cell<Option<FileStamp>>,
        &'a dyn Fn(&str) -> bool,
    ),
}

impl Verification<'_> {
    fn accepts(self, manifest: &BundledManifest, name: &str) -> bool {
        let Self::Stamped(_, expected) = self else {
            return true;
        };
        let mut entries = manifest.tools.iter().filter(|t| t.name == name);
        entries
            .next()
            .and_then(|t| t.version.as_deref())
            .is_some_and(expected)
            && entries.next().is_none()
    }
}
impl From<bool> for Verification<'_> {
    fn from(verify: bool) -> Self {
        if verify {
            Self::Required
        } else {
            Self::Skip
        }
    }
}

fn resolve_for_host(
    plugin_root: &Path,
    tool_name: &str,
    verify: Verification<'_>,
) -> Result<(BundledTool, PathBuf), BundledToolError> {
    let Ok(target_id) = current_target_id() else {
        return Err(BundledToolError::missing(describe_missing(
            plugin_root,
            tool_name,
            &host_label(),
            EngineStage::Target,
            None,
        )));
    };
    let cache = std::env::var_os(ARTIFACT_CACHE_ENV).map(PathBuf::from);
    resolve_bundled_tool_in(plugin_root, cache.as_deref(), tool_name, target_id, verify)
}

/// Движок с полной проверкой поставки, включая контрольную сумму, — или
/// описание того, на каком шаге его не оказалось.
///
/// Нужна там, где запуск уже не удался, а причину надо назвать типом: хеш
/// считается только на этом пути, а не на каждом вызове.
pub fn engine_absence(plugin_root: &Path, tool_name: &str) -> Option<MissingEngine> {
    match resolve_bundled_tool(plugin_root, tool_name, true) {
        Err(BundledToolError::Missing(engine)) => Some(*engine),
        Ok(_) | Err(BundledToolError::Io(_)) => None,
    }
}

/// Движок проверен, но его процесс не запустился. Без корня плагина пин и
/// режим установки неизвестны: следующий шаг от них на этом шаге не зависит.
pub fn start_failure(plugin_root: Option<&Path>, tool_name: &str, program: &Path) -> MissingEngine {
    let target = current_target_id()
        .map(str::to_owned)
        .unwrap_or_else(|_| host_label());
    match plugin_root {
        Some(plugin_root) => describe_missing(
            plugin_root,
            tool_name,
            &target,
            EngineStage::Start,
            Some(program.to_path_buf()),
        ),
        None => MissingEngine::new(
            tool_name,
            target,
            program.display().to_string(),
            None,
            InstallMode::Marketplace,
        )
        .at_stage(EngineStage::Start),
    }
}

/// Причина незапуска движка для ответа: текст ОС без служебного префикса,
/// без пути к самому движку и после общей редакции секретов. Другие пути,
/// если ОС их назвала, редакция не обещает убрать.
pub fn launch_failure_cause(error: &str, tool_name: &str, program: &Path) -> String {
    let error = error.strip_prefix("process_failed: ").unwrap_or(error);
    unica_redaction::redactor(&error.replace(&program.display().to_string(), tool_name))
}

/// Проверенный движок, процесс которого ОС не создаёт: отказ на шаге `start`
/// с причиной ОС.
///
/// Поставщики поиска и графа запускают движок в службе рабочего
/// пространства, и до этого маршрута доходит только текст их ошибки. Тип
/// незапуска здесь получается тем же путём, что у раннера: движок
/// запускается напрямую, и решает [`ManagedSpawnFailure::Launch`], а не
/// текст. Запущенный процесс сразу завершается. Неготовое окружение или
/// неудачное подключение процесса к дереву — не незапуск движка (#549).
///
/// [`ManagedSpawnFailure::Launch`]: unica_process::ManagedSpawnFailure::Launch
pub fn launch_probe_failure(
    plugin_root: &Path,
    tool_name: &str,
) -> Option<(MissingEngine, String)> {
    use unica_process::{ManagedChild, ManagedCommand, ManagedSpawnFailure};
    let program = installed_engine_path(plugin_root, tool_name)?;
    let probe = ManagedChild::spawn_staged(ManagedCommand {
        program: program.clone(),
        args: vec!["--version".into()],
        cwd: plugin_root.to_path_buf(),
        env: Vec::new(),
        env_remove: Vec::new(),
        // resource-limit: bundled-tools.launch-probe-capture-bytes
        // class: retention
        // unit: bytes
        // scope: process
        // value: 4096
        // literal: capture_limits: Some((4096, 4096))
        // count: 1
        // expr: 4096
        // resource: Байты stdout и stderr, захватываемые пробным запуском поставляемого движка при разборе отказа старта.
        // status: unproven
        // origin: неизвестно
        // problem: неизвестно
        // on-reach: вывод сверх предела не удерживается; проба смотрит только на факт запуска
        capture_limits: Some((4096, 4096)),
        // resource-limit: bundled-tools.launch-probe-timeout
        // class: deadline
        // unit: ms
        // scope: process
        // value: 1000
        // literal: timeout: Some(std::time::Duration::from_secs(1))
        // count: 1
        // expr: std::time::Duration::from_secs(1)
        // resource: Срок пробного запуска поставляемого движка при разборе отказа старта.
        // status: unproven
        // origin: неизвестно
        // problem: неизвестно
        // on-reach: запущенный процесс сразу завершается; срок ограничивает зависший запуск
        timeout: Some(std::time::Duration::from_secs(1)),
        cancellation: unica_work_control::cancellation::CancellationToken::new(),
    });
    let message = match probe {
        Ok(mut child) => {
            let _ = child.terminate();
            return None;
        }
        Err(ManagedSpawnFailure::Launch(message)) => message,
        Err(ManagedSpawnFailure::Prepare(_) | ManagedSpawnFailure::Attach(_)) => return None,
    };
    Some((
        start_failure(Some(plugin_root), tool_name, &program),
        launch_failure_cause(&message, tool_name, &program),
    ))
}

/// Доставка движка не удалась, и файла на месте нет.
pub(crate) fn delivery_failure(plugin_root: &Path, tool_name: &str) -> MissingEngine {
    let target = current_target_id()
        .map(str::to_owned)
        .unwrap_or_else(|_| host_label());
    describe_missing(plugin_root, tool_name, &target, EngineStage::Delivery, None)
}

/// Корень плагина не найден: поставки, из которой взялся бы движок, нет.
pub fn plugin_root_missing(tool_name: &str) -> MissingEngine {
    let target = current_target_id()
        .map(str::to_owned)
        .unwrap_or_else(|_| host_label());
    MissingEngine::new(tool_name, target, "", None, InstallMode::Marketplace)
        .at_stage(EngineStage::Manifest)
}

/// Имя платформы, под которую Unica не поставляет движков.
fn host_label() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

/// Разрешение с явно названным кешем артефактов: так его видно в тесте, а
/// переменная окружения остаётся деталью вызывающего.
fn resolve_bundled_tool_in<'a>(
    plugin_root: &Path,
    artifact_cache: Option<&Path>,
    tool_name: &str,
    target_id: &str,
    verification: impl Into<Verification<'a>>,
) -> Result<(BundledTool, PathBuf), BundledToolError> {
    let verification = verification.into();
    if let Some(cache) = artifact_cache {
        if let Some(tool) =
            resolve_from_artifact_cache(plugin_root, cache, tool_name, target_id, verification)?
        {
            return Ok((tool, cache.to_path_buf()));
        }
    }
    resolve_bundled_tool_for_target(plugin_root, tool_name, target_id, verification)
        .map(|tool| (tool, plugin_root.to_path_buf()))
}

fn read_manifest(plugin_root: &Path) -> Option<BundledManifest> {
    let manifest_path = selected_manifest_path(plugin_root);
    serde_json::from_slice(&fs::read(manifest_path).ok()?).ok()
}

/// A dev bundle belongs only to its source checkout and the exact lock that built it.
fn selected_manifest_path(plugin_root: &Path) -> PathBuf {
    let source = plugin_root.join("third-party/manifest.json");
    let is_source = fs::read(&source)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<BundledManifest>(&bytes).ok())
        .is_some_and(|manifest| manifest.source_manifest);
    if !is_source || !source_checkout_builder(plugin_root).is_file() {
        return source;
    }
    let dev = plugin_root.join(".dev-tools/manifest.json");
    let Some(manifest) = fs::read(&dev)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<BundledManifest>(&bytes).ok())
    else {
        return source;
    };
    let lock_digest = fs::read(plugin_root.join("third-party/tools.lock.json"))
        .ok()
        .map(|bytes| format!("{:x}", Sha256::digest(bytes)));
    if manifest.source_manifest
        && lock_digest.is_some()
        && manifest.source_lock_sha256 == lock_digest
    {
        dev
    } else {
        source
    }
}

/// The core manifest names the binary. A cold bootstrap installation also
/// needs an exact order for this binary in its release manifest.
pub enum DeclaredTool {
    Installed { program: PathBuf, sha256: String },
    AwaitingDelivery,
}

impl DeclaredTool {
    pub fn verified_tool(self) -> Option<BundledTool> {
        let Self::Installed { program, sha256 } = self else {
            return None;
        };
        let checksum = sha256_file(&program).ok()?;
        checksum
            .eq_ignore_ascii_case(&sha256)
            .then_some(BundledTool {
                program,
                warnings: Vec::new(),
                missing: None,
            })
    }

    pub fn available(self) -> bool {
        matches!(self, Self::AwaitingDelivery) || self.verified_tool().is_some()
    }
}

pub fn declared_tool_at_version(
    plugin_root: &Path,
    tool_name: &str,
    expected: &str,
) -> Option<DeclaredTool> {
    let target = current_target_id().ok()?;
    let cache = std::env::var_os(ARTIFACT_CACHE_ENV).map(PathBuf::from);
    declared_tool_at_version_in(
        plugin_root,
        cache.as_deref(),
        tool_name,
        target,
        expected,
        || {
            super::engine_delivery::order_for(plugin_root, tool_name)
                .map(|order| order.manifest_path)
        },
    )
}

fn declared_tool_at_version_in(
    plugin_root: &Path,
    cache: Option<&Path>,
    tool_name: &str,
    target: &str,
    expected: &str,
    delivery_manifest: impl FnOnce() -> Option<PathBuf>,
) -> Option<DeclaredTool> {
    let manifest = read_manifest(plugin_root)?;
    let mut entries = manifest.tools.iter().filter(|tool| tool.name == tool_name);
    let tool = entries.next()?;
    if manifest.source_manifest
        || tool.version.as_deref() != Some(expected)
        || entries.next().is_some()
    {
        return None;
    }
    let binary = manifest_binary(&manifest, tool_name, target).ok()?;
    if binary.sha256.len() != 64 || !binary.sha256.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let (installed, _) =
        resolve_bundled_tool_in(plugin_root, cache, tool_name, target, false).ok()?;
    if installed.warnings.is_empty() && installed.missing.is_none() {
        return Some(DeclaredTool::Installed {
            program: installed.program,
            sha256: binary.sha256,
        });
    }

    // Both layouts must really be absent. A damaged existing installation
    // cannot be advertised as a pending download.
    let cache = cache?;
    let artifact = tool.artifact.as_deref().unwrap_or(tool_name);
    let asset = manifest.artifact_assets.get(artifact)?;
    let key = artifact_delivery_key(&manifest, artifact, expected).ok()?;
    let cached_target = manifest_relative_path(cache, artifact)
        .ok()?
        .join(key)
        .join(target);
    let adjacent = manifest_relative_path(plugin_root, &binary.binary_path).ok()?;
    if !path_is_absent(&cached_target) || !path_is_absent(&adjacent) {
        return None;
    }
    let runtime = unica_artifact_delivery::RuntimeManifest::load(&delivery_manifest()?).ok()?;
    runtime.validate(env!("CARGO_PKG_VERSION")).ok()?;
    let order = runtime.artifact(artifact).ok()?;
    if order.role != unica_artifact_delivery::ArtifactRole::Engine || order.version != expected {
        return None;
    }
    let host = order.targets.get(target)?;
    let includes_binary = host.files.iter().any(|file| {
        file.executable && file.path == binary.delivered() && file.sha256 == binary.sha256
    });
    (host.asset.sha256 == asset.sha256 && includes_binary).then_some(DeclaredTool::AwaitingDelivery)
}

fn path_is_absent(path: &Path) -> bool {
    matches!(fs::symlink_metadata(path), Err(error) if error.kind() == std::io::ErrorKind::NotFound)
}

/// Движок в кеше артефактов:
/// `<кеш>/<артефакт>/<версия--sha256-поставки>/<цель>/<путь>`.
/// Отсутствие установки — не ошибка: её ещё могут доставить, и решает это
/// вызывающий, а не резолвер.
fn resolve_from_artifact_cache<'a>(
    plugin_root: &Path,
    cache: &Path,
    tool_name: &str,
    target_id: &str,
    verification: impl Into<Verification<'a>>,
) -> Result<Option<BundledTool>, BundledToolError> {
    let verification = verification.into();
    let verify = !matches!(verification, Verification::Skip);
    let Some(manifest) = read_manifest(plugin_root) else {
        return Ok(None);
    };
    if manifest.source_manifest {
        return Ok(None);
    }
    if !verification.accepts(&manifest, tool_name) {
        return Ok(None);
    }
    let version = match verification {
        Verification::Stamped(_, _) => manifest
            .tools
            .iter()
            .find(|t| t.name == tool_name)
            .and_then(|t| t.version.clone())
            .expect("verified manifest entry"),
        _ => {
            let Ok(version) = bundled_tool_version(plugin_root, tool_name) else {
                return Ok(None);
            };
            version
        }
    };
    let Ok(binary) = manifest_binary(&manifest, tool_name, target_id) else {
        return Ok(None);
    };

    let artifact = manifest
        .tools
        .iter()
        .find(|tool| tool.name == tool_name)
        .and_then(|tool| tool.artifact.clone())
        .unwrap_or_else(|| tool_name.to_string());
    let manifest_defect = || {
        BundledToolError::missing(describe_missing(
            plugin_root,
            tool_name,
            target_id,
            EngineStage::Manifest,
            None,
        ))
    };
    let delivery =
        artifact_delivery_key(&manifest, &artifact, &version).map_err(|_| manifest_defect())?;
    let target_root = cache.join(&artifact).join(delivery).join(target_id);
    let program =
        manifest_relative_path(&target_root, binary.delivered()).map_err(|_| manifest_defect())?;
    if !program.is_file() {
        return Ok(None);
    }
    if verify {
        verify_binary(
            plugin_root,
            tool_name,
            target_id,
            &program,
            &binary.sha256,
            verification,
        )?;
    }
    Ok(Some(BundledTool {
        program,
        warnings: Vec::new(),
        missing: None,
    }))
}

fn artifact_delivery_key(
    manifest: &BundledManifest,
    artifact: &str,
    version: &str,
) -> Result<String, String> {
    if manifest.source_manifest {
        return Err("source tools are built in the checkout".to_string());
    }
    let Some(asset) = manifest.artifact_assets.get(artifact) else {
        // Дерево разработки и старые тестовые фикстуры не являются релизной
        // доставкой. Их прежний путь сохраняется; опубликованный manifest
        // всегда несёт artifactAssets и получает неизменяемый ключ ниже.
        return Ok(version.to_string());
    };
    if asset.sha256.len() != 64
        || !asset
            .sha256
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(format!(
            "artifact {artifact} has invalid delivery sha256 in the Unica manifest"
        ));
    }
    Ok(format!("{version}--{}", asset.sha256))
}

/// Имя архива, в котором приезжает инструмент. Несколько инструментов делят
/// один: `archive-tools` несёт два.
pub(crate) fn artifact_for(plugin_root: &Path, tool_name: &str) -> Option<String> {
    let manifest = read_manifest(plugin_root)?;
    if manifest.source_manifest {
        return None;
    }
    let tool = manifest.tools.iter().find(|tool| tool.name == tool_name)?;
    Some(
        tool.artifact
            .clone()
            .unwrap_or_else(|| tool_name.to_string()),
    )
}

/// Лежит ли движок на диске.
///
/// Проверяется наличие файла, а не его сумма: сумму сверит запуск, а доставке
/// довольно знать, чего ещё нет. Считать хеш десятков мегабайт на каждый вызов
/// значит платить за ответ, который уже дала файловая система.
pub fn installed_engine_path(plugin_root: &Path, tool_name: &str) -> Option<PathBuf> {
    engine_path_for(plugin_root, tool_name, current_target_id().ok()?)
}

fn engine_path_for(plugin_root: &Path, tool_name: &str, target_id: &str) -> Option<PathBuf> {
    if let Some(cache) = std::env::var_os(ARTIFACT_CACHE_ENV).map(PathBuf::from) {
        if let Ok(Some(tool)) =
            resolve_from_artifact_cache(plugin_root, &cache, tool_name, target_id, false)
        {
            return Some(tool.program);
        }
    }
    let manifest = read_manifest(plugin_root)?;
    let binary = manifest_binary(&manifest, tool_name, target_id).ok()?;
    let program = manifest_relative_path(plugin_root, &binary.binary_path).ok()?;
    program.is_file().then_some(program)
}

/// Чего не хватает инструменту, чтобы запуститься. `None` — движок на месте.
///
/// Собирается из того, что уже известно поставке: имя, цель, ожидаемый путь,
/// пин версии, режим установки и шаг, на котором движка нет. Разбирать текст
/// сообщения вызывающему не придётся — поля названы, а следующий шаг зависит
/// от режима: исходный чекаут собирает инструменты сам, опубликованная
/// поставка их доставляет. Контрольная сумма здесь не считается: её сверяет
/// [`engine_absence`] на пути отказа.
pub fn missing_engine(plugin_root: &Path, tool_name: &str) -> Option<MissingEngine> {
    let Ok(target_id) = current_target_id() else {
        return Some(describe_missing(
            plugin_root,
            tool_name,
            &host_label(),
            EngineStage::Target,
            None,
        ));
    };
    missing_engine_for(plugin_root, tool_name, target_id)
}

/// Описать отсутствие для той же цели, которую разрешал вызывающий.
fn missing_engine_for(
    plugin_root: &Path,
    tool_name: &str,
    target_id: &str,
) -> Option<MissingEngine> {
    if engine_path_for(plugin_root, tool_name, target_id).is_some() {
        return None;
    }
    let stage = match read_manifest(plugin_root) {
        None => EngineStage::Manifest,
        Some(manifest) => match manifest_binary(&manifest, tool_name, target_id) {
            Ok(_) => EngineStage::Delivery,
            Err((stage, _)) => stage,
        },
    };
    Some(describe_missing(
        plugin_root,
        tool_name,
        target_id,
        stage,
        None,
    ))
}

/// Режим установки: исходный checkout собирает движки сам, опубликованная
/// поставка их доставляет.
///
/// Манифест называет режим сам. Если его нет или он не читается, режим не
/// выводится из этого: опубликованная поставка с испорченным манифестом не
/// должна получать совет собрать движок из исходников. Исходным checkout
/// считается только дерево, где рядом с плагином лежит сборщик движков.
fn install_mode_of(plugin_root: &Path) -> InstallMode {
    match read_manifest(plugin_root) {
        Some(manifest) if manifest.source_manifest => InstallMode::Source,
        Some(_) => InstallMode::Marketplace,
        None if source_checkout_builder(plugin_root).is_file() => InstallMode::Source,
        None => InstallMode::Marketplace,
    }
}

/// Сборщик движков исходного checkout: `<repo>/scripts/ci/build-unica-tools.py`
/// для плагина в `<repo>/plugins/unica`.
fn source_checkout_builder(plugin_root: &Path) -> PathBuf {
    plugin_root
        .join("..")
        .join("..")
        .join("scripts")
        .join("ci")
        .join("build-unica-tools.py")
}

/// Описание движка, которого нет на шаге `stage`. Путь, если не назван, —
/// тот, где движок оказался бы, если бы приехал.
fn describe_missing(
    plugin_root: &Path,
    tool_name: &str,
    target_id: &str,
    stage: EngineStage,
    path: Option<PathBuf>,
) -> MissingEngine {
    let install_mode = install_mode_of(plugin_root);
    let path = path
        .or_else(|| expected_engine_path(plugin_root, tool_name, target_id))
        .unwrap_or_else(|| plugin_root.join("bin").join(target_id).join(tool_name));
    MissingEngine::new(
        tool_name,
        target_id,
        path.display().to_string(),
        bundled_tool_version(plugin_root, tool_name).ok(),
        install_mode,
    )
    .at_stage(stage)
}

/// Где движок оказался бы, если бы приехал.
fn expected_engine_path(plugin_root: &Path, tool_name: &str, target_id: &str) -> Option<PathBuf> {
    if let (Some(cache), Ok(version), Some(artifact)) = (
        std::env::var_os(ARTIFACT_CACHE_ENV).map(PathBuf::from),
        bundled_tool_version(plugin_root, tool_name),
        artifact_for(plugin_root, tool_name),
    ) {
        if let Some((binary, delivery)) = read_manifest(plugin_root).and_then(|manifest| {
            let binary = manifest_binary(&manifest, tool_name, target_id).ok()?;
            let delivery = artifact_delivery_key(&manifest, &artifact, &version).ok()?;
            Some((binary, delivery))
        }) {
            let target_root = cache.join(artifact).join(delivery).join(target_id);
            return manifest_relative_path(&target_root, binary.delivered()).ok();
        }
    }
    // Манифест называет файл движка для цели сам — тот же путь, по которому
    // его ищет запуск (`engine_path_for`). Имя из `tools.lock.json` и голое
    // имя инструмента ниже — только запасной ответ без манифеста: на Windows
    // у них нет суффикса `.exe`, и отказ назвал бы не тот файл.
    if let Some(program) = read_manifest(plugin_root).and_then(|manifest| {
        let binary = manifest_binary(&manifest, tool_name, target_id).ok()?;
        manifest_relative_path(plugin_root, &binary.binary_path).ok()
    }) {
        return Some(program);
    }
    let lock_path = plugin_root.join("third-party").join("tools.lock.json");
    let lock: ToolsLock = serde_json::from_slice(&fs::read(&lock_path).ok()?).ok()?;
    let target = lock.targets.get(target_id)?;
    let tool = lock.tools.iter().find(|tool| tool.name == tool_name)?;
    Some(
        plugin_root
            .join("bin")
            .join(target_id)
            .join(format!("{}{}", tool.binary_name, target.exe)),
    )
}

fn resolve_bundled_tool_for_target<'a>(
    plugin_root: &Path,
    tool_name: &str,
    target_id: &str,
    verification: impl Into<Verification<'a>>,
) -> Result<BundledTool, BundledToolError> {
    let verification = verification.into();
    let verify = !matches!(verification, Verification::Skip);
    let absent = |stage: EngineStage| {
        BundledToolError::missing(describe_missing(
            plugin_root,
            tool_name,
            target_id,
            stage,
            None,
        ))
    };
    let manifest_path = selected_manifest_path(plugin_root);
    if !manifest_path.is_file() {
        if verify {
            return Err(absent(EngineStage::Manifest));
        }
        let reason = format!(
            "Unica third-party manifest not found: {}",
            manifest_path.display()
        );
        return resolve_from_lock_for_dry_run(plugin_root, tool_name, target_id, &reason);
    }

    // Манифест на месте, но не читается: поставка испорчена, и движка для
    // вызывающего нет так же, как без манифеста.
    let manifest: BundledManifest = fs::read_to_string(&manifest_path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .ok_or_else(|| absent(EngineStage::Manifest))?;

    let binary = match manifest_binary(&manifest, tool_name, target_id) {
        Ok(binary) => binary,
        Err((_, reason)) if !verify => {
            return resolve_from_lock_for_dry_run(plugin_root, tool_name, target_id, &reason);
        }
        Err((stage, _)) => return Err(absent(stage)),
    };
    if !verification.accepts(&manifest, tool_name) {
        return Err(absent(EngineStage::Manifest));
    }

    let program = manifest_relative_path(plugin_root, &binary.binary_path)
        .map_err(|_| absent(EngineStage::Manifest))?;
    let mut warnings = Vec::new();
    let mut missing = None;
    if verify {
        verify_binary(
            plugin_root,
            tool_name,
            target_id,
            &program,
            &binary.sha256,
            verification,
        )?;
    } else if !program.is_file() {
        warnings.push(format!(
            "dry run: bundled tool binary is not present yet: {}",
            program.display()
        ));
        missing = missing_engine_for(plugin_root, tool_name, target_id);
    }
    Ok(BundledTool {
        program,
        warnings,
        missing,
    })
}

fn manifest_binary(
    manifest: &BundledManifest,
    tool_name: &str,
    target_id: &str,
) -> Result<ManifestBinary, ManifestBinaryError> {
    let tool = manifest
        .tools
        .iter()
        .find(|tool| tool.name == tool_name)
        .ok_or_else(|| {
            (
                EngineStage::Manifest,
                format!("tool not found in manifest: {tool_name}"),
            )
        })?;

    if let Some(binaries) = &tool.binaries {
        let binary = binaries.get(target_id).ok_or_else(|| {
            let supported = binaries.keys().cloned().collect::<Vec<_>>().join(", ");
            (
                EngineStage::Target,
                format!("tool {tool_name} is not packaged for {target_id}; supported: {supported}"),
            )
        })?;
        if let Some(target_triple) = &binary.target_triple {
            let expected =
                target_triple_for_id(target_id).map_err(|error| (EngineStage::Target, error))?;
            if target_triple != expected {
                return Err((
                    EngineStage::Target,
                    format!(
                        "tool {tool_name} manifest target triple mismatch for {target_id}: {target_triple} != {expected}"
                    ),
                ));
            }
        }
        return Ok(binary.clone());
    }

    if let Some(target_triple) = &manifest.target_triple {
        let expected =
            target_triple_for_id(target_id).map_err(|error| (EngineStage::Target, error))?;
        if target_triple != expected {
            return Err((
                EngineStage::Target,
                format!("Unica ships binaries for {target_triple}; current host is {expected}."),
            ));
        }
    }
    Ok(ManifestBinary {
        target_triple: manifest.target_triple.clone(),
        binary_path: tool.binary_path.clone().ok_or_else(|| {
            (
                EngineStage::Manifest,
                format!("tool {tool_name} is missing binaryPath in third-party manifest"),
            )
        })?,
        delivered_path: tool.delivered_path.clone(),
        sha256: tool.sha256.clone().ok_or_else(|| {
            (
                EngineStage::Manifest,
                format!("tool {tool_name} is missing sha256 in third-party manifest"),
            )
        })?,
    })
}

/// Предпросмотр без манифеста строит путь по `tools.lock.json`. Если и пина
/// для цели нет, движка не описывает ни один источник поставки.
fn resolve_from_lock_for_dry_run(
    plugin_root: &Path,
    tool_name: &str,
    target_id: &str,
    reason: &str,
) -> Result<BundledTool, BundledToolError> {
    let lock_path = plugin_root.join("third-party").join("tools.lock.json");
    let absent = |stage: EngineStage| {
        BundledToolError::missing(describe_missing(
            plugin_root,
            tool_name,
            target_id,
            stage,
            None,
        ))
    };
    let lock: ToolsLock = fs::read_to_string(&lock_path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .ok_or_else(|| absent(EngineStage::Manifest))?;
    let target = lock
        .targets
        .get(target_id)
        .ok_or_else(|| absent(EngineStage::Target))?;
    let tool = lock
        .tools
        .iter()
        .find(|tool| tool.name == tool_name)
        .ok_or_else(|| absent(EngineStage::Manifest))?;
    if !tool.assets.contains_key(target_id) {
        return Err(absent(EngineStage::Target));
    }

    Ok(BundledTool {
        program: plugin_root
            .join("bin")
            .join(target_id)
            .join(format!("{}{}", tool.binary_name, target.exe)),
        warnings: vec![format!(
            "dry run: {reason}; using expected bundled binary path from tools.lock.json"
        )],
        missing: missing_engine_for(plugin_root, tool_name, target_id),
    })
}

fn verify_binary(
    plugin_root: &Path,
    tool_name: &str,
    target_id: &str,
    program: &Path,
    expected_sha: &str,
    verification: Verification<'_>,
) -> Result<(), BundledToolError> {
    let absent = |stage: EngineStage| {
        BundledToolError::missing(describe_missing(
            plugin_root,
            tool_name,
            target_id,
            stage,
            Some(program.to_path_buf()),
        ))
    };
    if !program.is_file() {
        return Err(absent(EngineStage::Delivery));
    }
    let actual = if let Verification::Stamped(result, _) = verification {
        let mut file = open_program(program).map_err(|e| BundledToolError::Io(e.to_string()))?;
        let before = file
            .stamp()
            .map_err(|e| BundledToolError::Io(e.to_string()))?;
        let sha = sha256_reader(&mut file).map_err(BundledToolError::Io)?;
        if file
            .stamp()
            .map_err(|e| BundledToolError::Io(e.to_string()))?
            != before
        {
            return Err(absent(EngineStage::Checksum));
        }
        result.set(Some(before));
        sha
    } else {
        sha256_file(program).map_err(BundledToolError::Io)?
    };
    if !actual.eq_ignore_ascii_case(expected_sha) {
        return Err(absent(EngineStage::Checksum));
    }
    Ok(())
}

fn open_program(path: &Path) -> std::io::Result<unica_workspace::read::ReadFile> {
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(std::io::ErrorKind::InvalidInput.into());
    };
    unica_workspace::read::open_directory_reader(parent)?.open_regular_child(name)
}

pub fn program_stamp(path: &Path) -> std::io::Result<FileStamp> {
    open_program(path)?.stamp()
}

fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file = fs::File::open(path)
        .map_err(|err| format!("failed to open bundled tool for checksum: {err}"))?;
    sha256_reader(&mut file)
}

fn sha256_reader(file: &mut impl Read) -> Result<String, String> {
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 1024 * 64];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|err| format!("failed to read bundled tool for checksum: {err}"))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn manifest_relative_path(plugin_root: &Path, relative: &str) -> Result<PathBuf, String> {
    let path = Path::new(relative);
    if path.is_absolute() {
        return Err(format!(
            "manifest binaryPath must be relative to plugin root: {relative}"
        ));
    }
    for component in path.components() {
        match component {
            Component::Normal(_) | Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!(
                    "manifest binaryPath must stay inside plugin root: {relative}"
                ));
            }
        }
    }
    Ok(plugin_root.join(path))
}

fn target_triple_for_id(target_id: &str) -> Result<&'static str, String> {
    match target_id {
        "darwin-arm64" => Ok("aarch64-apple-darwin"),
        "linux-x64" => Ok("x86_64-unknown-linux-gnu"),
        "win-x64" => Ok("x86_64-pc-windows-msvc"),
        other => Err(format!("unsupported Unica bundled target: {other}")),
    }
}

#[cfg(test)]
mod medium_tests {
    use super::*;
    use std::fs;
    use std::path::Path;

    #[test]
    fn project_history_pin_never_borrows_a_version_from_another_manifest() {
        let plugin = temp_plugin_root("history-version");
        let root = unica_workspace::paths::normalize_path_identity(&plugin).unwrap();
        write_manifest_with_bsl_analyzer(&root);
        let stamp = std::cell::Cell::new(None);
        let checked = || {
            resolve_bundled_tool_for_target(
                &root,
                "bsl-analyzer",
                "win-x64",
                Verification::Stamped(&stamp, &|v| v == "test"),
            )
        };
        assert!(checked().is_ok());
        let path = root.join("third-party/manifest.json");
        let mut doc: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        fs::write(
            root.join("third-party/tools.lock.json"),
            r#"{"tools":[{"name":"bsl-analyzer","version":"test"}]}"#,
        )
        .unwrap();
        for version in [serde_json::Value::Null, serde_json::json!("old")] {
            doc["tools"][0]["version"] = version;
            fs::write(&path, serde_json::to_vec(&doc).unwrap()).unwrap();
            stamp.set(None);
            assert!(checked().is_err());
            assert!(stamp.get().is_none());
        }
    }

    #[test]
    fn verification_remembers_the_hashed_file_even_if_its_name_is_reused() {
        let plugin = temp_plugin_root("stamp-target");
        let root = unica_workspace::paths::normalize_path_identity(&plugin).unwrap();
        write_manifest_with_bsl_analyzer(&root);
        let stamp = std::cell::Cell::new(None);
        let tool = resolve_bundled_tool_for_target(
            &root,
            "bsl-analyzer",
            "win-x64",
            Verification::Stamped(&stamp, &|v| v == "test"),
        )
        .unwrap();
        let path = tool.program;
        let verified = stamp.get().unwrap();
        assert_eq!(program_stamp(&path).unwrap(), verified);
        let replacement = vec![42; fs::metadata(&path).unwrap().len() as usize];
        fs::rename(&path, root.join("previous")).unwrap();
        fs::write(&path, replacement).unwrap();
        assert_ne!(program_stamp(&path).unwrap(), verified);
        assert!(resolve_bundled_tool_for_target(
            &root,
            "bsl-analyzer",
            "win-x64",
            Verification::Stamped(&stamp, &|v| v == "test"),
        )
        .is_err());
    }

    #[test]
    fn resolves_windows_binary_from_manifest_without_script_wrapper() {
        let plugin_root = temp_plugin_root("win-target");
        write_manifest_with_bsl_analyzer(&plugin_root);

        assert_eq!(
            bundled_tool_version(&plugin_root, "bsl-analyzer").unwrap(),
            "test"
        );
        let tool =
            resolve_bundled_tool_for_target(&plugin_root, "bsl-analyzer", "win-x64", true).unwrap();

        assert_eq!(
            tool.program,
            plugin_root.join("bin/win-x64/bsl-analyzer.exe")
        );
        assert!(!tool
            .program
            .components()
            .any(|component| component.as_os_str() == "scripts"));
        assert!(!tool.program.to_string_lossy().ends_with(".ps1"));
        assert!(!tool.program.to_string_lossy().ends_with(".sh"));
    }

    #[test]
    fn source_checkout_resolves_dev_bundle_and_rejects_stale_lock() {
        let plugin = temp_plugin_root("dev-overlay");
        let builder = source_checkout_builder(&plugin);
        fs::create_dir_all(builder.parent().unwrap()).unwrap();
        fs::write(builder, "").unwrap();
        fs::write(
            plugin.join("third-party/manifest.json"),
            r#"{"sourceManifest":true,"tools":[]}"#,
        )
        .unwrap();
        let lock = br#"{"targets":{"linux-x64":{"exe":""}},"tools":[{"name":"v8-runner","version":"current","binaryName":"v8-runner","assets":{"linux-x64":{}}}]}"#;
        fs::write(plugin.join("third-party/tools.lock.json"), lock).unwrap();
        let relative = ".dev-tools/build-1/bin/linux-x64/v8-runner";
        let binary = plugin.join(relative);
        fs::create_dir_all(binary.parent().unwrap()).unwrap();
        fs::write(&binary, b"runner").unwrap();
        let manifest = serde_json::json!({
            "sourceManifest": true, "sourceLockSha256": format!("{:x}", Sha256::digest(lock)),
            "tools": [{"name":"v8-runner", "version":"current", "binaryPath":relative,
                "sha256": format!("{:x}", Sha256::digest(b"runner"))}]
        });
        fs::write(
            plugin.join(".dev-tools/manifest.json"),
            manifest.to_string(),
        )
        .unwrap();
        let cache = plugin.join("cache");
        let cached_binary = cache.join("v8-runner/current/linux-x64").join(relative);
        fs::create_dir_all(cached_binary.parent().unwrap()).unwrap();
        fs::write(&cached_binary, b"runner").unwrap();
        assert!(
            resolve_from_artifact_cache(&plugin, &cache, "v8-runner", "linux-x64", true)
                .unwrap()
                .is_none()
        );
        let (tool, root) =
            resolve_bundled_tool_in(&plugin, Some(&cache), "v8-runner", "linux-x64", true).unwrap();
        assert_eq!(tool.program, binary);
        assert_eq!(root, plugin.as_path());
        assert_eq!(
            engine_path_for(&plugin, "v8-runner", "linux-x64"),
            Some(binary.clone())
        );
        for verify in [false, true] {
            let tool =
                resolve_bundled_tool_for_target(&plugin, "v8-runner", "linux-x64", verify).unwrap();
            assert_eq!(tool.program, binary);
            assert!(tool.missing.is_none());
        }
        assert_eq!(
            bundled_tool_version(&plugin, "v8-runner").unwrap(),
            "current"
        );
        assert_eq!(
            expected_engine_path(&plugin, "v8-runner", "linux-x64"),
            Some(binary.clone())
        );
        assert_eq!(install_mode_of(&plugin), InstallMode::Source);
        assert_eq!(artifact_for(&plugin, "v8-runner"), None);
        fs::write(&binary, b"corrupt").unwrap();
        let error =
            resolve_bundled_tool_for_target(&plugin, "v8-runner", "linux-x64", true).unwrap_err();
        assert_eq!(stage_of(&error), Some(EngineStage::Checksum));
        fs::write(
            plugin.join("third-party/tools.lock.json"),
            [lock.as_slice(), b" "].concat(),
        )
        .unwrap();
        let error =
            resolve_bundled_tool_for_target(&plugin, "v8-runner", "linux-x64", true).unwrap_err();
        assert_eq!(stage_of(&error), Some(EngineStage::Manifest));
        let preview =
            resolve_bundled_tool_for_target(&plugin, "v8-runner", "linux-x64", false).unwrap();
        assert_eq!(preview.program, plugin.join("bin/linux-x64/v8-runner"));
        // An installed manifest owns resolution even if a dev overlay is present.
        write_manifest_with_bsl_analyzer(&plugin);
        assert!(resolve_bundled_tool_for_target(&plugin, "v8-runner", "linux-x64", true).is_err());
    }

    #[test]
    fn installed_version_requires_manifest_evidence_even_with_a_matching_tools_lock() {
        let root = temp_plugin_root("installed-version-evidence");
        write_manifest_with_bsl_analyzer(&root);
        let path = root.join("third-party/manifest.json");
        let original = fs::read(&path).unwrap();
        let mut manifest: serde_json::Value = serde_json::from_slice(&original).unwrap();
        fs::write(
            root.join("third-party/tools.lock.json"),
            r#"{"targets":{},"tools":[{"name":"bsl-analyzer","version":"test","binaryName":"bsl-analyzer"}]}"#,
        ).unwrap();
        let declared = || declared_tool_at_version(&root, "bsl-analyzer", "test");
        assert!(declared().and_then(DeclaredTool::verified_tool).is_some());
        manifest["tools"][0]
            .as_object_mut()
            .unwrap()
            .remove("version");
        fs::write(&path, manifest.to_string()).unwrap();
        assert_eq!(bundled_tool_version(&root, "bsl-analyzer").unwrap(), "test");
        assert!(declared().is_none());

        let mut manifest: serde_json::Value = serde_json::from_slice(&original).unwrap();
        let duplicate = manifest["tools"][0].clone();
        manifest["tools"].as_array_mut().unwrap().push(duplicate);
        fs::write(&path, manifest.to_string()).unwrap();
        assert!(declared().is_none());

        let mut manifest: serde_json::Value = serde_json::from_slice(&original).unwrap();
        manifest["sourceManifest"] = serde_json::json!(true);
        fs::write(&path, manifest.to_string()).unwrap();
        assert!(declared().is_none());
    }

    #[test]
    fn dry_run_resolves_expected_binary_path_from_tools_lock_for_source_manifest() {
        let plugin_root = temp_plugin_root("source-manifest");
        fs::write(
            plugin_root.join("third-party/manifest.json"),
            r#"{"schemaVersion":2,"sourceManifest":true,"tools":[]}"#,
        )
        .unwrap();
        fs::write(
            plugin_root.join("third-party/tools.lock.json"),
            r#"{
  "schemaVersion": 1,
  "targets": {
    "linux-x64": {
      "targetTriple": "x86_64-unknown-linux-gnu",
      "exe": ""
    }
  },
  "tools": [
    {
      "name": "v8-runner",
      "binaryName": "v8-runner",
      "assets": {"linux-x64": {"assetName": "v8-runner"}}
    }
  ]
}"#,
        )
        .unwrap();

        let tool =
            resolve_bundled_tool_for_target(&plugin_root, "v8-runner", "linux-x64", false).unwrap();

        assert_eq!(tool.program, plugin_root.join("bin/linux-x64/v8-runner"));
        assert!(tool
            .warnings
            .iter()
            .any(|warning| warning.contains("dry run")));
        assert!(!tool.program.to_string_lossy().contains("run-v8-runner.sh"));
    }

    #[test]
    fn rejects_checksum_mismatch_before_execution() {
        let plugin_root = temp_plugin_root("checksum");
        write_manifest_with_bsl_analyzer(&plugin_root);
        fs::write(
            plugin_root.join("bin/darwin-arm64/bsl-analyzer"),
            "different",
        )
        .unwrap();

        let error =
            resolve_bundled_tool_for_target(&plugin_root, "bsl-analyzer", "darwin-arm64", true)
                .unwrap_err();

        assert_eq!(stage_of(&error), Some(EngineStage::Checksum), "{error}");
    }

    #[test]
    fn an_engine_is_taken_from_the_artifact_cache_when_one_is_named() {
        // Разрез поставки уносит движки из каталога плагина: они лежат в кеше
        // под личностью поставки, и рантайм обязан находить их там.
        let plugin_root = temp_plugin_root("artifact-cache");
        write_manifest_with_bsl_analyzer(&plugin_root);
        let cache = plugin_root.join("..").join("artifact-cache");
        let installed = cache
            .join("bsl-analyzer")
            .join("test")
            .join("darwin-arm64")
            .join("bin/darwin-arm64");
        fs::create_dir_all(&installed).unwrap();
        fs::write(installed.join("bsl-analyzer"), "darwin-binary").unwrap();

        let (tool, install_root) = resolve_bundled_tool_in(
            &plugin_root,
            Some(cache.as_path()),
            "bsl-analyzer",
            "darwin-arm64",
            true,
        )
        .unwrap();

        assert_eq!(install_root, cache);
        assert_eq!(tool.program, installed.join("bsl-analyzer"));
        let verified = || {
            declared_tool_at_version_in(
                &plugin_root,
                Some(&cache),
                "bsl-analyzer",
                "darwin-arm64",
                "test",
                || panic!("an installed engine does not need a delivery order"),
            )
            .and_then(DeclaredTool::verified_tool)
        };
        assert_eq!(verified().unwrap().program, tool.program);
        fs::write(installed.join("bsl-analyzer"), "stale cached engine").unwrap();
        assert!(
            verified().is_none(),
            "the adjacent copy cannot vouch for a damaged cached engine"
        );
    }

    #[test]
    fn without_an_artifact_cache_the_engine_is_still_found_beside_the_plugin() {
        // Дерево разработки живёт без кеша артефактов, и прежний путь остаётся.
        let plugin_root = temp_plugin_root("no-artifact-cache");
        write_manifest_with_bsl_analyzer(&plugin_root);

        let (tool, install_root) =
            resolve_bundled_tool_in(&plugin_root, None, "bsl-analyzer", "darwin-arm64", true)
                .unwrap();

        assert_eq!(install_root, plugin_root.as_path());
        assert_eq!(
            tool.program,
            plugin_root.join("bin/darwin-arm64/bsl-analyzer")
        );
    }

    #[test]
    fn tools_sharing_one_archive_resolve_to_one_artifact() {
        // archive-tools несёт два инструмента в одном файле на 69 МБ: кеш по
        // имени инструмента скачал бы его дважды.
        let plugin_root = temp_plugin_root("shared-artifact");
        fs::create_dir_all(plugin_root.join("bin/darwin-arm64")).unwrap();
        fs::write(
            plugin_root.join("bin/darwin-arm64/archive-tool-index"),
            "index",
        )
        .unwrap();
        fs::write(
            plugin_root.join("third-party/manifest.json"),
            r#"{
  "schemaVersion": 2,
  "targetTriple": "aarch64-apple-darwin",
  "tools": [
    {
      "name": "archive-tool-index",
      "version": "1.33.0",
      "artifact": "archive-tools",
      "binaryPath": "bin/darwin-arm64/archive-tool-index",
      "sha256": "3c9b8f2e6d1a4c7b0e5f8a2d6c9b3e7f1a4d8c2b5e9f3a7d1c4b8e2f6a9d3c7b"
    }
  ]
}"#,
        )
        .unwrap();
        let cache = plugin_root.join("..").join("shared-cache");
        let installed = cache
            .join("archive-tools")
            .join("1.33.0")
            .join("darwin-arm64")
            .join("bin/darwin-arm64");
        fs::create_dir_all(&installed).unwrap();
        fs::write(installed.join("archive-tool-index"), "index").unwrap();

        let (tool, install_root) = resolve_bundled_tool_in(
            &plugin_root,
            Some(cache.as_path()),
            "archive-tool-index",
            "darwin-arm64",
            false,
        )
        .unwrap();

        assert_eq!(install_root, cache);
        assert_eq!(
            tool.program,
            installed.join("archive-tool-index"),
            "путь строится по артефакту, а не по имени инструмента"
        );
    }

    pub(super) fn stage_of(error: &BundledToolError) -> Option<EngineStage> {
        match error {
            BundledToolError::Missing(engine) => Some(engine.stage),
            BundledToolError::Io(_) => None,
        }
    }

    pub(super) fn temp_plugin_root(
        name: &str,
    ) -> crate::infrastructure::temp_test_root::TempTestRoot {
        let plugin_root = crate::infrastructure::temp_test_root::TempTestRoot::new(
            &format!("unica-bundled-tools-{name}"),
            "plugins/unica",
        );
        fs::create_dir_all(plugin_root.join("third-party")).unwrap();
        fs::create_dir_all(plugin_root.join("skills")).unwrap();
        plugin_root
    }

    /// Цель, на которой идёт прогон. Резолвер движка смотрит на неё, а не на
    /// ту, что назвал тест, поэтому фикстура обязана её покрывать: иначе набор
    /// зелен только на машине автора.
    pub(super) fn host_target() -> &'static str {
        crate::infrastructure::platform::current_target_id().expect("цель поддержана")
    }

    /// Путь бинаря инструмента для цели прогона.
    pub(super) fn host_binary(tool: &str) -> String {
        let target = host_target();
        let exe = if target == "win-x64" { ".exe" } else { "" };
        format!("bin/{target}/{tool}{exe}")
    }

    pub(super) fn write_manifest_with_bsl_analyzer(plugin_root: &Path) {
        fs::create_dir_all(plugin_root.join("bin/win-x64")).unwrap();
        fs::create_dir_all(plugin_root.join("bin/darwin-arm64")).unwrap();
        fs::create_dir_all(plugin_root.join("bin/linux-x64")).unwrap();
        fs::write(
            plugin_root.join("bin/linux-x64/bsl-analyzer"),
            "linux-binary",
        )
        .unwrap();
        fs::write(
            plugin_root.join("bin/win-x64/bsl-analyzer.exe"),
            "win-binary",
        )
        .unwrap();
        fs::write(
            plugin_root.join("bin/darwin-arm64/bsl-analyzer"),
            "darwin-binary",
        )
        .unwrap();
        fs::write(
            plugin_root.join("third-party/manifest.json"),
            r#"{
  "schemaVersion": 2,
  "tools": [
    {
      "name": "bsl-analyzer",
      "version": "test",
      "binaries": {
        "win-x64": {
          "targetTriple": "x86_64-pc-windows-msvc",
          "binaryPath": "bin/win-x64/bsl-analyzer.exe",
          "sha256": "81202f8a7e65792b816fb962ae81f4c7d91e6be81fc691db7fbf942455c1bc80"
        },
        "darwin-arm64": {
          "targetTriple": "aarch64-apple-darwin",
          "binaryPath": "bin/darwin-arm64/bsl-analyzer",
          "sha256": "e4002e1adb76d4e2bb4846ab27463ff6368d18b727eb2bd519e1579f0baf491b"
        },
        "linux-x64": {
          "targetTriple": "x86_64-unknown-linux-gnu",
          "binaryPath": "bin/linux-x64/bsl-analyzer",
          "sha256": "8e05650e3597d536838387f4fb4f08fbd95624760f1ce44bbff4e35de8a353e8"
        }
      }
    }
  ]
}"#,
        )
        .unwrap();
    }
}

#[cfg(test)]
mod medium_delivery_tests {
    use super::*;
    use std::fs;

    fn assert_cold_engine_requires_the_matching_order(
        plugin: &Path,
        cache: &Path,
        runtime: &unica_artifact_delivery::RuntimeManifest,
        target: &str,
    ) {
        let runtime_path = plugin.join("runtime-manifest.json");
        let declared = || {
            declared_tool_at_version_in(
                plugin,
                Some(cache),
                "archive-tool-server",
                target,
                "1.33.0",
                || Some(runtime_path.clone()),
            )
        };
        let valid = serde_json::to_value(runtime).unwrap();
        let artifact = "/artifacts/archive-tools";
        let host = format!("{artifact}/targets/{target}");
        for (field, value) in [
            (format!("{artifact}/version"), serde_json::json!("older")),
            (
                format!("{host}/asset/sha256"),
                serde_json::json!("b".repeat(64)),
            ),
            (
                format!("{host}/files/0/sha256"),
                serde_json::json!("b".repeat(64)),
            ),
            (
                format!("{host}/files/0/executable"),
                serde_json::json!(false),
            ),
        ] {
            let mut mismatched = valid.clone();
            *mismatched.pointer_mut(&field).unwrap() = value;
            fs::write(&runtime_path, mismatched.to_string()).unwrap();
            assert!(declared().is_none(), "{field}");
        }
        let mut missing = valid.clone();
        missing["artifacts"]["archive-tools"]["targets"]
            .as_object_mut()
            .unwrap()
            .remove(target);
        fs::write(&runtime_path, missing.to_string()).unwrap();
        assert!(declared().is_none());

        fs::write(&runtime_path, valid.to_string()).unwrap();
        assert!(matches!(declared(), Some(DeclaredTool::AwaitingDelivery)));
        let order = &runtime.artifacts["archive-tools"];
        let release = &order.targets[target];
        let install_root = cache
            .join("archive-tools")
            .join(format!("{}--{}", order.version, release.asset.sha256))
            .join(target);
        // Discovery left the cache untouched. An incomplete existing installation
        // or a file with different bytes must not turn back into a pending order.
        assert!(!install_root.exists());
        fs::create_dir_all(&install_root).unwrap();
        assert!(declared().is_none());
        let program = install_root.join(&release.files[0].path);
        fs::write(&program, b"different engine").unwrap();
        assert!(!declared().unwrap().available());
        fs::remove_file(program).unwrap();
        fs::remove_dir(install_root).unwrap();
    }

    #[test]
    fn installer_and_runtime_resolve_both_tools_from_one_immutable_delivery() {
        use flate2::write::GzEncoder;
        use flate2::Compression;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        use unica_artifact_delivery::{
            BootstrapError, DownloadObserver, Downloader, HostTarget, RuntimeInstaller,
            RuntimeManifest, SilentDownload,
        };

        struct PublishedAssets {
            archives: BTreeMap<String, Vec<u8>>,
            calls: AtomicUsize,
        }

        impl Downloader for PublishedAssets {
            fn download(
                &self,
                url: &str,
                destination: &Path,
                observer: &dyn DownloadObserver,
            ) -> Result<(), BootstrapError> {
                let name = url.rsplit('/').next().unwrap();
                let bytes = &self.archives[name];
                fs::write(destination, bytes)?;
                observer.transferred(bytes.len() as u64, Some(bytes.len() as u64));
                self.calls.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        }

        fn archive(entries: &[(&str, &[u8])]) -> Vec<u8> {
            let encoder = GzEncoder::new(Vec::new(), Compression::default());
            let mut builder = tar::Builder::new(encoder);
            for (name, bytes) in entries {
                let mut header = tar::Header::new_gnu();
                header.set_size(bytes.len() as u64);
                header.set_mode(0o755);
                header.set_cksum();
                builder.append_data(&mut header, name, *bytes).unwrap();
            }
            builder.into_inner().unwrap().finish().unwrap()
        }

        let root = tempfile::tempdir().unwrap();
        let plugin = root.path().join("plugin");
        fs::create_dir_all(plugin.join("third-party")).unwrap();
        let cache = root.path().join("cache");
        let script = b"#!/bin/sh\nprintf 'provider-started\\n'\n";
        let file_sha = format!("{:x}", Sha256::digest(script));
        let mut archives = BTreeMap::new();
        let mut engine_targets = serde_json::Map::new();
        let mut analyzer_targets = serde_json::Map::new();
        let mut core_targets = serde_json::Map::new();
        let mut mcp_binaries = serde_json::Map::new();
        let mut index_binaries = serde_json::Map::new();
        let mut analyzer_binaries = serde_json::Map::new();
        for host in HostTarget::ALL {
            let target = host.as_str();
            let suffix = if target == "win-x64" { ".exe" } else { "" };
            let mcp = format!("archive-tool-server{suffix}");
            let index = format!("archive-tool-index{suffix}");
            let bytes = archive(&[(mcp.as_str(), script), (index.as_str(), script)]);
            let asset_name = format!("archive-tools-{target}.tar.gz");
            let asset_sha = format!("{:x}", Sha256::digest(&bytes));
            archives.insert(asset_name.clone(), bytes);
            let analyzer_name = format!("bsl-analyzer-{target}{suffix}");
            archives.insert(analyzer_name.clone(), script.to_vec());
            analyzer_targets.insert(target.to_owned(), serde_json::json!({
                "asset": {
                    "name": analyzer_name,
                    "url": format!("https://github.com/IngvarConsulting/unica-toolchain/releases/download/bsl-analyzer-v0.2.67-build.1/{analyzer_name}"),
                    "mediaType": "application/octet-stream",
                    "sha256": file_sha,
                },
                "files": [{"path": format!("bin/{target}/bsl-analyzer{suffix}"), "sha256": file_sha, "executable": true}],
            }));
            analyzer_binaries.insert(
                target.to_owned(),
                serde_json::json!({
                    "binaryPath": format!("bin/{target}/bsl-analyzer{suffix}"),
                    "deliveredPath": format!("bin/{target}/bsl-analyzer{suffix}"),
                    "sha256": file_sha,
                }),
            );
            engine_targets.insert(target.to_owned(), serde_json::json!({
                "asset": {
                    "name": asset_name,
                    "url": format!("https://github.com/IngvarConsulting/unica-toolchain/releases/download/archive-tools-v1.33.0-build.3/{asset_name}"),
                    "mediaType": "application/gzip",
                    "sha256": asset_sha,
                },
                "files": [
                    {"path": mcp, "sha256": file_sha, "executable": true},
                    {"path": index, "sha256": file_sha, "executable": true},
                ],
            }));
            let core_exe = if target == "win-x64" {
                "unica.exe"
            } else {
                "unica"
            };
            let core_path = format!("bin/{target}/{core_exe}");
            let core_asset = format!("unica-runtime-{target}.tar.gz");
            core_targets.insert(target.to_owned(), serde_json::json!({
                "asset": {
                    "name": core_asset,
                    "url": format!("https://github.com/IngvarConsulting/unica/releases/download/v{}/{core_asset}", env!("CARGO_PKG_VERSION")),
                    "mediaType": "application/gzip",
                    "sha256": "0".repeat(64),
                },
                "files": [{"path": core_path, "sha256": "0".repeat(64), "executable": true}],
                "entrypoint": core_path,
            }));
            for (binaries, name) in [(&mut mcp_binaries, mcp), (&mut index_binaries, index)] {
                binaries.insert(
                    target.to_owned(),
                    serde_json::json!({
                        "binaryPath": format!("bin/{target}/{name}"),
                        "deliveredPath": name,
                        "sha256": file_sha,
                    }),
                );
            }
        }

        let runtime: RuntimeManifest = serde_json::from_value(serde_json::json!({
            "schemaVersion": 2,
            "pluginVersion": env!("CARGO_PKG_VERSION"),
            "source": {
                "repository": "https://github.com/IngvarConsulting/unica",
                "commit": "0".repeat(40),
            },
            "release": {
                "repository": "https://github.com/IngvarConsulting/unica",
                "tag": format!("v{}", env!("CARGO_PKG_VERSION")),
            },
            "artifacts": {
                "unica": {"version": env!("CARGO_PKG_VERSION"), "role": "core", "targets": core_targets},
                "archive-tools": {"version": "1.33.0", "role": "engine", "targets": engine_targets},
                "bsl-analyzer": {"version": "0.2.67", "role": "engine", "targets": analyzer_targets},
            },
        }))
        .unwrap();
        runtime.validate(env!("CARGO_PKG_VERSION")).unwrap();
        let downloader = Arc::new(PublishedAssets {
            archives,
            calls: AtomicUsize::new(0),
        });
        let installer =
            RuntimeInstaller::new(cache.clone(), env!("CARGO_PKG_VERSION"), downloader.clone());

        for host in HostTarget::ALL {
            let target = host.as_str();
            let asset = &runtime
                .artifact_target("archive-tools", host)
                .unwrap()
                .asset;
            let analyzer_asset = &runtime.artifact_target("bsl-analyzer", host).unwrap().asset;
            let plugin_manifest = serde_json::json!({
                "schemaVersion": 2,
                "artifactAssets": {"archive-tools": asset, "bsl-analyzer": analyzer_asset},
                "tools": [
                    {"name": "archive-tool-index", "artifact": "archive-tools", "version": "1.33.0", "binaries": index_binaries},
                    {"name": "archive-tool-server", "artifact": "archive-tools", "version": "1.33.0", "binaries": mcp_binaries},
                    {"name": "bsl-analyzer", "version": "0.2.67", "binaries": analyzer_binaries},
                ],
            });
            fs::write(
                plugin.join("third-party/manifest.json"),
                plugin_manifest.to_string(),
            )
            .unwrap();
            assert_cold_engine_requires_the_matching_order(&plugin, &cache, &runtime, target);
            let installed = installer
                .ensure_artifact(&runtime, "archive-tools", host, &SilentDownload)
                .unwrap();
            assert_eq!(
                installed,
                cache
                    .join("archive-tools")
                    .join(format!("1.33.0--{}", asset.sha256))
                    .join(target)
            );
            for tool in ["archive-tool-index", "archive-tool-server"] {
                let resolved = resolve_from_artifact_cache(&plugin, &cache, tool, target, true)
                    .unwrap()
                    .expect("installed tool is resolved");
                assert!(resolved.program.starts_with(&installed));
                assert_eq!(fs::read(&resolved.program).unwrap(), script);
                if target != "win-x64"
                    && target == crate::infrastructure::platform::current_target_id().unwrap()
                    && tool == "archive-tool-server"
                {
                    let output = std::process::Command::new(&resolved.program)
                        .output()
                        .unwrap();
                    assert!(output.status.success());
                    assert_eq!(output.stdout, b"provider-started\n");
                }
            }
            installer
                .ensure_artifact(&runtime, "archive-tools", host, &SilentDownload)
                .unwrap();
            let analyzer_root = installer
                .ensure_artifact(&runtime, "bsl-analyzer", host, &SilentDownload)
                .unwrap();
            assert_eq!(
                analyzer_root,
                cache
                    .join("bsl-analyzer")
                    .join(format!("0.2.67--{}", analyzer_asset.sha256))
                    .join(target)
            );
            let analyzer =
                resolve_from_artifact_cache(&plugin, &cache, "bsl-analyzer", target, true)
                    .unwrap()
                    .expect("installed bsl-analyzer is resolved");
            assert!(analyzer.program.starts_with(&analyzer_root));
            assert_eq!(fs::read(&analyzer.program).unwrap(), script);
            installer
                .ensure_artifact(&runtime, "bsl-analyzer", host, &SilentDownload)
                .unwrap();
        }
        assert_eq!(downloader.calls.load(Ordering::SeqCst), 6);
    }

    #[test]
    fn artifact_cache_resolution_uses_the_delivery_digest_not_only_the_version() {
        let plugin_root = medium_tests::temp_plugin_root("immutable-cache-identity");
        fs::write(
            plugin_root.join("third-party/manifest.json"),
            r#"{
  "schemaVersion": 2,
  "artifactAssets": {
    "bsl-analyzer": {
      "repository": "https://github.com/IngvarConsulting/unica-toolchain",
      "tag": "bsl-analyzer-v0.2.67-build.2",
      "name": "bsl-analyzer-darwin-arm64",
      "mediaType": "application/octet-stream",
      "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
    }
  },
  "tools": [{
    "name": "bsl-analyzer",
    "version": "0.2.67",
    "binaries": {
      "darwin-arm64": {
        "targetTriple": "aarch64-apple-darwin",
        "binaryPath": "bin/darwin-arm64/bsl-analyzer",
        "deliveredPath": "bsl-analyzer-darwin-arm64",
        "sha256": "e4002e1adb76d4e2bb4846ab27463ff6368d18b727eb2bd519e1579f0baf491b"
      }
    }
  }]
}"#,
        )
        .unwrap();
        let cache = plugin_root.join("..").join("immutable-cache");
        let stale = cache.join("bsl-analyzer/0.2.67/darwin-arm64/bsl-analyzer-darwin-arm64");
        let current = cache.join(
            "bsl-analyzer/0.2.67--aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/darwin-arm64/bsl-analyzer-darwin-arm64",
        );
        fs::create_dir_all(stale.parent().unwrap()).unwrap();
        fs::write(&stale, "old-build").unwrap();
        fs::create_dir_all(current.parent().unwrap()).unwrap();
        fs::write(&current, "current-build").unwrap();

        let found = resolve_from_artifact_cache(
            &plugin_root,
            &cache,
            "bsl-analyzer",
            "darwin-arm64",
            false,
        )
        .unwrap()
        .expect("current delivery is installed");

        assert_eq!(found.program, current);
    }

    #[test]
    fn an_engine_in_the_artifact_cache_counts_as_installed() {
        let plugin_root = medium_tests::temp_plugin_root("installed-in-cache");
        medium_tests::write_manifest_with_bsl_analyzer(&plugin_root);
        let cache = plugin_root.join("..").join("installed-cache");
        let installed = cache
            .join("bsl-analyzer")
            .join("test")
            .join("darwin-arm64")
            .join("bin/darwin-arm64");
        fs::create_dir_all(&installed).unwrap();
        fs::write(installed.join("bsl-analyzer"), "darwin-binary").unwrap();

        let found = resolve_from_artifact_cache(
            &plugin_root,
            cache.as_path(),
            "bsl-analyzer",
            "darwin-arm64",
            false,
        )
        .unwrap();

        assert_eq!(
            found.map(|tool| tool.program),
            Some(installed.join("bsl-analyzer"))
        );
    }

    #[test]
    fn a_delivered_engine_lies_where_the_toolchain_packed_it() {
        // Тулчейн издаёт архив своей раскладкой, и переупаковка ради раскладки
        // плагина вернула бы ту самую копию, от которой ушли. Кеш повторяет
        // архив, а не дерево разработки.
        let plugin_root = medium_tests::temp_plugin_root("delivered-layout");
        fs::write(
            plugin_root.join("third-party/manifest.json"),
            r#"{
  "schemaVersion": 2,
  "tools": [
    {
      "name": "archive-tool-server",
      "version": "1.33.0",
      "artifact": "archive-tools",
      "binaries": {
        "darwin-arm64": {
          "targetTriple": "aarch64-apple-darwin",
          "binaryPath": "bin/darwin-arm64/archive-tool-server",
          "deliveredPath": "archive-tool-server",
          "sha256": "e4002e1adb76d4e2bb4846ab27463ff6368d18b727eb2bd519e1579f0baf491b"
        }
      }
    }
  ]
}"#,
        )
        .unwrap();
        let cache = plugin_root.join("..").join("delivered-cache");
        let installed = cache
            .join("archive-tools")
            .join("1.33.0")
            .join("darwin-arm64");
        fs::create_dir_all(&installed).unwrap();
        fs::write(installed.join("archive-tool-server"), "engine").unwrap();

        let found = resolve_from_artifact_cache(
            &plugin_root,
            cache.as_path(),
            "archive-tool-server",
            "darwin-arm64",
            false,
        )
        .unwrap();

        assert_eq!(
            found.map(|tool| tool.program),
            Some(installed.join("archive-tool-server"))
        );
    }

    #[test]
    fn a_delivered_path_cannot_escape_the_verified_cache_root() {
        let plugin_root = medium_tests::temp_plugin_root("delivered-path-traversal");
        fs::write(
            plugin_root.join("third-party/manifest.json"),
            r#"{
  "schemaVersion": 2,
  "tools": [{
    "name": "bsl-analyzer",
    "version": "0.2.67",
    "binaries": {
      "darwin-arm64": {
        "targetTriple": "aarch64-apple-darwin",
        "binaryPath": "bin/darwin-arm64/bsl-analyzer",
        "deliveredPath": "../../outside-engine",
        "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
      }
    }
  }]
}"#,
        )
        .unwrap();
        let cache = plugin_root.join("..").join("delivered-path-cache");
        let target_root = cache.join("bsl-analyzer/0.2.67/darwin-arm64");
        fs::create_dir_all(&target_root).unwrap();
        fs::write(cache.join("bsl-analyzer/outside-engine"), b"outside").unwrap();

        let error = resolve_from_artifact_cache(
            &plugin_root,
            &cache,
            "bsl-analyzer",
            "darwin-arm64",
            false,
        )
        .expect_err("deliveredPath traversal must fail closed");

        assert_eq!(
            medium_tests::stage_of(&error),
            Some(EngineStage::Manifest),
            "{error}"
        );
    }

    #[test]
    fn a_tree_without_a_delivered_path_keeps_the_path_it_has() {
        // Дерево разработки собирает инструменты на месте: доставки не было,
        // и раскладка остаётся его собственной.
        let plugin_root = medium_tests::temp_plugin_root("no-delivered-path");
        medium_tests::write_manifest_with_bsl_analyzer(&plugin_root);
        let cache = plugin_root.join("..").join("legacy-cache");
        let installed = cache
            .join("bsl-analyzer")
            .join("test")
            .join("darwin-arm64")
            .join("bin/darwin-arm64");
        fs::create_dir_all(&installed).unwrap();
        fs::write(installed.join("bsl-analyzer"), "darwin-binary").unwrap();

        let found = resolve_from_artifact_cache(
            &plugin_root,
            cache.as_path(),
            "bsl-analyzer",
            "darwin-arm64",
            false,
        )
        .unwrap();

        assert_eq!(
            found.map(|tool| tool.program),
            Some(installed.join("bsl-analyzer"))
        );
    }

    #[test]
    fn an_engine_that_never_arrived_is_not_installed() {
        let plugin_root = medium_tests::temp_plugin_root("never-arrived");
        medium_tests::write_manifest_with_bsl_analyzer(&plugin_root);
        let cache = plugin_root.join("..").join("empty-cache");

        let found = resolve_from_artifact_cache(
            &plugin_root,
            cache.as_path(),
            "bsl-analyzer",
            "darwin-arm64",
            false,
        )
        .unwrap();

        assert!(found.is_none(), "чего нет на диске, то и не установлено");
    }

    /// rule: INV.PKG.ARTIFACT-CACHE-IDENTITY
    #[test]
    fn tools_sharing_one_archive_name_one_artifact() {
        let plugin_root = medium_tests::temp_plugin_root("artifact-name");
        fs::write(
            plugin_root.join("third-party/manifest.json"),
            r#"{
  "schemaVersion": 2,
  "tools": [
    {"name": "archive-tool-index", "version": "1.33.0", "artifact": "archive-tools"},
    {"name": "archive-tool-server", "version": "1.33.0", "artifact": "archive-tools"},
    {"name": "v8-runner", "version": "0.4.0"}
  ]
}"#,
        )
        .unwrap();

        assert_eq!(
            artifact_for(&plugin_root, "archive-tool-index").as_deref(),
            Some("archive-tools")
        );
        assert_eq!(
            artifact_for(&plugin_root, "archive-tool-server").as_deref(),
            Some("archive-tools")
        );
        assert_eq!(
            artifact_for(&plugin_root, "v8-runner").as_deref(),
            Some("v8-runner"),
            "без имени архива артефакт зовётся как инструмент"
        );
        assert_eq!(artifact_for(&plugin_root, "unknown"), None);
    }
}

#[cfg(test)]
mod medium_missing_engine_tests {
    use super::*;
    use std::fs;

    #[test]
    fn a_source_checkout_is_told_to_build_the_tool() {
        // Плейсхолдер исходного чекаута инструментов не описывает, и доставке
        // взяться неоткуда: следующий шаг — собрать их на месте.
        let plugin_root = medium_tests::temp_plugin_root("source-mode");
        fs::write(
            plugin_root.join("third-party/manifest.json"),
            r#"{"schemaVersion":2,"sourceManifest":true,"tools":[]}"#,
        )
        .unwrap();
        fs::write(
            plugin_root.join("third-party/tools.lock.json"),
            r#"{
  "schemaVersion": 1,
  "targets": {"darwin-arm64": {"targetTriple": "aarch64-apple-darwin", "exe": ""},
              "linux-x64": {"targetTriple": "x86_64-unknown-linux-gnu", "exe": ""},
              "win-x64": {"targetTriple": "x86_64-pc-windows-msvc", "exe": ".exe"}},
  "tools": [{"name": "v8-runner", "version": "0.5.1", "binaryName": "v8-runner",
             "assets": {"darwin-arm64": {"assetName": "v8-runner"},
                        "linux-x64": {"assetName": "v8-runner"},
                        "win-x64": {"assetName": "v8-runner.exe"}}}]
}"#,
        )
        .unwrap();

        let missing = missing_engine(&plugin_root, "v8-runner").expect("движка нет");

        assert_eq!(
            missing.code,
            unica_artifact_delivery::engine::BUNDLED_TOOL_MISSING
        );
        assert_eq!(missing.tool, "v8-runner");
        assert_eq!(missing.install_mode, InstallMode::Source);
        assert_eq!(missing.pinned_version.as_deref(), Some("0.5.1"));
        assert_eq!(
            missing.stage,
            EngineStage::Manifest,
            "плейсхолдер исходного чекаута движка не описывает"
        );
        assert!(
            missing
                .expected_path
                .replace('\\', "/")
                .ends_with(&medium_tests::host_binary("v8-runner")),
            "путь назван: {}",
            missing.expected_path
        );
        assert!(
            missing.next_step.contains("build-unica-tools.py"),
            "следующий шаг назван: {}",
            missing.next_step
        );
    }

    #[test]
    fn a_published_install_is_told_the_tool_will_be_delivered() {
        let plugin_root = medium_tests::temp_plugin_root("marketplace-mode");
        medium_tests::write_manifest_with_bsl_analyzer(&plugin_root);
        fs::remove_file(plugin_root.join(medium_tests::host_binary("bsl-analyzer"))).unwrap();

        let missing = missing_engine(&plugin_root, "bsl-analyzer").expect("движка нет");

        assert_eq!(missing.install_mode, InstallMode::Marketplace);
        assert!(
            missing.next_step.contains("unica.dependencies.install"),
            "следующий шаг назван: {}",
            missing.next_step
        );
    }

    #[test]
    fn the_fixture_covers_every_target_the_product_ships() {
        // Резолвер движка смотрит на цель прогона. Фикстура на две цели из трёх
        // делала набор зелёным только на машине автора: три теста прошли на
        // macOS и упали на Linux и Windows в первом же прогоне CI.
        let plugin_root = medium_tests::temp_plugin_root("fixture-targets");
        medium_tests::write_manifest_with_bsl_analyzer(&plugin_root);
        let manifest: BundledManifest = serde_json::from_slice(
            &std::fs::read(plugin_root.join("third-party/manifest.json")).unwrap(),
        )
        .unwrap();

        let binaries = manifest.tools[0].binaries.as_ref().expect("цели объявлены");

        for target in ["darwin-arm64", "linux-x64", "win-x64"] {
            let declared = binaries.get(target).expect(target);
            assert!(
                plugin_root.join(&declared.binary_path).is_file(),
                "объявлен, но не создан: {}",
                declared.binary_path
            );
        }
        assert!(binaries.contains_key(medium_tests::host_target()));
    }

    #[test]
    fn an_engine_on_disk_is_not_missing() {
        let plugin_root = medium_tests::temp_plugin_root("present");
        medium_tests::write_manifest_with_bsl_analyzer(&plugin_root);

        assert_eq!(missing_engine(&plugin_root, "bsl-analyzer"), None);
    }
}

#[cfg(test)]
mod medium_missing_binary_refusal_tests {
    use super::*;
    use std::fs;

    fn missing(error: BundledToolError) -> MissingEngine {
        match error {
            BundledToolError::Missing(engine) => *engine,
            BundledToolError::Io(message) => panic!("expected a typed absence, got I/O: {message}"),
        }
    }

    #[test]
    fn a_missing_binary_is_refused_with_a_typed_delivery_stage() {
        // «Unica binary is missing: <path>» не машиночитаемо и не
        // подсказывает действие. Отказ называет инструмент, цель, путь, пин,
        // шаг поставки и следующий шаг полями, а не фразой.
        let plugin_root = medium_tests::temp_plugin_root("missing-code");
        medium_tests::write_manifest_with_bsl_analyzer(&plugin_root);
        let target = medium_tests::host_target();
        let binary = plugin_root.join(medium_tests::host_binary("bsl-analyzer"));
        fs::remove_file(&binary).unwrap();

        let engine = missing(
            resolve_bundled_tool_for_target(&plugin_root, "bsl-analyzer", target, true)
                .unwrap_err(),
        );

        assert_eq!(engine.tool, "bsl-analyzer");
        assert_eq!(engine.target, target);
        assert_eq!(engine.stage, EngineStage::Delivery);
        assert_eq!(engine.pinned_version.as_deref(), Some("test"));
        assert_eq!(engine.expected_path, binary.display().to_string());
        assert_eq!(engine.install_mode, InstallMode::Marketplace);
        assert!(
            engine.next_step.contains("unica.dependencies.install"),
            "{engine:?}"
        );
    }

    #[test]
    fn the_refusal_names_the_target_it_resolved_not_the_host() {
        let plugin_root = medium_tests::temp_plugin_root("foreign-target");
        medium_tests::write_manifest_with_bsl_analyzer(&plugin_root);
        let host = medium_tests::host_target();
        let foreign = ["darwin-arm64", "linux-x64", "win-x64"]
            .into_iter()
            .find(|target| *target != host)
            .expect("the product ships more than one target");
        let exe = if foreign == "win-x64" { ".exe" } else { "" };
        fs::remove_file(plugin_root.join(format!("bin/{foreign}/bsl-analyzer{exe}"))).unwrap();

        let engine = missing(
            resolve_bundled_tool_for_target(&plugin_root, "bsl-analyzer", foreign, true)
                .unwrap_err(),
        );

        assert_eq!(engine.target, foreign);
        assert!(!engine.message().contains(host), "{engine:?}");
    }

    /// Каждая причина отсутствия выходит своим шагом поставки, и ни одна не
    /// требует читать текст: нет манифеста, движок в нём не назван, не
    /// упакован под платформу, файла нет, сумма не совпала.
    /// rule: INV.WIRE.MISSING-ENGINE-REFUSAL
    #[test]
    fn every_delivery_step_is_named_by_type_without_reading_text() {
        let target = medium_tests::host_target();

        let no_manifest = medium_tests::temp_plugin_root("stage-no-manifest");
        let engine = missing(
            resolve_bundled_tool_for_target(&no_manifest, "bsl-analyzer", target, true)
                .unwrap_err(),
        );
        assert_eq!(engine.stage, EngineStage::Manifest);
        // Без манифеста режим не выводится в исходный checkout: совет
        // собрать движок получает только дерево со сборщиком рядом.
        assert_eq!(engine.install_mode, InstallMode::Marketplace);

        let unreadable = medium_tests::temp_plugin_root("stage-unreadable-manifest");
        fs::write(unreadable.join("third-party/manifest.json"), "{not json").unwrap();
        let engine = missing(
            resolve_bundled_tool_for_target(&unreadable, "bsl-analyzer", target, true).unwrap_err(),
        );
        assert_eq!(engine.stage, EngineStage::Manifest);
        assert_eq!(engine.install_mode, InstallMode::Marketplace);
        assert!(engine.next_step.contains("reinstall"), "{engine:?}");
        assert!(
            !engine.next_step.contains("build-unica-tools"),
            "{engine:?}"
        );

        let checkout = medium_tests::temp_plugin_root("stage-unreadable-in-checkout");
        let checkout_plugin = checkout.join("plugins").join("unica");
        fs::create_dir_all(checkout_plugin.join("third-party")).unwrap();
        fs::write(
            checkout_plugin.join("third-party/manifest.json"),
            "{not json",
        )
        .unwrap();
        fs::create_dir_all(checkout.join("scripts/ci")).unwrap();
        fs::write(checkout.join("scripts/ci/build-unica-tools.py"), "").unwrap();
        let engine = missing(
            resolve_bundled_tool_for_target(&checkout_plugin, "bsl-analyzer", target, true)
                .unwrap_err(),
        );
        assert_eq!(engine.install_mode, InstallMode::Source);
        assert!(engine.next_step.contains("build-unica-tools"), "{engine:?}");

        let unnamed = medium_tests::temp_plugin_root("stage-unnamed");
        medium_tests::write_manifest_with_bsl_analyzer(&unnamed);
        assert_eq!(
            missing(
                resolve_bundled_tool_for_target(&unnamed, "v8-runner", target, true).unwrap_err()
            )
            .stage,
            EngineStage::Manifest
        );

        let foreign_platform = medium_tests::temp_plugin_root("stage-target");
        fs::write(
            foreign_platform.join("third-party/manifest.json"),
            r#"{"schemaVersion":2,"tools":[{"name":"bsl-analyzer","version":"test",
                "binaries":{"elsewhere":{"binaryPath":"bin/x/bsl-analyzer","sha256":"00"}}}]}"#,
        )
        .unwrap();
        assert_eq!(
            missing(
                resolve_bundled_tool_for_target(&foreign_platform, "bsl-analyzer", target, true)
                    .unwrap_err()
            )
            .stage,
            EngineStage::Target
        );

        let absent = medium_tests::temp_plugin_root("stage-delivery");
        medium_tests::write_manifest_with_bsl_analyzer(&absent);
        fs::remove_file(absent.join(medium_tests::host_binary("bsl-analyzer"))).unwrap();
        assert_eq!(
            missing(
                resolve_bundled_tool_for_target(&absent, "bsl-analyzer", target, true).unwrap_err()
            )
            .stage,
            EngineStage::Delivery
        );

        let tampered = medium_tests::temp_plugin_root("stage-checksum");
        medium_tests::write_manifest_with_bsl_analyzer(&tampered);
        let binary = tampered.join(medium_tests::host_binary("bsl-analyzer"));
        fs::write(&binary, "tampered").unwrap();
        let engine = missing(
            resolve_bundled_tool_for_target(&tampered, "bsl-analyzer", target, true).unwrap_err(),
        );
        assert_eq!(engine.stage, EngineStage::Checksum);
        assert_eq!(engine.expected_path, binary.display().to_string());
    }

    /// Наличие проверяется без хеша, а полная проверка на пути отказа
    /// различает подменённый файл.
    /// rule: INV.WIRE.MISSING-ENGINE-REFUSAL
    #[test]
    fn presence_skips_the_checksum_and_absence_on_the_failure_path_does_not() {
        let plugin_root = medium_tests::temp_plugin_root("presence-vs-absence");
        medium_tests::write_manifest_with_bsl_analyzer(&plugin_root);
        fs::write(
            plugin_root.join(medium_tests::host_binary("bsl-analyzer")),
            "tampered",
        )
        .unwrap();

        assert_eq!(missing_engine(&plugin_root, "bsl-analyzer"), None);
        assert_eq!(
            engine_absence(&plugin_root, "bsl-analyzer").map(|engine| engine.stage),
            Some(EngineStage::Checksum)
        );

        let intact = medium_tests::temp_plugin_root("presence-intact");
        medium_tests::write_manifest_with_bsl_analyzer(&intact);
        assert_eq!(engine_absence(&intact, "bsl-analyzer"), None);
    }

    #[test]
    fn a_failed_start_names_the_start_step_and_the_program() {
        let plugin_root = medium_tests::temp_plugin_root("start-failure");
        medium_tests::write_manifest_with_bsl_analyzer(&plugin_root);
        let program = plugin_root.join(medium_tests::host_binary("bsl-analyzer"));

        let engine = start_failure(Some(&plugin_root), "bsl-analyzer", &program);

        assert_eq!(engine.stage, EngineStage::Start);
        assert_eq!(engine.expected_path, program.display().to_string());
        assert_eq!(engine.pinned_version.as_deref(), Some("test"));
        assert!(engine.next_step.contains("permissions"), "{engine:?}");
        assert_eq!(
            start_failure(None, "bsl-analyzer", &program).stage,
            EngineStage::Start
        );
    }
}
