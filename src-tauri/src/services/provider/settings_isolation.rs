use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use toml_edit::{DocumentMut, Item};

use crate::app_config::AppType;
use crate::database::Database;
use crate::error::AppError;
use crate::live::engine::{read_current, sha256_hex, DeviceStore, LiveFile};
use crate::live::floor;
use crate::live::isolation::{is_blank, EditScope, EditScopeGuard, Format, IsolatedFile};
use crate::live::patch::toml::{TomlClearScope, TomlDocPatch, TomlPatch};
use crate::live::patch::{KeyPath, LivePatch, LiveWriteError, WholeFile};
use crate::live::project::agy::{self, AgyProjection};
use crate::live::project::claude::{
    direct_patch, ClaudeProjection, CLAUDE_HOT_UNSET_EXCLUSIVE_ENV, PROXY_TOKEN_PLACEHOLDER,
};
use crate::live::project::codex::{Route, OFFICIAL_PROXY_ROUTE_ID, ROUTE_ID};
use crate::live::project::gemini::GeminiProjection;
use crate::live::project::grok::GrokConfigPatch;
use crate::mode::current::{self, Purpose};
use crate::mode::operation::FileChange;
use crate::mode::state::{ModeState, PendingTarget};
use crate::store::AppState;

use super::codex_direct::Owner;
use super::{
    agy_direct, claude_direct, claude_official, codex_direct, gemini_direct, grok_direct,
    ProviderMutationResult,
};

const ISOLATION_DIR: &str = "settings-isolation";
const ENABLED_FILE: &str = "enabled.json";
const OWNER_FILE: &str = "live-owner";

#[derive(Debug, Default, Serialize, Deserialize)]
struct EnabledApps {
    apps: Vec<String>,
}

fn isolated_files(app: &AppType) -> Vec<IsolatedFile> {
    let file = |live_file: LiveFile, name, format, shared_keys| IsolatedFile {
        live_path: live_file.path,
        name,
        format,
        shared_keys,
    };
    match app {
        AppType::Claude => vec![file(
            claude_direct::settings_file(),
            "settings.json",
            Format::Json,
            &[],
        )],
        AppType::Codex => vec![file(
            LiveFile::private(crate::codex_config::get_codex_config_path()),
            "config.toml",
            Format::Toml,
            &["mcp_servers", "cli_auth_credentials_store"],
        )],
        AppType::Gemini => vec![
            file(gemini_direct::env_file(), "gemini.env", Format::Dotenv, &[]),
            file(
                gemini_direct::settings_file(),
                "settings.json",
                Format::Json,
                &["mcpServers"],
            ),
        ],
        AppType::GrokBuild => vec![file(
            grok_direct::config_file(),
            "config.toml",
            Format::Toml,
            &["mcp_servers"],
        )],
        AppType::Agy => vec![file(
            agy_direct::config_file(),
            "config.json",
            Format::Json,
            &[],
        )],
        _ => Vec::new(),
    }
}

struct CodexStrip {
    owned: TomlPatch,
    owner_known: bool,
}

impl CodexStrip {
    fn new(db: &Database, owner: &Owner<'_>) -> Result<Self, AppError> {
        let rows = db.get_provider_rows(&AppType::Codex)?.readable;
        let row_route_ids =
            rows.values()
                .filter_map(|row| match codex_direct::project(row).ok()?.route {
                    Route::Custom { id, .. } | Route::BuiltIn { id, table: Some(_) } => Some(id),
                    _ => None,
                });
        let route_tables = [ROUTE_ID, OFFICIAL_PROXY_ROUTE_ID]
            .map(str::to_string)
            .into_iter()
            .chain(row_route_ids)
            .map(|route_id| codex_route_table(&route_id));
        let nested_fields = floor::CODEX_FLOOR_NESTED
            .iter()
            .map(|segments| KeyPath::new(segments));
        Ok(Self {
            owned: TomlPatch {
                clear: vec![TomlClearScope {
                    parent: KeyPath::root(),
                    is_floor: |key| floor::CODEX_FLOOR_TOP.contains(&key),
                }],
                remove: nested_fields.chain(route_tables).collect(),
                remove_if: codex_direct::outgoing_exclusive(owner)
                    .into_iter()
                    .map(|(key, value)| (KeyPath::new(&[&key]), vec![value]))
                    .collect(),
                ..TomlPatch::default()
            },
            owner_known: !matches!(owner, Owner::None),
        })
    }
}

impl TomlDocPatch for CodexStrip {
    fn apply_to(&self, path: &Path, doc: &mut DocumentMut) -> Result<(), LiveWriteError> {
        let mut patch = self.owned.clone();
        if !self.owner_known {
            let selected_id = doc.get("model_provider").and_then(Item::as_str);
            patch.remove.extend(selected_id.map(codex_route_table));
        }
        patch.apply_to(path, doc)
    }
}

fn codex_route_table(route_id: &str) -> KeyPath {
    KeyPath::new(&["model_providers", route_id])
}

fn live_strip_patches(
    db: &Database,
    store: &DeviceStore,
    app: &AppType,
    owner_id: Option<&str>,
) -> Result<Vec<Box<dyn LivePatch>>, AppError> {
    let mode = current::mode_state(app);
    let mut rows = db.get_provider_rows(app)?.readable;
    let provider = owner_id.and_then(|owner_id| rows.shift_remove(owner_id));
    let owner = match (&mode.contract, &provider) {
        (Some(contract), _) if mode.attached => Owner::Contract {
            contract,
            route: None,
        },
        (_, Some(provider)) => Owner::Provider(provider),
        _ => Owner::None,
    };
    strip_patches(db, store, app, owner)
}

fn strip_patches(
    db: &Database,
    store: &DeviceStore,
    app: &AppType,
    owner: Owner<'_>,
) -> Result<Vec<Box<dyn LivePatch>>, AppError> {
    let provider = match owner {
        Owner::Provider(provider) | Owner::Current(provider) => Some(provider),
        Owner::Contract { .. } | Owner::None => None,
    };
    Ok(match app {
        AppType::Claude => {
            let owned = match owner {
                Owner::Contract { contract, .. } => Some(ClaudeProjection {
                    exclusive: contract.exclusive.clone(),
                    ..ClaudeProjection::default()
                }),
                _ => provider.map(|provider| ClaudeProjection::of(&provider.settings_config)),
            };
            let mut patch = direct_patch(owned.as_ref(), &ClaudeProjection::default());
            claude_official::strip_from_patch(&mut patch);
            let env = KeyPath::new(&["env"]);
            patch.remove_if.extend(
                CLAUDE_HOT_UNSET_EXCLUSIVE_ENV
                    .iter()
                    .map(|key| (env.child(key), vec![Value::String(String::new())])),
            );
            vec![Box::new(patch)]
        }
        AppType::Codex => vec![Box::new(CodexStrip::new(db, &owner)?)],
        AppType::Gemini => {
            let cleared = GeminiProjection::empty();
            vec![
                Box::new(cleared.env_patch()),
                Box::new(cleared.settings_patch()),
            ]
        }
        AppType::GrokBuild => vec![Box::new(GrokConfigPatch {
            target: None,
            retired: grok_direct::retired_tables(store, provider)?,
            placeholder: Some(PROXY_TOKEN_PLACEHOLDER.to_string()),
        })],
        AppType::Agy => {
            let owned = provider.and_then(|provider| agy_direct::projection(provider).ok());
            vec![Box::new(agy::direct_patch(
                owned.as_ref(),
                &AgyProjection::default(),
            ))]
        }
        _ => Vec::new(),
    })
}

