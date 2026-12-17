//! COSMIC's compositor-owned shortcut map, used instead of X11 grabs on COSMIC Wayland.
//! Only entries tagged and dispatched by Limusic are managed here.
use super::{parse_shortcut, HotkeyAction, HotkeysConfig, Modifiers};
use ron::value::RawValue;
use serde::Deserialize;
use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::path::{Path, PathBuf};

const CONFIG: &str = "cosmic/com.system76.CosmicSettings.Shortcuts/v1";
const PREFIX: &str = "Limusic (managed): ";
type Map = BTreeMap<Box<RawValue>, Box<RawValue>>;
type Errors = HashMap<HotkeyAction, String>;

pub(super) fn active() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some()
        && std::env::var("XDG_CURRENT_DESKTOP")
            .unwrap_or_default()
            .split(':')
            .any(|s| s.eq_ignore_ascii_case("COSMIC"))
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd)]
enum Modifier {
    Ctrl,
    Alt,
    Shift,
    Super,
}

#[derive(Debug, Deserialize)]
struct Binding {
    modifiers: Vec<Modifier>,
    #[serde(default, deserialize_with = "plain_key")]
    key: Option<String>,
    #[serde(default)]
    keycode: Option<u32>,
    #[serde(default)]
    description: Option<String>,
}

fn plain_key<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    String::deserialize(d).map(Some)
}

#[derive(Deserialize)]
enum Action {
    Spawn(String),
}

fn owned(key: &Binding, value: &RawValue) -> bool {
    let Some(name) = key.description.as_deref().and_then(|s| s.strip_prefix(PREFIX)) else {
        return false;
    };
    let Ok(action) = serde_json::from_value::<HotkeyAction>(serde_json::Value::String(name.into()))
    else {
        return false;
    };
    let Ok(Action::Spawn(command)) = value.into_rust() else { return false };
    let args = ["--hotkey".to_owned(), name.to_owned()];
    command.ends_with(&format!(" --hotkey {name}")) && super::action_from_args(&args) == Some(action)
}

fn normalized_key(key: &str) -> String {
    match key.to_ascii_lowercase().as_str() {
        "page_up" | "pageup" => "prior".into(),
        "page_down" | "pagedown" => "next".into(),
        other => other.into(),
    }
}

fn conflicts(a: &Binding, b: &Binding) -> bool {
    let mut am = a.modifiers.clone();
    let mut bm = b.modifiers.clone();
    am.sort();
    am.dedup();
    bm.sort();
    bm.dedup();
    if am != bm {
        return false;
    }
    // A physical keycode cannot be compared to a keysym without the active keymap.
    // Conservatively leave such bindings alone rather than stealing them.
    a.keycode.is_some()
        || b.keycode.is_some()
        || a.key.as_deref().map(normalized_key) == b.key.as_deref().map(normalized_key)
}

fn key_for(combo: &str) -> Result<Binding, String> {
    let shortcut = parse_shortcut(combo)?;
    let mut modifiers = Vec::new();
    for (flag, modifier) in [
        (Modifiers::CONTROL, Modifier::Ctrl),
        (Modifiers::ALT, Modifier::Alt),
        (Modifiers::SHIFT, Modifier::Shift),
        (Modifiers::SUPER, Modifier::Super),
    ] {
        if shortcut.mods.contains(flag) {
            modifiers.push(modifier);
        }
    }
    // Convert the plugin's physical key names to the XKB names COSMIC accepts.
    let code = format!("{:?}", shortcut.key);
    let key = match code.as_str() {
        "ArrowUp" => "Up".into(),
        "ArrowDown" => "Down".into(),
        "ArrowLeft" => "Left".into(),
        "ArrowRight" => "Right".into(),
        "PageUp" => "Prior".into(),
        "PageDown" => "Next".into(),
        "Space" => "space".into(),
        "Enter" => "Return".into(),
        "Backspace" => "BackSpace".into(),
        "Minus" => "minus".into(),
        "Equal" => "equal".into(),
        "BracketLeft" => "bracketleft".into(),
        "BracketRight" => "bracketright".into(),
        "Backslash" => "backslash".into(),
        "Semicolon" => "semicolon".into(),
        "Quote" => "apostrophe".into(),
        "Comma" => "comma".into(),
        "Period" => "period".into(),
        "Slash" => "slash".into(),
        "Home" | "End" | "Insert" | "Delete" | "Tab" | "Escape" => code.clone(),
        s if s.starts_with("Key") && s.len() == 4 => s[3..].to_ascii_lowercase(),
        s if s.starts_with("Digit") && s.len() == 6 => s[5..].into(),
        s if s.starts_with("Numpad") && s.len() == 7 => format!("KP_{}", &s[6..]),
        s if s.starts_with('F') && s[1..].parse::<u8>().is_ok() => s.into(),
        _ => return Err(format!("Unsupported COSMIC shortcut key: {code}")),
    };
    Ok(Binding { modifiers, key: Some(key), keycode: None, description: None })
}

