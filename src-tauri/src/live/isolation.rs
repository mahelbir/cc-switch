use std::cell::RefCell;
use std::marker::PhantomData;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use serde_json::{Map, Value};
use toml_edit::{Item, TableLike};

use super::engine;
use super::patch::dotenv::{self, DotenvPatch};
use super::patch::json::{self as patch_json, JsonPatch};
use super::patch::toml::{self as patch_toml, same_value, TomlPatch};
use super::patch::{decode_utf8, KeyPath, LivePatch, LiveWriteError};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Json,
    Toml,
    Dotenv,
}

#[derive(Debug, Clone)]
pub struct IsolatedFile {
    pub live_path: PathBuf,
    pub name: &'static str,
    pub format: Format,
    pub shared_keys: &'static [&'static str],
}

impl IsolatedFile {
    pub fn share_keys(&self, own: &[u8], live: &[u8]) -> Result<Vec<u8>, LiveWriteError> {
        let path = &self.live_path;
        match self.format {
            Format::Json => {
                let (live_doc, _) = patch_json::parse(path, Some(live))?;
                let (mut own_doc, own_style) = patch_json::parse(path, Some(own))?;
                let mut patch = JsonPatch::default();
                for shared_key in self.shared_keys {
                    let key_path = KeyPath::new(&[shared_key]);
                    match (live_doc.get(shared_key), own_doc.get(shared_key)) {
                        (shared, kept) if shared == kept => {}
                        (Some(shared), _) => patch.set.push((key_path, shared.clone())),
                        (None, _) => patch.remove.push(key_path),
                    }
                }
                if patch.set.is_empty() && patch.remove.is_empty() {
                    return Ok(own.to_vec());
                }
                patch.apply_to(path, &mut own_doc)?;
                patch_json::serialize(path, &own_doc, &own_style)
            }
            Format::Toml => {
                let live_doc = patch_toml::parse(path, Some(live))?;
                let mut own_doc = patch_toml::parse(path, Some(own))?;
                let mut patch = TomlPatch::default();
                for shared_key in self.shared_keys {
                    let key_path = KeyPath::new(&[shared_key]);
                    match (live_doc.get(shared_key), own_doc.get(shared_key)) {
                        (None, None) => {}
                        (Some(shared), Some(kept)) if same_item(shared, kept) => {}
                        (Some(shared), _) => patch.set.push((key_path, shared.clone())),
                        (None, _) => patch.remove.push(key_path),
                    }
                }
                if patch.set.is_empty() && patch.remove.is_empty() {
                    return Ok(own.to_vec());
                }
                patch.apply_to(path, &mut own_doc)?;
                Ok(own_doc.to_string().into_bytes())
            }
            Format::Dotenv => Ok(own.to_vec()),
        }
    }

    pub fn own_view(
        &self,
        own: Option<&[u8]>,
        live: Option<&[u8]>,
    ) -> Result<Option<Vec<u8>>, LiveWriteError> {
        match (own, live) {
            (Some(own), Some(live)) if !is_blank(live) => self.share_keys(own, live).map(Some),
            (own, live) => Ok(own.or(live).map(<[u8]>::to_vec)),
        }
    }

    pub fn carry_provider_part(
        &self,
        own: &[u8],
        stripped: &[u8],
        live: &[u8],
    ) -> Result<Vec<u8>, LiveWriteError> {
        if is_blank(live) {
            return Ok(own.to_vec());
        }
        let path = &self.live_path;
        let own = self.share_keys(own, live)?;
        match self.format {
            Format::Json => {
                let (before, _) = patch_json::parse(path, Some(stripped))?;
                let (after, _) = patch_json::parse(path, Some(live))?;
                let (mut own_doc, own_style) = patch_json::parse(path, Some(&own))?;
                let mut patch = JsonPatch::default();
                if let Some(after) = after.as_object() {
                    collect_added_json(
                        &KeyPath::root(),
                        before.as_object(),
                        after,
                        own_doc.as_object(),
                        &mut patch,
                    );
                }
                patch.apply_to(path, &mut own_doc)?;
                patch_json::serialize(path, &own_doc, &own_style)
            }
            Format::Toml => {
                let before = patch_toml::parse(path, Some(stripped))?;
                let after = patch_toml::parse(path, Some(live))?;
                let mut own_doc = patch_toml::parse(path, Some(&own))?;
                let mut patch = TomlPatch::default();
                collect_added_toml(
                    &KeyPath::root(),
                    Some(before.as_table()),
                    after.as_table(),
                    Some(own_doc.as_table()),
                    &mut patch,
                );
                patch.apply_to(path, &mut own_doc)?;
                Ok(own_doc.to_string().into_bytes())
            }
            Format::Dotenv => {
                let before = dotenv::entries(decode_utf8(path, stripped)?);
                let kept = dotenv::entries(decode_utf8(path, &own)?);
                let set = dotenv::entries(decode_utf8(path, live)?)
                    .into_iter()
                    .filter(|entry| !before.contains(entry))
                    .filter(|(key, _)| !kept.iter().any(|(kept_key, _)| kept_key == key))
                    .collect();
                DotenvPatch {
                    set,
                    ..DotenvPatch::default()
                }
                .apply(path, Some(&own))
            }
        }
    }