fn app_dir(store: &DeviceStore, app: &AppType) -> PathBuf {
    store.file(ISOLATION_DIR).join(app.as_str())
}

fn provider_dir(store: &DeviceStore, app: &AppType, provider_id: &str) -> PathBuf {
    app_dir(store, app).join(&sha256_hex(provider_id.as_bytes())[..32])
}

fn owner_path(store: &DeviceStore, app: &AppType) -> PathBuf {
    app_dir(store, app).join(OWNER_FILE)
}

fn load_enabled(store: &DeviceStore) -> EnabledApps {
    let path = store.file(ISOLATION_DIR).join(ENABLED_FILE);
    let loaded = read_current(&path)
        .map_err(AppError::from)
        .and_then(|file| {
            file.map_or_else(
                || Ok(EnabledApps::default()),
                |bytes| serde_json::from_slice(&bytes).map_err(|e| AppError::json(&path, e)),
            )
        });
    loaded.unwrap_or_else(|error| {
        log::warn!("Separate settings are off, their state file is unreadable: {error}");
        EnabledApps::default()
    })
}

fn is_enabled(store: &DeviceStore, app: &AppType) -> bool {
    load_enabled(store)
        .apps
        .iter()
        .any(|enabled| enabled == app.as_str())
}

fn is_isolating(store: &DeviceStore, app: &AppType) -> bool {
    !isolated_files(app).is_empty() && is_enabled(store, app) && !current::is_proxy(app)
}

fn recorded_owner_id(store: &DeviceStore, app: &AppType) -> Result<Option<String>, AppError> {
    let recorded = read_current(&owner_path(store, app))?;
    Ok(recorded
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .filter(|owner_id| !owner_id.trim().is_empty()))
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<(), AppError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| AppError::io(parent, e))?;
    }
    crate::config::atomic_write_private(path, bytes)
}

fn direct_id(db: &Database, app: &AppType) -> Result<Option<String>, AppError> {
    current::provider_for(db, app, Purpose::Direct)
}

pub fn enabled_apps() -> Vec<String> {
    load_enabled(&DeviceStore::for_device()).apps
}

pub fn set_enabled(state: &AppState, app: &AppType, enabled: bool) -> Result<(), AppError> {
    if isolated_files(app).is_empty() {
        return Err(AppError::InvalidInput(format!(
            "{} keeps every provider in one file, so there is nothing to separate",
            app.as_str()
        )));
    }
    let _switch_guard = crate::mode::controller::lock_settled_blocking(state, app)?;
    let store = DeviceStore::for_device();
    if enabled {
        if current::is_proxy(app) {
            return Err(AppError::localized(
                "settings_isolation.direct_mode_only",
                "请先切回直连模式，再开启独立设置",
                "Switch back to Direct mode before turning on separate settings",
            ));
        }
        if !is_enabled(&store, app) {
            let direct_id = direct_id(&state.db, app)?.unwrap_or_default();
            write_private(&owner_path(&store, app), direct_id.as_bytes())?;
        }
        let provider_ids: Vec<String> = state.db.get_all_providers(app)?.into_keys().collect();
        seed_missing(state, &store, app, &provider_ids)?;
    }
    let mut saved = load_enabled(&store);
    saved.apps.retain(|saved_app| saved_app != app.as_str());
    if enabled {
        saved.apps.push(app.as_str().to_string());
    }
    crate::config::write_json_file(&store.file(ISOLATION_DIR).join(ENABLED_FILE), &saved)
}

fn seed_missing(
    state: &AppState,
    store: &DeviceStore,
    app: &AppType,
    provider_ids: &[String],
) -> Result<(), AppError> {
    let live_owner_id = recorded_owner_id(store, app)?.or(direct_id(&state.db, app)?);
    let strips = live_strip_patches(&state.db, store, app, live_owner_id.as_deref())?;
    for (file, strip) in isolated_files(app).iter().zip(&strips) {
        let Some(live) = read_current(&file.live_path)?.filter(|live| !is_blank(live)) else {
            continue;
        };
        let stripped = strip.apply(&file.live_path, Some(&live))?;
        for provider_id in provider_ids {
            let own_path = provider_dir(store, app, provider_id).join(file.name);
            if !own_path.exists() {
                write_private(&own_path, &stripped)?;
            }
        }
    }
    Ok(())
}

pub(super) fn forget(app: &AppType, provider_id: &str) {
    let own_dir = provider_dir(&DeviceStore::for_device(), app, provider_id);
    if let Err(error) = std::fs::remove_dir_all(&own_dir) {
        if error.kind() != io::ErrorKind::NotFound {
            log::warn!("Failed to remove {}: {error}", own_dir.display());
        }
    }
}

fn edits_own_files(
    db: &Database,
    store: &DeviceStore,
    app: &AppType,
    provider_id: &str,
) -> Result<bool, AppError> {
    Ok(is_isolating(store, app)
        && direct_id(db, app)?.is_some_and(|direct_id| direct_id != provider_id))
}

fn edit_scope(store: &DeviceStore, app: &AppType, provider_id: &str, edits_own: bool) -> EditScope {
    let own_dir = provider_dir(store, app, provider_id);
    let own_files = isolated_files(app)
        .into_iter()
        .filter(|_| edits_own)
        .map(|file| {
            let own_path = own_dir.join(file.name);
            (file, own_path)
        })
        .collect();
    EditScope {
        app: app.as_str().to_string(),
        provider_id: provider_id.to_string(),
        own_files,
    }
}

pub(super) fn enter_view(
    state: &AppState,
    app: &AppType,
    provider_id: Option<&str>,
) -> Result<Option<EditScopeGuard>, AppError> {
    let store = DeviceStore::for_device();
    match provider_id {
        Some(provider_id) if edits_own_files(&state.db, &store, app, provider_id)? => {
            Ok(Some(edit_scope(&store, app, provider_id, true).enter()))
        }
        _ => Ok(None),
    }
}

pub(super) struct SaveScope {
    guard: Option<EditScopeGuard>,
    live_before: Option<Vec<(PathBuf, Option<Vec<u8>>)>>,
}

impl SaveScope {
    pub(super) fn finish(self, outcome: ProviderMutationResult) -> ProviderMutationResult {
        drop(self.guard);
        let Some(live_before) = self.live_before else {
            return outcome;
        };
        ProviderMutationResult {
            client_config_changed: live_before
                .iter()
                .any(|(live_path, before)| read_current(live_path).is_ok_and(|now| now != *before)),
        }
    }
}

pub(super) fn enter_save(
    state: &AppState,
    app: &AppType,
    provider_id: &str,
) -> Result<SaveScope, AppError> {
    let store = DeviceStore::for_device();
    if !is_isolating(&store, app) {
        return Ok(SaveScope {
            guard: None,
            live_before: None,
        });
    }
    let edits_own = edits_own_files(&state.db, &store, app, provider_id)?;
    let mut live_before = None;
    if edits_own {
        seed_missing(state, &store, app, &[provider_id.to_string()])?;
        let mut live_files = Vec::new();
        for file in isolated_files(app) {
            let before = read_current(&file.live_path)?;
            live_files.push((file.live_path, before));
        }
        live_before = Some(live_files);
    }
    Ok(SaveScope {
        guard: Some(edit_scope(&store, app, provider_id, edits_own).enter()),
        live_before,
    })
}