fn raw(input: String) -> Result<Box<RawValue>, String> {
    RawValue::from_boxed_ron(input.into_boxed_str()).map_err(|e| e.to_string())
}

fn plan(
    mut custom: Map,
    defaults: &Map,
    config: &HotkeysConfig,
    program: &str,
) -> Result<(Map, Errors), String> {
    let mut occupied = Vec::new();
    let mut remove = Vec::new();
    for (key, value) in &custom {
        let binding: Binding = key.into_rust().map_err(|e| e.to_string())?;
        if owned(&binding, value) {
            remove.push(key.clone());
        } else {
            occupied.push(binding);
        }
    }
    for key in remove {
        custom.remove(&key);
    }
    let mut errors = HashMap::new();
    if !config.enabled {
        return Ok((custom, errors));
    }
    for key in defaults.keys() {
        occupied.push(key.into_rust::<Binding>().map_err(|e| e.to_string())?);
    }
    let mut requested: Vec<_> = config.bindings.iter().collect();
    requested.sort_by_key(|(action, _)| format!("{action:?}"));
    for (&action, combo) in requested {
        if combo.trim().is_empty() {
            continue;
        }
        let binding = match key_for(combo) {
            Ok(binding) => binding,
            Err(error) => {
                errors.insert(action, error);
                continue;
            }
        };
        if occupied.iter().any(|other| conflicts(&binding, other)) {
            errors.insert(action, "Shortcut is already assigned in COSMIC".into());
            continue;
        }
        let name = serde_json::to_value(action)
            .map_err(|e| e.to_string())?
            .as_str()
            .ok_or("Invalid shortcut action")?
            .to_owned();
        let modifiers = binding
            .modifiers
            .iter()
            .map(|m| format!("{m:?}"))
            .collect::<Vec<_>>()
            .join(",");
        let key = ron::to_string(&binding.key.as_deref().unwrap_or_default())
            .map_err(|e| e.to_string())?;
        let description = ron::to_string(&format!("{PREFIX}{name}")).map_err(|e| e.to_string())?;
        let command = ron::to_string(&format!("{program} --hotkey {name}"))
            .map_err(|e| e.to_string())?;
        custom.insert(
            raw(format!("(modifiers:[{modifiers}],key:{key},description:Some({description}))"))?,
            raw(format!("Spawn({command})"))?,
        );
        occupied.push(binding);
    }
    Ok((custom, errors))
}