    pub fn restore_user_part(
        &self,
        own: &[u8],
        written: Vec<u8>,
    ) -> Result<Vec<u8>, LiveWriteError> {
        let path = &self.live_path;
        match self.format {
            Format::Json => {
                let (mut own_doc, _) = patch_json::parse(path, Some(own))?;
                let (mut written_doc, written_style) = patch_json::parse(path, Some(&written))?;
                let mut patch = JsonPatch::default();
                if let (Some(own), Some(written)) =
                    (own_doc.as_object_mut(), written_doc.as_object())
                {
                    own.retain(|key, _| !self.shared_keys.contains(&key.as_str()));
                    collect_lost_json(&KeyPath::root(), own, written, &mut patch);
                }
                if patch.set.is_empty() {
                    return Ok(written);
                }
                patch.apply_to(path, &mut written_doc)?;
                patch_json::serialize(path, &written_doc, &written_style)
            }
            Format::Toml => {
                let mut own_doc = patch_toml::parse(path, Some(own))?;
                for shared_key in self.shared_keys {
                    own_doc.remove(shared_key);
                }
                let mut written_doc = patch_toml::parse(path, Some(&written))?;
                let mut patch = TomlPatch::default();
                collect_lost_toml(
                    &KeyPath::root(),
                    own_doc.as_table(),
                    written_doc.as_table(),
                    &mut patch,
                );
                if patch.set.is_empty() {
                    return Ok(written);
                }
                patch.apply_to(path, &mut written_doc)?;
                Ok(written_doc.to_string().into_bytes())
            }
            Format::Dotenv => Ok(written),
        }
    }
}

pub fn is_blank(bytes: &[u8]) -> bool {
    bytes.trim_ascii().is_empty()
}

fn collect_added_json(
    parent: &KeyPath,
    before: Option<&Map<String, Value>>,
    after: &Map<String, Value>,
    own: Option<&Map<String, Value>>,
    patch: &mut JsonPatch,
) {
    for (key, new) in after {
        let old = before.and_then(|before| before.get(key));
        if old == Some(new) {
            continue;
        }
        let key_path = parent.child(key);
        let own_value = own.and_then(|own| own.get(key));
        let old_object = old.and_then(Value::as_object);
        let own_object = own_value.and_then(Value::as_object);
        match new.as_object() {
            Some(new_object) if old_object.is_some() || own_object.is_some() => {
                collect_added_json(&key_path, old_object, new_object, own_object, patch);
            }
            _ if own_value.is_none() => patch.set.push((key_path, new.clone())),
            _ => {}
        }
    }
}

fn collect_added_toml(
    parent: &KeyPath,
    before: Option<&dyn TableLike>,
    after: &dyn TableLike,
    own: Option<&dyn TableLike>,
    patch: &mut TomlPatch,
) {
    for (key, new) in after.iter() {
        let old = before.and_then(|before| before.get(key));
        if old.is_some_and(|old| same_item(old, new)) {
            continue;
        }
        let key_path = parent.child(key);
        let own_item = own.and_then(|own| own.get(key));
        let old_table = old.and_then(Item::as_table_like);
        let own_table = own_item.and_then(Item::as_table_like);
        match new.as_table_like() {
            Some(new_table) if old_table.is_some() || own_table.is_some() => {
                collect_added_toml(&key_path, old_table, new_table, own_table, patch);
            }
            _ if own_item.is_none() => patch.set.push((key_path, new.clone())),
            _ => {}
        }
    }
}

fn collect_lost_json(
    parent: &KeyPath,
    own: &Map<String, Value>,
    written: &Map<String, Value>,
    patch: &mut JsonPatch,
) {
    for (key, own_value) in own {
        let key_path = parent.child(key);
        match (own_value, written.get(key)) {
            (Value::Object(own_object), Some(Value::Object(written_object))) => {
                collect_lost_json(&key_path, own_object, written_object, patch);
            }
            (_, None) => patch.set.push((key_path, own_value.clone())),
            (_, Some(Value::String(blank))) if blank.is_empty() && own_value != blank => {
                patch.set.push((key_path, own_value.clone()));
            }
            _ => {}
        }
    }
}