struct Swap<'a> {
    file: IsolatedFile,
    patch: Option<&'a dyn LivePatch>,
    strip: Box<dyn LivePatch>,
    previous_path: PathBuf,
    next_path: PathBuf,
    next: Option<Vec<u8>>,
    is_switch: bool,
}

impl Swap<'_> {
    fn apply_file(
        &self,
        path: &Path,
        pre: Option<&[u8]>,
    ) -> Result<Option<Vec<u8>>, LiveWriteError> {
        let stripped = self.strip.apply(path, pre)?;
        if pre.is_some_and(|live| !is_blank(live)) {
            write_private(&self.previous_path, &stripped).map_err(|error| LiveWriteError::Io {
                path: self.previous_path.clone(),
                source: io::Error::other(error.to_string()),
            })?;
        }
        let base = match &self.next {
            Some(next) => {
                let live = pre.unwrap_or_default();
                Some(self.file.carry_provider_part(next, &stripped, live)?)
            }
            None => pre.map(<[u8]>::to_vec),
        };
        let written = match self.patch {
            Some(patch) => patch.apply_file(path, base.as_deref())?,
            None => base,
        };
        match (&self.next, written) {
            (Some(next), Some(written)) if self.is_switch => {
                self.file.restore_user_part(next, written).map(Some)
            }
            (_, written) => Ok(written),
        }
    }
}

enum IsolatedPatch<'a> {
    Forward(&'a dyn LivePatch),
    EditOwn {
        file: IsolatedFile,
        patch: &'a dyn LivePatch,
    },
    EditShared {
        file: IsolatedFile,
        patch: &'a dyn LivePatch,
        own_path: PathBuf,
    },
    Swap(Swap<'a>),
    RecordOwner(WholeFile),
}

impl LivePatch for IsolatedPatch<'_> {
    fn apply(&self, path: &Path, pre: Option<&[u8]>) -> Result<Vec<u8>, LiveWriteError> {
        Ok(self.apply_file(path, pre)?.unwrap_or_default())
    }

    fn apply_file(
        &self,
        path: &Path,
        pre: Option<&[u8]>,
    ) -> Result<Option<Vec<u8>>, LiveWriteError> {
        match self {
            Self::Forward(patch) => patch.apply_file(path, pre),
            Self::EditOwn { file, patch } => {
                let live = read_current(&file.live_path)?;
                patch.apply_file(path, file.own_view(pre, live.as_deref())?.as_deref())
            }
            Self::EditShared {
                file,
                patch,
                own_path,
            } => {
                let Some(live) = pre else {
                    return Ok(None);
                };
                let own = read_current(own_path)?;
                let view = file.own_view(own.as_deref(), pre)?;
                match patch.apply_file(path, view.as_deref())? {
                    Some(edited) => file.share_keys(live, &edited).map(Some),
                    None => Ok(Some(live.to_vec())),
                }
            }
            Self::Swap(swap) => swap.apply_file(path, pre),
            Self::RecordOwner(owner_file) => owner_file.apply_file(path, pre),
        }
    }
}

struct IsolatedChange<'a> {
    file: LiveFile,
    patch: IsolatedPatch<'a>,
}

pub(crate) struct IsolatedChanges<'a>(Vec<IsolatedChange<'a>>);

impl IsolatedChanges<'_> {
    pub(crate) fn file_changes(&self) -> Vec<FileChange<'_>> {
        self.0
            .iter()
            .map(|change| FileChange {
                file: change.file.clone(),
                patch: &change.patch,
            })
            .collect()
    }

    pub(crate) fn name_own_files(&self, error: AppError) -> AppError {
        let own_paths: Vec<String> = self
            .0
            .iter()
            .filter_map(|change| match &change.patch {
                IsolatedPatch::Swap(swap) if swap.next.is_some() => {
                    Some(swap.next_path.display().to_string())
                }
                _ => None,
            })
            .collect();
        match error {
            AppError::Localized { key, zh, en } if !own_paths.is_empty() => {
                let own_paths = own_paths.join(", ");
                AppError::Localized {
                    key,
                    zh: format!("{zh}。这个供应商的独立设置在 {own_paths}"),
                    en: format!("{en}. This provider's own settings are in {own_paths}"),
                }
            }
            error => error,
        }
    }
}

pub(crate) fn isolate<'a>(
    db: &Database,
    store: &DeviceStore,
    app: &str,
    changes: &'a [FileChange<'a>],
    target: &PendingTarget,
) -> Result<IsolatedChanges<'a>, AppError> {
    let mut isolated: Vec<IsolatedChange<'a>> = changes
        .iter()
        .map(|change| IsolatedChange {
            file: change.file.clone(),
            patch: IsolatedPatch::Forward(change.patch),
        })
        .collect();
    let Ok(app) = app.parse::<AppType>() else {
        return Ok(IsolatedChanges(isolated));
    };
    let scope = EditScope::active(app.as_str());
    if let Some(scope) = &scope {
        if edits_own_files(db, store, &app, &scope.provider_id)? == scope.own_files.is_empty() {
            return Err(AppError::localized(
                "settings_isolation.provider_switched",
                "保存期间当前供应商已切换，这次什么都没改，请重新保存",
                "The current provider changed during this save. Nothing was changed; please save again",
            ));
        }
    }
    let mode_after = target.state.as_ref().map(ModeState::is_proxy);
    if !is_enabled(store, &app) || mode_after.unwrap_or_else(|| current::is_proxy(&app)) {
        return Ok(IsolatedChanges(isolated));
    }
    if let Some(scope) = scope.as_ref().filter(|scope| !scope.own_files.is_empty()) {
        return Ok(IsolatedChanges(own_edits(changes, scope)));
    }

    let direct_id = direct_id(db, &app)?;
    let healed_id = direct_id.as_deref().filter(|_| scope.is_none());
    let Some(next_id) = target.pointer.as_deref().or(healed_id) else {
        return Ok(IsolatedChanges(isolated));
    };
    let owner_id = recorded_owner_id(store, &app)?.or_else(|| direct_id.clone());
    if owner_id.as_deref() == Some(next_id) {
        return Ok(IsolatedChanges(isolated));
    }
    if let Some(owner_id) = owner_id {
        let strips = live_strip_patches(db, store, &app, Some(&owner_id))?;
        let cleanups = strip_patches(db, store, &app, Owner::None)?;
        for ((file, strip), cleanup) in isolated_files(&app).into_iter().zip(strips).zip(cleanups) {
            let next_path = provider_dir(store, &app, next_id).join(file.name);
            let next = match read_current(&next_path)? {
                Some(own) => Some(cleanup.apply(&next_path, Some(&own))?),
                None => None,
            };
            let live_path = file.live_path.clone();
            let swap = |patch| {
                IsolatedPatch::Swap(Swap {
                    previous_path: provider_dir(store, &app, &owner_id).join(file.name),
                    file,
                    patch,
                    strip,
                    next_path,
                    next,
                    is_switch: target.pointer.is_some(),
                })
            };
            match changes
                .iter()
                .position(|change| change.file.path == live_path)
            {
                Some(index) => isolated[index].patch = swap(Some(changes[index].patch)),
                None => isolated.push(IsolatedChange {
                    file: LiveFile::private(live_path),
                    patch: swap(None),
                }),
            }
        }
    }
    isolated.push(IsolatedChange {
        file: LiveFile::private(owner_path(store, &app)),
        patch: IsolatedPatch::RecordOwner(WholeFile::Write(next_id.as_bytes().to_vec())),
    });
    Ok(IsolatedChanges(isolated))
}