fn read_optional(path: &Path) -> Result<Option<String>, String> {
    match std::fs::read_to_string(path) {
        Ok(value) => Ok(Some(value)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

fn parse(input: Option<&str>) -> Result<Map, String> {
    ron::from_str(input.unwrap_or("{}")).map_err(|e| format!("Invalid COSMIC shortcut map: {e}"))
}

fn xdg_home(var: &str, fallback: &str) -> Result<PathBuf, String> {
    std::env::var_os(var)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|p| PathBuf::from(p).join(fallback)))
        .ok_or_else(|| format!("Cannot locate {var}"))
}

fn defaults_at(dir: &Path) -> Result<Map, String> {
    if let Some(value) = read_optional(&dir.join("defaults"))? {
        return parse(Some(&value));
    }
    let home = xdg_home("XDG_DATA_HOME", ".local/share")?;
    let dirs = std::env::var_os("XDG_DATA_DIRS")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    for root in std::iter::once(home).chain(std::env::split_paths(&dirs)) {
        if let Some(value) = read_optional(&root.join(CONFIG).join("defaults"))? {
            return parse(Some(&value));
        }
    }
    Err("Cannot locate COSMIC default shortcuts; refusing to overwrite unknown bindings".into())
}

pub(super) fn apply(config: &HotkeysConfig) -> Result<Errors, String> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = LOCK.lock().map_err(|e| e.to_string())?;
    let dir = xdg_home("XDG_CONFIG_HOME", ".config")?.join(CONFIG);
    let path = dir.join("custom");
    let original = read_optional(&path)?;
    let before = parse(original.as_deref())?;
    let defaults = if config.enabled { defaults_at(&dir)? } else { Map::new() };
    let executable = std::env::var_os("APPIMAGE")
        .map(PathBuf::from)
        .or_else(|| std::env::current_exe().ok())
        .ok_or("Cannot locate Limusic executable")?;
    let executable = executable.to_str().ok_or("Limusic executable path is not UTF-8")?;
    let program = format!("'{}'", executable.replace('\'', "'\\''"));
    let (after, errors) = plan(before.clone(), &defaults, config, &program)?;
    if before == after {
        return Ok(errors);
    }
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    if std::fs::symlink_metadata(&path).is_ok_and(|m| !m.file_type().is_file()) {
        return Err("COSMIC shortcut file is not a regular file".into());
    }
    let mut temp = tempfile::NamedTempFile::new_in(&dir).map_err(|e| e.to_string())?;
    let output = ron::ser::to_string_pretty(&after, ron::ser::PrettyConfig::default())
        .map_err(|e| e.to_string())?;
    temp.write_all(output.as_bytes()).map_err(|e| e.to_string())?;
    temp.as_file().sync_all().map_err(|e| e.to_string())?;
    if read_optional(&path)? != original {
        return Err("COSMIC shortcuts changed concurrently; retry in Limusic Settings".into());
    }
    temp.persist(&path).map_err(|e| e.to_string())?;
    Ok(errors)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_registration_preserves_other_actions_and_removes_only_ours() {
        let original = parse(Some(
            r#"{
                (modifiers:[Super],key:"q"): Close,
                (modifiers:[Ctrl,Alt],key:"space"): Spawn("other"),
                (modifiers:[Super],key:"x"): FutureAction(42),
            }"#,
        ))
        .unwrap();
        let mut config = HotkeysConfig { enabled: true, ..Default::default() };
        let (added, errors) = plan(original.clone(), &Map::new(), &config, "'/opt/app'").unwrap();
        assert!(errors.contains_key(&HotkeyAction::PlayPause));
        assert_eq!(added.len(), original.len() + config.bindings.len() - 1);
        let serialized = ron::to_string(&added).unwrap();
        let roundtrip = parse(Some(&serialized)).unwrap();
        let (again, _) = plan(roundtrip, &Map::new(), &config, "'/opt/app'").unwrap();
        assert_eq!(added, again);
        config.enabled = false;
        let (removed, _) = plan(again, &Map::new(), &config, "'/opt/app'").unwrap();
        assert_eq!(original, removed);
    }

    #[test]
    fn detects_default_conflicts_and_aliases() {
        let defaults = parse(Some(r#"{(modifiers:[Alt,Ctrl],key:"Page_Up"): ZoomIn}"#)).unwrap();
        let config = HotkeysConfig { enabled: true, ..Default::default() };
        let (_, errors) = plan(Map::new(), &defaults, &config, "'/opt/app'").unwrap();
        assert!(errors.contains_key(&HotkeyAction::SeekForward));
        assert_eq!(key_for("Ctrl+Alt+Right").unwrap().key.as_deref(), Some("Right"));
        assert_eq!(key_for("Ctrl+Shift+A").unwrap().key.as_deref(), Some("a"));
        assert!(parse(Some("{ invalid")).is_err());
    }
}