fn collect_lost_toml(
    parent: &KeyPath,
    own: &dyn TableLike,
    written: &dyn TableLike,
    patch: &mut TomlPatch,
) {
    for (key, own_item) in own.iter() {
        let key_path = parent.child(key);
        match (own_item.as_table_like(), written.get(key)) {
            (Some(own_table), Some(written_item)) => {
                if let Some(written_table) = written_item.as_table_like() {
                    collect_lost_toml(&key_path, own_table, written_table, patch);
                }
            }
            (None, None) if own_item.is_value() => patch.set.push((key_path, own_item.clone())),
            _ => {}
        }
    }
}

fn same_item(left: &Item, right: &Item) -> bool {
    if let (Some(left), Some(right)) = (left.as_value(), right.as_value()) {
        return same_value(left, right);
    }
    if let (Some(left), Some(right)) = (left.as_table_like(), right.as_table_like()) {
        return same_table(left, right);
    }
    match (left.as_array_of_tables(), right.as_array_of_tables()) {
        (Some(left), Some(right)) => {
            left.len() == right.len()
                && left
                    .iter()
                    .zip(right.iter())
                    .all(|(left, right)| same_table(left, right))
        }
        _ => false,
    }
}

fn same_table(left: &dyn TableLike, right: &dyn TableLike) -> bool {
    left.len() == right.len()
        && left.iter().all(|(key, left_item)| {
            right
                .get(key)
                .is_some_and(|right_item| same_item(left_item, right_item))
        })
}

#[derive(Debug, Clone)]
pub struct EditScope {
    pub app: String,
    pub provider_id: String,
    pub own_files: Vec<(IsolatedFile, PathBuf)>,
}

thread_local! {
    static EDIT_SCOPE: RefCell<Option<EditScope>> = const { RefCell::new(None) };
}

#[must_use]
pub struct EditScopeGuard {
    previous: Option<EditScope>,
    thread_bound: PhantomData<Rc<()>>,
}

impl Drop for EditScopeGuard {
    fn drop(&mut self) {
        EDIT_SCOPE.replace(self.previous.take());
    }
}

impl EditScope {
    pub fn enter(self) -> EditScopeGuard {
        EditScopeGuard {
            previous: EDIT_SCOPE.replace(Some(self)),
            thread_bound: PhantomData,
        }
    }

    pub fn active(app: &str) -> Option<Self> {
        EDIT_SCOPE.with_borrow(|scope| scope.clone().filter(|scope| scope.app == app))
    }
}