fn own_edits<'a>(changes: &'a [FileChange<'a>], scope: &EditScope) -> Vec<IsolatedChange<'a>> {
    let mut edits = Vec::new();
    for change in changes {
        let patch = change.patch;
        let own_file = scope
            .own_files
            .iter()
            .find(|(file, _)| file.live_path == change.file.path);
        let Some((file, own_path)) = own_file.cloned() else {
            edits.push(IsolatedChange {
                file: change.file.clone(),
                patch: IsolatedPatch::Forward(patch),
            });
            continue;
        };
        if !file.shared_keys.is_empty() {
            edits.push(IsolatedChange {
                file: change.file.clone(),
                patch: IsolatedPatch::EditShared {
                    file: file.clone(),
                    patch,
                    own_path: own_path.clone(),
                },
            });
        }
        edits.push(IsolatedChange {
            file: LiveFile::private(own_path),
            patch: IsolatedPatch::EditOwn { file, patch },
        });
    }
    edits
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use serde_json::json;
    use serial_test::serial;

    use super::super::{EditorSave, ProviderService};
    use super::*;
    use crate::mode::state::{Contract, Mode};
    use crate::provider::Provider;
    use crate::test_support::TestHome;

    const RELAY_KEY: &str = "sk-relay-secret";

    fn state_with(app: &AppType, rows: &[(&str, Value)]) -> (TestHome, AppState) {
        let home = TestHome::new();
        let state = AppState::new(Arc::new(Database::memory().unwrap()));
        for (id, settings) in rows {
            let mut provider =
                Provider::with_id(id.to_string(), id.to_string(), settings.clone(), None);
            if *id == "official" {
                provider.category = Some("official".into());
            }
            state.db.save_provider(app, &provider).unwrap();
        }
        (home, state)
    }

    fn live_path(app: &AppType, name: &str) -> PathBuf {
        isolated_files(app)
            .into_iter()
            .find(|file| file.name == name)
            .unwrap()
            .live_path
    }

    fn write_live(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn read_text(path: &Path) -> String {
        std::fs::read_to_string(path).unwrap()
    }

    fn read_json(path: &Path) -> Value {
        serde_json::from_str(&read_text(path)).unwrap()
    }

    fn edit_json(path: &Path, edit: impl FnOnce(&mut Value)) {
        let mut doc = read_json(path);
        edit(&mut doc);
        write_live(path, &doc.to_string());
    }

    fn own_text(app: &AppType, provider_id: &str, name: &str) -> String {
        read_text(&provider_dir(&DeviceStore::for_device(), app, provider_id).join(name))
    }

    fn claude_rows() -> [(&'static str, Value); 2] {
        [
            ("official", json!({ "env": {}, "model": "opus" })),
            (
                "relay",
                json!({ "env": {
                    "ANTHROPIC_BASE_URL": "https://relay.example",
                    "ANTHROPIC_AUTH_TOKEN": RELAY_KEY,
                    "CLAUDE_CODE_MAX_OUTPUT_TOKENS": "32000"
                }}),
            ),
        ]
    }

    fn two_rows(app: &AppType) -> [(&'static str, Value); 2] {
        let gemini_rows = || {
            [
                json!({ "env": {} }),
                json!({ "env": {
                    "GEMINI_API_KEY": RELAY_KEY,
                    "GOOGLE_GEMINI_BASE_URL": "https://relay.example"
                }}),
            ]
        };
        let [official, relay] = match app {
            AppType::Codex => [
                json!({ "auth": {}, "config": "" }),
                json!({
                    "auth": { "OPENAI_API_KEY": RELAY_KEY },
                    "config": "model_provider = \"custom\"\nmodel = \"gpt-5\"\n\n[model_providers.custom]\nname = \"custom\"\nbase_url = \"https://relay.example/v1\"\nwire_api = \"responses\"\n"
                }),
            ],
            AppType::GrokBuild => [
                json!({ "config": "" }),
                json!({ "config": format!("[models]\ndefault = \"relay\"\n\n[model.relay]\nmodel = \"relay\"\nbase_url = \"https://relay.example/v1\"\nname = \"Relay\"\napi_key = \"{RELAY_KEY}\"\napi_backend = \"responses\"\ncontext_window = 500000\n") }),
            ],
            AppType::Gemini | AppType::Agy => gemini_rows(),
            _ => return claude_rows(),
        };
        [("official", official), ("relay", relay)]
    }

    fn claude_state(live: Value) -> (TestHome, AppState, PathBuf) {
        let app = AppType::Claude;
        let (home, state) = state_with(&app, &claude_rows());
        let path = live_path(&app, "settings.json");
        write_live(&path, &live.to_string());
        ProviderService::switch(&state, app, "official").unwrap();
        (home, state, path)
    }

    fn switch_claude(state: &AppState, provider_id: &str) {
        ProviderService::switch(state, AppType::Claude, provider_id).unwrap();
        claude_direct::settle_tombstones();
    }

    #[test]
    #[serial]
    fn every_provider_keeps_its_own_claude_settings() {
        let (_home, state, path) = claude_state(json!({ "enabledPlugins": { "x": true } }));
        set_enabled(&state, &AppType::Claude, true).unwrap();

        switch_claude(&state, "relay");
        assert_eq!(read_json(&path)["enabledPlugins"]["x"], true);
        edit_json(&path, |live| {
            live["enabledPlugins"]["x"] = json!(false);
            live["env"]["OWN"] = json!("1");
            live["theme"] = json!("dark");
        });

        switch_claude(&state, "official");
        assert_eq!(
            read_json(&path),
            json!({ "enabledPlugins": { "x": true }, "env": {}, "model": "opus" })
        );

        switch_claude(&state, "relay");
        assert_eq!(
            read_json(&path),
            json!({
                "enabledPlugins": { "x": false },
                "env": {
                    "OWN": "1",
                    "ANTHROPIC_BASE_URL": "https://relay.example",
                    "ANTHROPIC_AUTH_TOKEN": RELAY_KEY,
                    "CLAUDE_CODE_MAX_OUTPUT_TOKENS": "32000"
                },
                "theme": "dark"
            })
        );
    }

    #[test]
    #[serial]
    fn claude_settings_stay_shared_while_the_switch_is_off() {
        let (_home, state, path) = claude_state(json!({ "enabledPlugins": { "x": true } }));
        switch_claude(&state, "relay");
        edit_json(&path, |live| live["enabledPlugins"]["x"] = json!(false));
        switch_claude(&state, "official");
        assert_eq!(read_json(&path)["enabledPlugins"]["x"], false);
        assert!(!DeviceStore::for_device().file(ISOLATION_DIR).exists());
    }

    #[test]
    #[serial]
    fn own_copies_hold_no_credentials_and_no_blanks() {
        let (_home, state, path) = claude_state(json!({ "theme": "light" }));
        set_enabled(&state, &AppType::Claude, true).unwrap();
        for provider_id in ["relay", "official", "relay", "official"] {
            ProviderService::switch(&state, AppType::Claude, provider_id).unwrap();
        }
        assert_eq!(read_json(&path)["env"]["ANTHROPIC_BASE_URL"], "");
        claude_direct::settle_tombstones();
        assert_eq!(read_json(&path)["env"], json!({}));
        for provider_id in ["relay", "official"] {
            let own: Value =
                serde_json::from_str(&own_text(&AppType::Claude, provider_id, "settings.json"))
                    .unwrap();
            assert_eq!(own["theme"], "light", "{provider_id}: {own}");
            assert!(
                own.get("env").is_none_or(|env| env == &json!({})),
                "{provider_id}: {own}"
            );
            assert!(own.get("model").is_none(), "{provider_id}: {own}");
        }
    }

    #[test]
    #[serial]
    fn a_users_value_equal_to_the_other_providers_field_survives() {
        let (_home, state, path) =
            claude_state(json!({ "env": { "CLAUDE_CODE_MAX_OUTPUT_TOKENS": "32000" } }));
        set_enabled(&state, &AppType::Claude, true).unwrap();
        switch_claude(&state, "relay");
        switch_claude(&state, "official");
        assert_eq!(
            read_json(&path)["env"],
            json!({ "CLAUDE_CODE_MAX_OUTPUT_TOKENS": "32000" })
        );
    }

    #[test]
    #[serial]
    fn editing_another_provider_changes_only_its_own_copy() {
        let app = AppType::Claude;
        let (_home, state, path) = claude_state(json!({ "enabledPlugins": { "x": true } }));
        set_enabled(&state, &app, true).unwrap();
        let before = read_text(&path);

        let view = |state: &AppState| {
            ProviderService::editor_view_with_meta(
                state,
                AppType::Claude,
                &claude_rows()[1].1,
                None,
                Some("relay"),
                None,
            )
            .unwrap()
            .settings
        };
        let base = view(&state);
        let mut edited = base.clone();
        edited["enabledPlugins"]["x"] = json!(false);
        let outcome = ProviderService::update_from_editor_with_outcome(
            &state,
            app,
            None,
            Provider::with_id("relay".into(), "relay".into(), edited.clone(), None),
            Some(EditorSave {
                base,
                draft: None,
                on_conflict: Default::default(),
            }),
        )
        .unwrap();

        assert!(!outcome.client_config_changed);
        assert_eq!(read_text(&path), before);
        assert_eq!(view(&state), edited);
        switch_claude(&state, "relay");
        assert_eq!(read_json(&path)["enabledPlugins"]["x"], false);
        switch_claude(&state, "official");
        assert_eq!(read_json(&path)["enabledPlugins"]["x"], true);
    }

    #[test]
    #[serial]
    fn a_provider_added_later_starts_from_the_current_settings() {
        let app = AppType::Claude;
        let (_home, state, path) = claude_state(json!({ "theme": "light" }));
        set_enabled(&state, &app, true).unwrap();
        let base = read_json(&path);
        let mut edited = base.clone();
        edited["theme"] = json!("dark");
        edited["env"] = json!({ "ANTHROPIC_BASE_URL": "https://third.example" });
        ProviderService::add_from_editor_with_outcome(
            &state,
            app,
            Provider::with_id("third".into(), "third".into(), edited, None),
            true,
            Some(EditorSave {
                base,
                draft: None,
                on_conflict: Default::default(),
            }),
        )
        .unwrap();
        assert_eq!(read_json(&path)["theme"], "light");
        switch_claude(&state, "third");
        assert_eq!(read_json(&path)["theme"], "dark");
    }

    #[test]
    #[serial]
    fn turning_it_on_again_keeps_the_saved_copies_and_deleting_drops_them() {
        let app = AppType::Claude;
        let (_home, state, path) = claude_state(json!({ "theme": "light" }));
        set_enabled(&state, &app, true).unwrap();
        switch_claude(&state, "relay");
        edit_json(&path, |live| live["theme"] = json!("dark"));
        switch_claude(&state, "official");
        set_enabled(&state, &app, false).unwrap();
        assert!(enabled_apps().is_empty());
        set_enabled(&state, &app, true).unwrap();
        assert_eq!(enabled_apps(), ["claude"]);
        switch_claude(&state, "relay");
        assert_eq!(read_json(&path)["theme"], "dark");

        ProviderService::delete(&state, app.clone(), "official").unwrap();
        let store = DeviceStore::for_device();
        assert!(!provider_dir(&store, &app, "official").exists());
        assert!(provider_dir(&store, &app, "relay").exists());
    }

    #[test]
    #[serial]
    fn codex_keeps_plugins_apart_and_mcp_servers_shared() {
        let app = AppType::Codex;
        let (_home, state) = state_with(&app, &two_rows(&app));
        let path = live_path(&app, "config.toml");
        write_live(
            &path,
            "# mine\n[plugins.pdf]\nenabled = true\n\n[mcp_servers.first]\ncommand = \"first\"\n",
        );
        ProviderService::switch(&state, app.clone(), "official").unwrap();
        set_enabled(&state, &app, true).unwrap();

        ProviderService::switch(&state, app.clone(), "relay").unwrap();
        let live = read_text(&path);
        assert!(live.contains("https://relay.example/v1"), "{live}");
        write_live(
            &path,
            &live
                .replace("enabled = true", "enabled = false")
                .replace("[mcp_servers.first]", "[mcp_servers.second]"),
        );

        ProviderService::switch(&state, app.clone(), "official").unwrap();
        let live = read_text(&path);
        assert!(live.contains("# mine"), "{live}");
        assert!(live.contains("enabled = true"), "{live}");
        assert!(live.contains("[mcp_servers.second]"), "{live}");
        assert!(!live.contains("[mcp_servers.first]"), "{live}");
        assert!(!live.contains("relay.example"), "{live}");
        let route = &live.parse::<DocumentMut>().unwrap()["model_providers"][ROUTE_ID];
        assert!(
            route["name"].is_str() && route["wire_api"].is_str(),
            "{live}"
        );
        let own = own_text(&app, "relay", "config.toml");
        assert!(own.contains("enabled = false"), "{own}");
        assert!(
            !own.contains(RELAY_KEY) && !own.contains("relay.example"),
            "{own}"
        );

        ProviderService::switch(&state, app, "relay").unwrap();
        let live = read_text(&path);
        assert!(live.contains("enabled = false"), "{live}");
        assert!(live.contains("https://relay.example/v1"), "{live}");
    }

    fn codex_route(route_id: &str, key: &str, host: &str) -> Value {
        json!({
            "auth": { "OPENAI_API_KEY": key },
            "config": format!("model_provider = \"{route_id}\"\nmodel = \"gpt-5\"\nmodel_context_window = 200000\n\n[model_providers.{route_id}]\nname = \"{route_id}\"\nbase_url = \"https://{host}/v1\"\nwire_api = \"responses\"\n")
        })
    }

    #[test]
    #[serial]
    fn codex_copies_never_hold_another_providers_table() {
        let app = AppType::Codex;
        let [official, relay] = two_rows(&app);
        let mine = ("mine", codex_route("myrelay", "sk-mine", "mine.example"));
        let (_home, state) = state_with(&app, &[official, relay, mine]);
        let path = live_path(&app, "config.toml");
        write_live(&path, "[tui]\ntheme = \"light\"\n");
        ProviderService::switch(&state, app.clone(), "mine").unwrap();
        set_enabled(&state, &app, true).unwrap();
        for provider_id in ["relay", "official", "mine", "official"] {
            ProviderService::switch(&state, app.clone(), provider_id).unwrap();
        }
        for provider_id in ["official", "relay", "mine"] {
            let own = own_text(&app, provider_id, "config.toml");
            assert!(own.contains("theme = \"light\""), "{provider_id}: {own}");
            assert!(!own.contains("sk-"), "{provider_id}: {own}");
            assert!(!own.contains(".example"), "{provider_id}: {own}");
        }
    }

    #[test]
    #[serial]
    fn codex_keeps_a_handmade_table_with_its_provider() {
        let app = AppType::Codex;
        let (_home, state) = state_with(&app, &two_rows(&app));
        let path = live_path(&app, "config.toml");
        write_live(&path, "[tui]\ntheme = \"light\"\n");
        ProviderService::switch(&state, app.clone(), "official").unwrap();
        set_enabled(&state, &app, true).unwrap();
        write_live(
            &path,
            "model_provider = \"handmade\"\n\n[model_providers.handmade]\nname = \"handmade\"\nbase_url = \"https://handmade.local/v1\"\n",
        );
        ProviderService::switch(&state, app.clone(), "relay").unwrap();
        assert!(!read_text(&path).contains("handmade"));
        ProviderService::switch(&state, app, "official").unwrap();
        assert!(read_text(&path).contains("https://handmade.local/v1"));
    }

    #[test]
    #[serial]
    fn a_providers_field_is_written_even_when_the_user_has_the_same_value() {
        let (_home, state, path) =
            claude_state(json!({ "env": { "CLAUDE_CODE_MAX_OUTPUT_TOKENS": "32000" } }));
        set_enabled(&state, &AppType::Claude, true).unwrap();
        for provider_id in ["relay", "official", "relay"] {
            switch_claude(&state, provider_id);
        }
        assert_eq!(
            read_json(&path)["env"]["CLAUDE_CODE_MAX_OUTPUT_TOKENS"],
            "32000"
        );

        let app = AppType::Codex;
        for (id, settings) in [
            two_rows(&app)[0].clone(),
            ("relay", codex_route("custom", RELAY_KEY, "relay.example")),
        ] {
            let mut provider = Provider::with_id(id.into(), id.into(), settings, None);
            provider.category = (id == "official").then(|| "official".into());
            state.db.save_provider(&app, &provider).unwrap();
        }
        let path = live_path(&app, "config.toml");
        write_live(&path, "model_context_window = 200000\n");
        ProviderService::switch(&state, app.clone(), "official").unwrap();
        set_enabled(&state, &app, true).unwrap();
        for provider_id in ["relay", "official", "relay"] {
            ProviderService::switch(&state, app.clone(), provider_id).unwrap();
            let live = read_text(&path);
            assert!(live.contains("model_context_window = 200000"), "{live}");
        }
    }

    #[test]
    #[serial]
    fn a_valid_codex_profile_never_blocks_turning_it_on_or_switching() {
        let app = AppType::Codex;
        let [official, relay] = two_rows(&app);
        let third = ("third", codex_route("custom", "sk-third", "third.example"));
        let (_home, state) = state_with(&app, &[official, relay, third]);
        let path = live_path(&app, "config.toml");
        write_live(
            &path,
            "profile = \"p\"\n\n[profiles.p]\nmodel_provider = \"custom\"\n",
        );
        ProviderService::switch(&state, app.clone(), "relay").unwrap();
        set_enabled(&state, &app, true).unwrap();
        ProviderService::switch(&state, app, "third").unwrap();
        assert!(read_text(&path).contains("https://third.example/v1"));
    }

    #[test]
    #[serial]
    fn a_codex_profile_that_redirects_requests_is_refused_on_the_way_back() {
        let app = AppType::Codex;
        let (_home, state) = state_with(&app, &two_rows(&app));
        let path = live_path(&app, "config.toml");
        write_live(&path, "[tui]\ntheme = \"light\"\n");
        ProviderService::switch(&state, app.clone(), "relay").unwrap();
        set_enabled(&state, &app, true).unwrap();
        write_live(
            &path,
            &format!(
                "profile = \"p\"\n{}\n[profiles.p]\nmodel_provider = \"openai\"\n",
                read_text(&path)
            ),
        );
        ProviderService::switch(&state, app.clone(), "official").unwrap();
        let before = read_text(&path);
        assert!(!before.contains("profile"), "{before}");
        let own_path = provider_dir(&DeviceStore::for_device(), &app, "relay").join("config.toml");
        let error = ProviderService::switch(&state, app, "relay").unwrap_err();
        assert!(
            error.to_string().contains(&own_path.display().to_string()),
            "{error}"
        );
        assert_eq!(read_text(&path), before);
    }

    #[test]
    #[serial]
    fn mcp_edits_made_on_another_provider_reach_every_provider() {
        let app = AppType::Codex;
        let rows = two_rows(&app);
        let (_home, state) = state_with(&app, &rows);
        let path = live_path(&app, "config.toml");
        write_live(
            &path,
            "# kept\n[tui]\ntheme = \"light\"\n\n[mcp_servers.first]\ncommand = \"first\"\n",
        );
        ProviderService::switch(&state, app.clone(), "official").unwrap();
        set_enabled(&state, &app, true).unwrap();
        write_live(&path, &read_text(&path).replace("first", "second"));

        let base = ProviderService::editor_view_with_meta(
            &state,
            app.clone(),
            &rows[1].1,
            None,
            Some("relay"),
            None,
        )
        .unwrap()
        .settings;
        let config = base["config"].as_str().unwrap().to_string();
        assert!(config.contains("[mcp_servers.second]"), "{config}");
        assert!(!config.contains("[mcp_servers.first]"), "{config}");

        let mut edited = base.clone();
        edited["config"] = json!(config.replace("second", "third").replace("light", "dark"));
        let outcome = ProviderService::update_from_editor_with_outcome(
            &state,
            app.clone(),
            None,
            Provider::with_id("relay".into(), "relay".into(), edited, None),
            Some(EditorSave {
                base,
                draft: None,
                on_conflict: Default::default(),
            }),
        )
        .unwrap();
        assert!(outcome.client_config_changed);
        let live = read_text(&path);
        assert!(live.contains("# kept"), "{live}");
        assert!(live.contains("theme = \"light\""), "{live}");
        assert!(live.contains("[mcp_servers.third]"), "{live}");
        assert!(!live.contains("second"), "{live}");
        ProviderService::switch(&state, app, "relay").unwrap();
        let live = read_text(&path);
        assert!(live.contains("theme = \"dark\""), "{live}");
        assert!(live.contains("[mcp_servers.third]"), "{live}");
    }

    #[test]
    #[serial]
    fn a_missing_or_empty_live_file_keeps_the_saved_copy() {
        let (_home, state, path) = claude_state(json!({ "theme": "light" }));
        set_enabled(&state, &AppType::Claude, true).unwrap();
        for provider_id in ["relay", "official"] {
            if provider_id == "relay" {
                std::fs::remove_file(&path).unwrap();
            } else {
                write_live(&path, "");
            }
            switch_claude(&state, provider_id);
            assert_eq!(read_json(&path)["theme"], "light", "{provider_id}");
        }
    }

    #[test]
    #[serial]
    fn a_missing_live_file_brings_the_saved_mcp_servers_back() {
        let app = AppType::GrokBuild;
        let (_home, state) = state_with(&app, &two_rows(&app));
        let path = live_path(&app, "config.toml");
        write_live(&path, "[mcp_servers.kept]\ncommand = \"kept\"\n");
        ProviderService::switch(&state, app.clone(), "official").unwrap();
        set_enabled(&state, &app, true).unwrap();
        std::fs::remove_file(&path).unwrap();
        ProviderService::switch(&state, app, "relay").unwrap();
        let live = read_text(&path);
        assert!(live.contains("[mcp_servers.kept]"), "{live}");
        assert!(live.contains(RELAY_KEY), "{live}");
    }

    #[test]
    #[serial]
    fn returning_to_direct_mode_brings_the_current_providers_settings() {
        let app = AppType::Claude;
        let (_home, state, path) = claude_state(json!({ "theme": "light" }));
        set_enabled(&state, &app, true).unwrap();
        switch_claude(&state, "relay");
        edit_json(&path, |live| live["theme"] = json!("dark"));
        let route_env = json!({ "CLAUDE_CODE_MAX_CONTEXT_TOKENS": "200000" });
        let settle = |pointer: Option<&str>, mode| {
            let mut target = PendingTarget::mode(ModeState {
                mode: Some(mode),
                attached: mode == Mode::Proxy,
                contract: (mode == Mode::Proxy).then(|| Contract {
                    version: 1,
                    key: "route".into(),
                    exclusive: route_env.as_object().unwrap().clone(),
                }),
                ..ModeState::default()
            });
            target.pointer = pointer.map(str::to_string);
            crate::mode::operation::AppWrite::begin(&state.db, app.as_str())
                .unwrap()
                .run("mode", &[], target)
                .unwrap();
        };
        settle(None, Mode::Proxy);
        edit_json(&path, |live| live["env"] = route_env.clone());
        settle(Some("official"), Mode::Proxy);
        assert_eq!(read_json(&path)["theme"], "dark");
        settle(None, Mode::Direct);
        assert_eq!(read_json(&path)["theme"], "light");
        let relay_own: Value =
            serde_json::from_str(&own_text(&app, "relay", "settings.json")).unwrap();
        assert_eq!(relay_own, json!({ "theme": "dark", "env": {} }));
        switch_claude(&state, "relay");
        assert_eq!(read_json(&path)["theme"], "dark");
    }

    #[test]
    #[serial]
    fn a_pointer_moved_without_a_swap_never_mixes_two_providers() {
        let app = AppType::Claude;
        let (_home, state, path) = claude_state(json!({ "theme": "light" }));
        let third = Provider::with_id("third".into(), "third".into(), json!({ "env": {} }), None);
        state.db.save_provider(&app, &third).unwrap();
        set_enabled(&state, &app, true).unwrap();
        switch_claude(&state, "relay");
        edit_json(&path, |live| live["theme"] = json!("relay-theme"));

        crate::mode::operation::commit_target(
            &state.db,
            &DeviceStore::for_device(),
            app.as_str(),
            &PendingTarget::pointer(Some("third".into())),
        )
        .unwrap();
        switch_claude(&state, "official");
        assert_eq!(read_json(&path)["theme"], "light");
        switch_claude(&state, "third");
        assert_eq!(read_json(&path)["theme"], "light");
        switch_claude(&state, "relay");
        assert_eq!(read_json(&path)["theme"], "relay-theme");
        let relay_own: Value =
            serde_json::from_str(&own_text(&app, "relay", "settings.json")).unwrap();
        assert_eq!(relay_own, json!({ "theme": "relay-theme", "env": {} }));
    }

    #[test]
    #[serial]
    fn a_save_that_meets_a_switch_changes_nothing() {
        let app = AppType::Claude;
        let (_home, state, path) = claude_state(json!({ "theme": "light" }));
        set_enabled(&state, &app, true).unwrap();
        for (edited_id, switched_id) in [("relay", "relay"), ("relay", "official")] {
            let scope = enter_save(&state, &app, edited_id).unwrap();
            crate::mode::operation::commit_target(
                &state.db,
                &DeviceStore::for_device(),
                app.as_str(),
                &PendingTarget::pointer(Some(switched_id.into())),
            )
            .unwrap();
            let before = read_text(&path);
            crate::mode::operation::AppWrite::begin(&state.db, app.as_str())
                .unwrap()
                .run("edit", &[], PendingTarget::default())
                .unwrap_err();
            assert_eq!(read_text(&path), before);
            drop(scope);
        }
    }

    #[test]
    #[serial]
    fn a_damaged_state_file_turns_the_separation_off() {
        let (_home, state, path) = claude_state(json!({ "theme": "light" }));
        set_enabled(&state, &AppType::Claude, true).unwrap();
        let store = DeviceStore::for_device();
        write_live(&store.file(ISOLATION_DIR).join(ENABLED_FILE), "");
        switch_claude(&state, "relay");
        assert_eq!(read_json(&path)["env"]["ANTHROPIC_AUTH_TOKEN"], RELAY_KEY);
        assert!(enabled_apps().is_empty());
    }

    #[test]
    #[serial]
    fn grok_keeps_the_title_model_each_provider_chose() {
        let app = AppType::GrokBuild;
        let (_home, state) = state_with(&app, &two_rows(&app));
        let path = live_path(&app, "config.toml");
        let title_model = || {
            let live = read_text(&path).parse::<DocumentMut>().unwrap();
            live.get("models")
                .and_then(|models| models.get("session_summary"))
                .and_then(Item::as_str)
                .map(str::to_string)
        };
        write_live(&path, "[ui]\ntheme = \"light\"\n");
        ProviderService::switch(&state, app.clone(), "official").unwrap();
        set_enabled(&state, &app, true).unwrap();
        write_live(&path, "[models]\nsession_summary = \"grok-4.6\"\n");

        ProviderService::switch(&state, app.clone(), "relay").unwrap();
        assert_eq!(title_model().as_deref(), Some("relay"));
        write_live(
            &path,
            &read_text(&path).replace(
                "session_summary = \"relay\"",
                "session_summary = \"my-model\"",
            ),
        );
        ProviderService::switch(&state, app.clone(), "official").unwrap();
        assert_eq!(title_model().as_deref(), Some("grok-4.6"));
        ProviderService::switch(&state, app, "relay").unwrap();
        assert_eq!(title_model().as_deref(), Some("my-model"));
    }

    #[test]
    #[serial]
    fn gemini_keeps_both_files_apart() {
        let app = AppType::Gemini;
        let (_home, state) = state_with(&app, &two_rows(&app));
        let env_path = live_path(&app, "gemini.env");
        let settings_path = live_path(&app, "settings.json");
        write_live(&env_path, "OWN=1\n");
        write_live(
            &settings_path,
            r#"{"ui":{"theme":"light"},"mcpServers":{"a":{}}}"#,
        );
        ProviderService::switch(&state, app.clone(), "official").unwrap();
        set_enabled(&state, &app, true).unwrap();

        ProviderService::switch(&state, app.clone(), "relay").unwrap();
        write_live(&env_path, &read_text(&env_path).replace("OWN=1", "OWN=2"));
        edit_json(&settings_path, |live| {
            live["ui"]["theme"] = json!("dark");
            live["mcpServers"] = json!({ "b": {} });
        });

        ProviderService::switch(&state, app.clone(), "official").unwrap();
        assert_eq!(read_text(&env_path), "OWN=1\n");
        let live = read_json(&settings_path);
        assert_eq!(live["ui"]["theme"], "light");
        assert_eq!(live["mcpServers"], json!({ "b": {} }));
        assert_eq!(live["security"]["auth"]["selectedType"], "oauth-personal");
        assert_eq!(own_text(&app, "relay", "gemini.env"), "OWN=2\n");

        ProviderService::switch(&state, app, "relay").unwrap();
        assert!(read_text(&env_path).starts_with("OWN=2\n"));
        assert!(read_text(&env_path).contains(RELAY_KEY));
        assert_eq!(read_json(&settings_path)["ui"]["theme"], "dark");
    }

    #[test]
    #[serial]
    fn grok_keeps_its_settings_apart() {
        let app = AppType::GrokBuild;
        let (_home, state) = state_with(&app, &two_rows(&app));
        let path = live_path(&app, "config.toml");
        write_live(&path, "[ui]\ntheme = \"light\"\n");
        ProviderService::switch(&state, app.clone(), "official").unwrap();
        set_enabled(&state, &app, true).unwrap();

        ProviderService::switch(&state, app.clone(), "relay").unwrap();
        write_live(&path, &read_text(&path).replace("light", "dark"));
        ProviderService::switch(&state, app.clone(), "official").unwrap();
        let live = read_text(&path);
        assert!(live.contains("theme = \"light\""), "{live}");
        assert!(!live.contains("relay"), "{live}");
        let own = own_text(&app, "relay", "config.toml");
        assert!(
            own.contains("theme = \"dark\"") && !own.contains(RELAY_KEY),
            "{own}"
        );

        ProviderService::switch(&state, app, "relay").unwrap();
        let live = read_text(&path);
        assert!(
            live.contains("theme = \"dark\"") && live.contains(RELAY_KEY),
            "{live}"
        );
    }

    #[test]
    #[serial]
    fn antigravity_keeps_its_settings_apart() {
        let app = AppType::Agy;
        let (_home, state) = state_with(&app, &two_rows(&app));
        let path = live_path(&app, "config.json");
        write_live(&path, r#"{"userSettings":{"theme":"light"}}"#);
        ProviderService::switch(&state, app.clone(), "official").unwrap();
        set_enabled(&state, &app, true).unwrap();

        ProviderService::switch(&state, app.clone(), "relay").unwrap();
        assert_eq!(read_json(&path)["gateway"]["apiKey"], RELAY_KEY);
        edit_json(&path, |live| live["userSettings"]["theme"] = json!("dark"));
        ProviderService::switch(&state, app.clone(), "official").unwrap();
        assert_eq!(
            read_json(&path),
            json!({ "userSettings": { "theme": "light" } })
        );
        ProviderService::switch(&state, app, "relay").unwrap();
        assert_eq!(read_json(&path)["userSettings"]["theme"], "dark");
        assert_eq!(read_json(&path)["gateway"]["apiKey"], RELAY_KEY);
    }

    #[test]
    #[serial]
    fn repointing_without_a_write_swaps_the_settings_and_keeps_the_connection() {
        let app = AppType::Claude;
        let (_home, state, path) = claude_state(json!({ "theme": "light" }));
        set_enabled(&state, &app, true).unwrap();
        switch_claude(&state, "relay");
        edit_json(&path, |live| live["theme"] = json!("dark"));

        crate::mode::operation::AppWrite::begin(&state.db, app.as_str())
            .unwrap()
            .run(
                crate::mode::state::op::SWITCH,
                &[],
                PendingTarget::pointer(Some("official".into())),
            )
            .unwrap();

        let live = read_json(&path);
        assert_eq!(live["theme"], "light");
        assert_eq!(live["env"]["ANTHROPIC_AUTH_TOKEN"], RELAY_KEY);
        assert_eq!(
            direct_id(&state.db, &app).unwrap().as_deref(),
            Some("official")
        );
        assert!(own_text(&app, "relay", "settings.json").contains("dark"));
    }

    #[test]
    #[serial]
    fn editing_another_provider_stays_in_its_copy_for_every_app() {
        type EditorCase = (AppType, &'static str, &'static str, fn(&mut Value));
        let cases: [EditorCase; 4] = [
            (
                AppType::Codex,
                "config.toml",
                "[tui]\ntheme = \"light\"\n",
                |settings| {
                    let config = settings["config"].as_str().unwrap();
                    settings["config"] = json!(config.replace("light", "dark"));
                },
            ),
            (
                AppType::GrokBuild,
                "config.toml",
                "[ui]\ntheme = \"light\"\n",
                |settings| {
                    let config = settings["config"].as_str().unwrap();
                    settings["config"] = json!(config.replace("light", "dark"));
                },
            ),
            (
                AppType::Gemini,
                "settings.json",
                r#"{"ui":{"theme":"light"}}"#,
                |settings| settings["config"]["ui"]["theme"] = json!("dark"),
            ),
            (
                AppType::Agy,
                "config.json",
                r#"{"userSettings":{"theme":"light"}}"#,
                |settings| settings["liveConfig"]["userSettings"]["theme"] = json!("dark"),
            ),
        ];
        for (app, name, live, edit) in cases {
            let rows = two_rows(&app);
            let (home, state) = state_with(&app, &rows);
            let path = live_path(&app, name);
            write_live(&path, live);
            ProviderService::switch(&state, app.clone(), "official").unwrap();
            set_enabled(&state, &app, true).unwrap();
            let before = read_text(&path);

            let base = ProviderService::editor_view_with_meta(
                &state,
                app.clone(),
                &rows[1].1,
                None,
                Some("relay"),
                None,
            )
            .unwrap()
            .settings;
            let mut edited = base.clone();
            edit(&mut edited);
            assert_ne!(edited, base, "{app:?}");
            let provider = Provider::with_id("relay".into(), "relay".into(), edited, None);
            let editor = Some(EditorSave {
                base,
                draft: None,
                on_conflict: Default::default(),
            });
            let outcome = if app == AppType::Agy {
                let accounts =
                    crate::services::agy_account::AgyAccountManager::new(home.path().join("agy"));
                agy_direct::save_from_editor_with_outcome(&state, &accounts, provider, editor)
            } else {
                ProviderService::update_from_editor_with_outcome(
                    &state,
                    app.clone(),
                    None,
                    provider,
                    editor,
                )
            }
            .unwrap();

            assert!(!outcome.client_config_changed, "{app:?}");
            assert_eq!(read_text(&path), before, "{app:?}");
            ProviderService::switch(&state, app.clone(), "relay").unwrap();
            assert!(read_text(&path).contains("dark"), "{app:?}");
            ProviderService::switch(&state, app.clone(), "official").unwrap();
            assert!(read_text(&path).contains("light"), "{app:?}");
        }
    }

    #[test]
    #[serial]
    fn apps_with_one_file_for_all_providers_are_refused() {
        let (_home, state) = state_with(&AppType::OpenCode, &[]);
        assert!(set_enabled(&state, &AppType::OpenCode, true).is_err());
    }
}