pub fn read_current(live_path: &Path) -> Result<Option<Vec<u8>>, LiveWriteError> {
    let live = engine::read_current(live_path)?;
    let own_file = EDIT_SCOPE.with_borrow(|scope| {
        scope
            .iter()
            .flat_map(|scope| &scope.own_files)
            .find(|(file, _)| file.live_path == live_path)
            .cloned()
    });
    let Some((file, own_path)) = own_file else {
        return Ok(live);
    };
    let own = engine::read_current(&own_path)?;
    file.own_view(own.as_deref(), live.as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(format: Format, shared_keys: &'static [&'static str]) -> IsolatedFile {
        IsolatedFile {
            live_path: PathBuf::from("/live/settings"),
            name: "settings",
            format,
            shared_keys,
        }
    }

    fn text(bytes: Vec<u8>) -> String {
        String::from_utf8(bytes).unwrap()
    }

    fn json(bytes: Vec<u8>) -> Value {
        serde_json::from_slice(&bytes).unwrap()
    }

    #[test]
    fn json_carries_the_provider_part_onto_own_settings() {
        let carried = file(Format::Json, &["mcpServers"])
            .carry_provider_part(
                br#"{"enabledPlugins":{"x":true},"env":{"OWN":"2"},"mcpServers":{"old":{}}}"#,
                br#"{"env":{"LEFT":"1"},"enabledPlugins":{"x":false},"security":{"auth":{"enforced":"left"}},"mcpServers":{"a":{}}}"#,
                br#"{"env":{"LEFT":"1","ANTHROPIC_BASE_URL":"https://left"},"enabledPlugins":{"x":false},"security":{"auth":{"enforced":"left","selectedType":"oauth"}},"mcpServers":{"a":{}},"model":"opus"}"#,
            )
            .unwrap();
        assert_eq!(
            json(carried),
            serde_json::json!({
                "enabledPlugins": {"x": true},
                "env": {"OWN": "2", "ANTHROPIC_BASE_URL": "https://left"},
                "mcpServers": {"a": {}},
                "security": {"auth": {"selectedType": "oauth"}},
                "model": "opus"
            })
        );
    }

    #[test]
    fn toml_carries_the_provider_part_and_keeps_own_comments() {
        let carried = text(
            file(Format::Toml, &["mcp_servers"])
                .carry_provider_part(
                    b"# mine\npersonality = \"own\"\n\n[plugins.pdf]\nenabled = false\n\n[mcp_servers.old]\ncommand = \"old\"\n",
                    b"personality = \"left\"\n\n[mcp_servers.a]\ncommand = \"a\"\n",
                    b"personality = \"left\"\nmodel = \"left\"\n\n[model_providers.custom]\nbase_url = \"https://left\"\n\n[mcp_servers.a]\ncommand = \"a\"\n",
                )
                .unwrap(),
        );
        assert!(
            carried.starts_with("# mine\npersonality = \"own\"\n"),
            "{carried}"
        );
        let carried: toml_edit::DocumentMut = carried.parse().unwrap();
        assert_eq!(carried["model"].as_str(), Some("left"));
        assert_eq!(
            carried["model_providers"]["custom"]["base_url"].as_str(),
            Some("https://left")
        );
        assert_eq!(carried["plugins"]["pdf"]["enabled"].as_bool(), Some(false));
        assert_eq!(carried["mcp_servers"]["a"]["command"].as_str(), Some("a"));
        assert!(carried["mcp_servers"].get("old").is_none());
    }

    #[test]
    fn dotenv_carries_the_provider_part_after_own_lines() {
        let carried = file(Format::Dotenv, &[])
            .carry_provider_part(
                b"# mine\nOWN=2\n",
                b"LEFT=1\n",
                b"LEFT=1\nGEMINI_API_KEY=left\n",
            )
            .unwrap();
        assert_eq!(text(carried), "# mine\nOWN=2\nGEMINI_API_KEY=left\n");
    }

    #[test]
    fn restoring_brings_back_removed_and_blanked_user_values_only() {
        let restored = file(Format::Json, &[])
            .restore_user_part(
                br#"{"env":{"LIMIT":"1","GONE":"2","SET":"3"},"theme":"dark"}"#,
                br#"{"env":{"LIMIT":"","SET":"4","URL":"https://next"}}"#.to_vec(),
            )
            .unwrap();
        assert_eq!(
            json(restored),
            serde_json::json!({
                "env": {"LIMIT": "1", "SET": "4", "URL": "https://next", "GONE": "2"},
                "theme": "dark"
            })
        );
        let written = b"a = 1 # kept as written\n".to_vec();
        assert_eq!(
            file(Format::Toml, &[])
                .restore_user_part(b"a = 2\n", written.clone())
                .unwrap(),
            written
        );
    }

    #[test]
    fn carrying_a_route_table_works_beside_a_users_own_table() {
        let handmade = "[model_providers.handmade]\nbase_url = \"https://mine\"\n";
        let carried = text(
            file(Format::Toml, &[])
                .carry_provider_part(
                    handmade.as_bytes(),
                    handmade.as_bytes(),
                    format!("{handmade}\n[model_providers.custom]\nbase_url = \"https://left\"\n")
                        .as_bytes(),
                )
                .unwrap(),
        );
        assert!(carried.contains("https://mine"), "{carried}");
        assert!(carried.contains("https://left"), "{carried}");
    }

    #[test]
    fn sharing_equal_keys_leaves_the_file_as_it_is() {
        let own = b"[mcp_servers.a]\ncommand   =   \"a\" # mine\n";
        let shared = |live: &[u8]| {
            text(
                file(Format::Toml, &["mcp_servers"])
                    .share_keys(own, live)
                    .unwrap(),
            )
        };
        assert_eq!(
            shared(b"[mcp_servers.a]\ncommand = \"a\"\n").as_bytes(),
            own
        );
        assert!(shared(b"[mcp_servers.a]\ncommand = \"b\"\n").contains("\"b\""));
    }

    #[test]
    fn an_edit_scope_ends_with_its_guard() {
        {
            let _guard = EditScope {
                app: "claude".into(),
                provider_id: "relay".into(),
                own_files: Vec::new(),
            }
            .enter();
            assert_eq!(EditScope::active("claude").unwrap().provider_id, "relay");
            assert!(EditScope::active("codex").is_none());
        }
        assert!(EditScope::active("claude").is_none());
    }
}
