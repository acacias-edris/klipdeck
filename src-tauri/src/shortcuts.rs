//! Centralized global shortcut validation, planning, conflict resolution, and SQLite settings persistence.

use klipdeck_core::db::Database;
use klipdeck_core::protocol::BoardProfile;
use serde::{Deserialize, Serialize};
use tauri_plugin_global_shortcut::Shortcut;

pub const SETTING_GLOBAL_SHORTCUTS_ENABLED: &str = "global_shortcuts_enabled";
pub const SETTING_TOGGLE_HOTKEYS_SHORTCUT: &str = "toggle_hotkeys_shortcut";
pub const SETTING_HOTKEY_TOGGLE_CHIME_ENABLED: &str = "hotkey_toggle_chime_enabled";
pub const SETTING_PANIC_SHORTCUT: &str = "panic_shortcut";

pub const DEFAULT_TOGGLE_HOTKEYS_SHORTCUT: &str = "Ctrl+Shift+H";
pub const DEFAULT_PANIC_SHORTCUT: &str = "Shift+Esc";
pub const RESERVED_SEARCH_SHORTCUT: &str = "Ctrl+K";

pub const EVENT_SHORTCUT_SETTINGS_CHANGED: &str = "klipdeck://shortcut-settings-changed";

/// OS-reserved or UI-navigation combinations that cannot be bound globally.
const RESERVED_OS_COMBOS: &[(&str, &str)] = &[
    ("Alt+Tab", "window switching"),
    ("Alt+Shift+Tab", "reverse window switching"),
    ("Alt+F4", "closing windows"),
    ("Alt+Esc", "system window cycling"),
    ("Ctrl+Alt+Delete", "system security attention"),
    ("Ctrl+Shift+Esc", "system task manager"),
    ("Super+L", "screen lock"),
    ("Esc", "modal cancel and recording abort"),
    ("Tab", "keyboard focus navigation"),
    ("Shift+Tab", "reverse keyboard focus navigation"),
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShortcutSettings {
    pub global_shortcuts_enabled: bool,
    pub toggle_hotkeys_shortcut: Option<String>,
    pub hotkey_toggle_chime_enabled: bool,
    pub panic_shortcut: String,
}

impl Default for ShortcutSettings {
    fn default() -> Self {
        Self {
            global_shortcuts_enabled: true,
            toggle_hotkeys_shortcut: Some(DEFAULT_TOGGLE_HOTKEYS_SHORTCUT.to_string()),
            hotkey_toggle_chime_enabled: true,
            panic_shortcut: DEFAULT_PANIC_SHORTCUT.to_string(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShortcutErrorKind {
    ConflictPad,
    ReservedApp,
    ReservedSystem,
    InvalidFormat,
    OsRegistrationFailed,
    NotFound,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShortcutRegistrationIssue {
    pub target: String,
    pub label: String,
    pub shortcut: String,
    pub kind: ShortcutErrorKind,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShortcutSettingsDto {
    pub global_shortcuts_enabled: bool,
    pub toggle_hotkeys_shortcut: Option<String>,
    pub hotkey_toggle_chime_enabled: bool,
    pub panic_shortcut: String,
    pub recording_mode: bool,
    pub os_supported: bool,
    pub registration_errors: Vec<ShortcutRegistrationIssue>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShortcutCommandError {
    pub kind: ShortcutErrorKind,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conflict_pad_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conflict_pad_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shortcut: Option<String>,
}

impl ShortcutCommandError {
    pub fn new(kind: ShortcutErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            conflict_pad_id: None,
            conflict_pad_title: None,
            shortcut: None,
        }
    }

    pub fn invalid_format(message: impl Into<String>, shortcut: Option<String>) -> Self {
        Self {
            kind: ShortcutErrorKind::InvalidFormat,
            message: message.into(),
            conflict_pad_id: None,
            conflict_pad_title: None,
            shortcut,
        }
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(ShortcutErrorKind::NotFound, message)
    }

    pub fn os_registration_failed(shortcut: impl Into<String>, detail: impl AsRef<str>) -> Self {
        let sc = shortcut.into();
        let detail = detail.as_ref().trim();
        let message = if detail.is_empty() {
            format!(
                "OS refused global shortcut \"{sc}\" (Wayland isolation, elevated Admin UIPI window, or claimed by another app). Use the QR Phone PWA for reliable triggers."
            )
        } else {
            format!(
                "OS refused global shortcut \"{sc}\": {detail}. Note: Wayland sessions and elevated Admin games (UIPI) block global hooks — use the QR Phone PWA as a reliable fallback."
            )
        };
        Self {
            kind: ShortcutErrorKind::OsRegistrationFailed,
            message,
            conflict_pad_id: None,
            conflict_pad_title: None,
            shortcut: Some(sc),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShortcutAction {
    ToggleGlobalShortcuts,
    PanicStopAll,
    TriggerPad(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedShortcutRegistration {
    pub target: String,
    pub label: String,
    pub shortcut_str: String,
    pub action: ShortcutAction,
}

fn parse_bool_setting(raw: Option<String>, default: bool) -> bool {
    let Some(s) = raw else {
        return default;
    };
    let trimmed = s.trim();
    if let Ok(val) = serde_json::from_str::<bool>(trimmed) {
        return val;
    }
    trimmed.parse::<bool>().unwrap_or(default)
}

/// Loads persisted shortcut settings from SQLite with documented defaults.
pub fn load_shortcut_settings(db: &Database) -> ShortcutSettings {
    let defaults = ShortcutSettings::default();

    let global_shortcuts_enabled = parse_bool_setting(
        db.get_setting(SETTING_GLOBAL_SHORTCUTS_ENABLED).ok().flatten(),
        defaults.global_shortcuts_enabled,
    );

    let toggle_hotkeys_shortcut = match db.get_setting(SETTING_TOGGLE_HOTKEYS_SHORTCUT).ok().flatten() {
        None => defaults.toggle_hotkeys_shortcut.clone(),
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed == "null" || trimmed.is_empty() {
                None
            } else if let Ok(parsed_opt) = serde_json::from_str::<Option<String>>(trimmed) {
                parsed_opt.and_then(|s| normalize_shortcut(&s).ok().or(Some(s)))
            } else {
                normalize_shortcut(trimmed).ok().or_else(|| Some(trimmed.to_string()))
            }
        }
    };

    let hotkey_toggle_chime_enabled = parse_bool_setting(
        db.get_setting(SETTING_HOTKEY_TOGGLE_CHIME_ENABLED).ok().flatten(),
        defaults.hotkey_toggle_chime_enabled,
    );

    let panic_shortcut = match db.get_setting(SETTING_PANIC_SHORTCUT).ok().flatten() {
        None => defaults.panic_shortcut.clone(),
        Some(raw) => {
            let trimmed = raw.trim();
            let decoded = serde_json::from_str::<String>(trimmed)
                .ok()
                .unwrap_or_else(|| trimmed.to_string());
            if decoded.trim().is_empty() {
                defaults.panic_shortcut
            } else {
                normalize_shortcut(&decoded).unwrap_or(decoded)
            }
        }
    };

    ShortcutSettings {
        global_shortcuts_enabled,
        toggle_hotkeys_shortcut,
        hotkey_toggle_chime_enabled,
        panic_shortcut,
    }
}

pub fn persist_global_shortcuts_enabled(db: &Database, enabled: bool) -> Result<(), String> {
    db.set_setting(SETTING_GLOBAL_SHORTCUTS_ENABLED, &enabled.to_string())
        .map_err(|e| e.to_string())
}

pub fn persist_toggle_hotkeys_shortcut(
    db: &Database,
    shortcut: &Option<String>,
) -> Result<(), String> {
    let json = serde_json::to_string(shortcut).map_err(|e| e.to_string())?;
    db.set_setting(SETTING_TOGGLE_HOTKEYS_SHORTCUT, &json)
        .map_err(|e| e.to_string())
}

pub fn persist_hotkey_toggle_chime_enabled(db: &Database, enabled: bool) -> Result<(), String> {
    db.set_setting(SETTING_HOTKEY_TOGGLE_CHIME_ENABLED, &enabled.to_string())
        .map_err(|e| e.to_string())
}

#[allow(dead_code)]
pub fn persist_panic_shortcut(db: &Database, shortcut: &str) -> Result<(), String> {
    let json = serde_json::to_string(shortcut).map_err(|e| e.to_string())?;
    db.set_setting(SETTING_PANIC_SHORTCUT, &json)
        .map_err(|e| e.to_string())
}

fn canonicalize_key_token(token: &str) -> Option<String> {
    let upper = token.trim().to_ascii_uppercase();
    if upper.is_empty() {
        return None;
    }

    if let Some(letter) = upper.strip_prefix("KEY") {
        if letter.len() == 1 && letter.as_bytes()[0].is_ascii_alphabetic() {
            return Some(letter.to_string());
        }
    }
    if upper.len() == 1 && upper.as_bytes()[0].is_ascii_alphabetic() {
        return Some(upper);
    }

    if let Some(digit) = upper.strip_prefix("DIGIT") {
        if digit.len() == 1 && digit.as_bytes()[0].is_ascii_digit() {
            return Some(digit.to_string());
        }
    }
    if upper.len() == 1 && upper.as_bytes()[0].is_ascii_digit() {
        return Some(upper);
    }

    if let Some(rest) = upper.strip_prefix('F') {
        if let Ok(num) = rest.parse::<u8>() {
            if (1..=24).contains(&num) {
                return Some(format!("F{num}"));
            }
        }
    }

    if let Some(num) = upper
        .strip_prefix("NUMPAD")
        .or_else(|| upper.strip_prefix("NUM"))
    {
        if num.len() == 1 && num.as_bytes()[0].is_ascii_digit() {
            return Some(format!("Numpad{num}"));
        }
        return match num {
            "ADD" | "PLUS" => Some("NumpadAdd".to_string()),
            "SUBTRACT" => Some("NumpadSubtract".to_string()),
            "MULTIPLY" => Some("NumpadMultiply".to_string()),
            "DIVIDE" => Some("NumpadDivide".to_string()),
            "DECIMAL" => Some("NumpadDecimal".to_string()),
            "ENTER" => Some("NumpadEnter".to_string()),
            "EQUAL" => Some("NumpadEqual".to_string()),
            _ => None,
        };
    }

    match upper.as_str() {
        "ESC" | "ESCAPE" => Some("Esc".to_string()),
        "SPACE" => Some("Space".to_string()),
        "TAB" => Some("Tab".to_string()),
        "ENTER" | "RETURN" => Some("Enter".to_string()),
        "BACKSPACE" => Some("Backspace".to_string()),
        "DELETE" | "DEL" => Some("Delete".to_string()),
        "INSERT" | "INS" => Some("Insert".to_string()),
        "HOME" => Some("Home".to_string()),
        "END" => Some("End".to_string()),
        "PAGEUP" | "PGUP" => Some("PageUp".to_string()),
        "PAGEDOWN" | "PGDN" => Some("PageDown".to_string()),
        "PRINTSCREEN" => Some("PrintScreen".to_string()),
        "SCROLLLOCK" => Some("ScrollLock".to_string()),
        "PAUSE" | "PAUSEBREAK" => Some("Pause".to_string()),
        "CAPSLOCK" => Some("CapsLock".to_string()),
        "NUMLOCK" => Some("NumLock".to_string()),
        "ARROWUP" | "UP" => Some("Up".to_string()),
        "ARROWDOWN" | "DOWN" => Some("Down".to_string()),
        "ARROWLEFT" | "LEFT" => Some("Left".to_string()),
        "ARROWRIGHT" | "RIGHT" => Some("Right".to_string()),
        "BACKQUOTE" | "`" => Some("Backquote".to_string()),
        "MINUS" | "-" => Some("Minus".to_string()),
        "EQUAL" | "=" => Some("Equal".to_string()),
        "BRACKETLEFT" | "[" => Some("BracketLeft".to_string()),
        "BRACKETRIGHT" | "]" => Some("BracketRight".to_string()),
        "BACKSLASH" | "\\" => Some("Backslash".to_string()),
        "SEMICOLON" | ";" => Some("Semicolon".to_string()),
        "QUOTE" | "'" => Some("Quote".to_string()),
        "COMMA" | "," => Some("Comma".to_string()),
        "PERIOD" | "." => Some("Period".to_string()),
        "SLASH" | "/" => Some("Slash".to_string()),
        "AUDIOVOLUMEDOWN" | "VOLUMEDOWN" => Some("VolumeDown".to_string()),
        "AUDIOVOLUMEUP" | "VOLUMEUP" => Some("VolumeUp".to_string()),
        "AUDIOVOLUMEMUTE" | "VOLUMEMUTE" => Some("VolumeMute".to_string()),
        "MEDIAPLAY" => Some("MediaPlay".to_string()),
        "MEDIAPAUSE" => Some("MediaPause".to_string()),
        "MEDIAPLAYPAUSE" => Some("MediaPlayPause".to_string()),
        "MEDIASTOP" => Some("MediaStop".to_string()),
        "MEDIATRACKNEXT" => Some("MediaTrackNext".to_string()),
        "MEDIATRACKPREV" | "MEDIATRACKPREVIOUS" => Some("MediaTrackPrevious".to_string()),
        _ => None,
    }
}

/// Normalizes a shortcut string for consistent display and `tauri-plugin-global-shortcut` registration.
pub fn normalize_shortcut(raw: &str) -> Result<String, ShortcutCommandError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ShortcutCommandError::invalid_format(
            "Shortcut cannot be empty.",
            None,
        ));
    }

    let mut ctrl = false;
    let mut alt = false;
    let mut shift = false;
    let mut super_mod = false;
    let mut key_token: Option<String> = None;

    for part in trimmed.split('+') {
        let token = part.trim();
        if token.is_empty() {
            return Err(ShortcutCommandError::invalid_format(
                format!("Invalid shortcut format: \"{trimmed}\"."),
                Some(trimmed.to_string()),
            ));
        }

        let upper = token.to_ascii_uppercase();
        match upper.as_str() {
            "CTRL" | "CONTROL" | "CMDORCTRL" | "COMMANDORCONTROL" | "COMMANDORCTRL"
            | "CMDORCONTROL" => {
                if key_token.is_some() {
                    return Err(ShortcutCommandError::invalid_format(
                        format!("Modifiers must come before the key in \"{trimmed}\"."),
                        Some(trimmed.to_string()),
                    ));
                }
                ctrl = true;
            }
            "ALT" | "OPTION" => {
                if key_token.is_some() {
                    return Err(ShortcutCommandError::invalid_format(
                        format!("Modifiers must come before the key in \"{trimmed}\"."),
                        Some(trimmed.to_string()),
                    ));
                }
                alt = true;
            }
            "SHIFT" => {
                if key_token.is_some() {
                    return Err(ShortcutCommandError::invalid_format(
                        format!("Modifiers must come before the key in \"{trimmed}\"."),
                        Some(trimmed.to_string()),
                    ));
                }
                shift = true;
            }
            "SUPER" | "META" | "CMD" | "COMMAND" | "WIN" => {
                if key_token.is_some() {
                    return Err(ShortcutCommandError::invalid_format(
                        format!("Modifiers must come before the key in \"{trimmed}\"."),
                        Some(trimmed.to_string()),
                    ));
                }
                super_mod = true;
            }
            _ => {
                if key_token.is_some() {
                    return Err(ShortcutCommandError::invalid_format(
                        format!("Shortcut \"{trimmed}\" contains more than one main key."),
                        Some(trimmed.to_string()),
                    ));
                }
                let canonical = canonicalize_key_token(token).ok_or_else(|| {
                    ShortcutCommandError::invalid_format(
                        format!("Unsupported key \"{token}\" in shortcut \"{trimmed}\"."),
                        Some(trimmed.to_string()),
                    )
                })?;
                key_token = Some(canonical);
            }
        }
    }

    let key = key_token.ok_or_else(|| {
        ShortcutCommandError::invalid_format(
            format!("Shortcut \"{trimmed}\" must include a non-modifier key."),
            Some(trimmed.to_string()),
        )
    })?;

    let mut parts: Vec<String> = Vec::with_capacity(5);
    if ctrl {
        parts.push("Ctrl".to_string());
    }
    if alt {
        parts.push("Alt".to_string());
    }
    if shift {
        parts.push("Shift".to_string());
    }
    if super_mod {
        parts.push("Super".to_string());
    }
    parts.push(key);
    let normalized = parts.join("+");

    // Verify `global-hotkey` accepts the canonical form identically.
    normalized.parse::<Shortcut>().map_err(|err| {
        ShortcutCommandError::invalid_format(
            format!("Unsupported shortcut \"{normalized}\": {err}"),
            Some(normalized.clone()),
        )
    })?;

    Ok(normalized)
}

/// Canonical `tauri-plugin-global-shortcut` ID for semantic comparison (`Shift+Esc` == `Shift+Escape`).
pub fn shortcut_id(raw: &str) -> Option<u32> {
    if let Ok(norm) = normalize_shortcut(raw) {
        if let Ok(sc) = norm.parse::<Shortcut>() {
            return Some(sc.id());
        }
    }
    raw.trim().parse::<Shortcut>().ok().map(|sc| sc.id())
}

pub fn shortcuts_equal(a: &str, b: &str) -> bool {
    match (shortcut_id(a), shortcut_id(b)) {
        (Some(ia), Some(ib)) => ia == ib,
        _ => a.trim().eq_ignore_ascii_case(b.trim()),
    }
}

fn check_reserved_os_combo(normalized: &str) -> Result<(), ShortcutCommandError> {
    for (reserved, reason) in RESERVED_OS_COMBOS {
        if shortcuts_equal(normalized, reserved) {
            return Err(ShortcutCommandError {
                kind: ShortcutErrorKind::ReservedSystem,
                message: format!("\"{normalized}\" is reserved by the operating system ({reason})."),
                conflict_pad_id: None,
                conflict_pad_title: None,
                shortcut: Some(normalized.to_string()),
            });
        }
    }
    Ok(())
}

/// Validates and normalizes `toggle_hotkeys_shortcut`, enforcing no collision with `panic_shortcut`,
/// `Ctrl+K`, OS-reserved shortcuts, or any bound pad hotkey.
pub fn validate_toggle_hotkeys_shortcut(
    hotkey: Option<&str>,
    settings: &ShortcutSettings,
    profiles: &[BoardProfile],
) -> Result<Option<String>, ShortcutCommandError> {
    let Some(raw) = hotkey.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };

    let normalized = normalize_shortcut(raw)?;
    check_reserved_os_combo(&normalized)?;

    if shortcuts_equal(&normalized, &settings.panic_shortcut) {
        return Err(ShortcutCommandError {
            kind: ShortcutErrorKind::ReservedApp,
            message: format!(
                "\"{normalized}\" is reserved for Panic Stop All ({}).",
                settings.panic_shortcut
            ),
            conflict_pad_id: None,
            conflict_pad_title: None,
            shortcut: Some(normalized),
        });
    }

    if shortcuts_equal(&normalized, RESERVED_SEARCH_SHORTCUT) {
        return Err(ShortcutCommandError {
            kind: ShortcutErrorKind::ReservedApp,
            message: format!(
                "\"{normalized}\" is reserved for Quick Search ({RESERVED_SEARCH_SHORTCUT})."
            ),
            conflict_pad_id: None,
            conflict_pad_title: None,
            shortcut: Some(normalized),
        });
    }

    for profile in profiles {
        for board in &profile.boards {
            for pad in &board.pads {
                if let Some(ref pad_hk) = pad.hotkey {
                    if !pad_hk.trim().is_empty() && shortcuts_equal(&normalized, pad_hk) {
                        return Err(ShortcutCommandError {
                            kind: ShortcutErrorKind::ConflictPad,
                            message: format!(
                                "\"{normalized}\" is already assigned to pad \"{}\" ({}).",
                                pad.title, profile.name
                            ),
                            conflict_pad_id: Some(pad.id.clone()),
                            conflict_pad_title: Some(pad.title.clone()),
                            shortcut: Some(normalized),
                        });
                    }
                }
            }
        }
    }

    Ok(Some(normalized))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PadHotkeyPlan {
    pub normalized_hotkey: Option<String>,
    pub cleared_conflict_pad_ids: Vec<String>,
}

/// Validates a per-pad custom shortcut against reserved app/OS combos and other pads on the same profile.
pub fn validate_pad_hotkey(
    pad_id: &str,
    hotkey: Option<&str>,
    force_reassign: bool,
    settings: &ShortcutSettings,
    profiles: &[BoardProfile],
) -> Result<PadHotkeyPlan, ShortcutCommandError> {
    let owner_profile = profiles
        .iter()
        .find(|p| p.boards.iter().any(|b| b.pads.iter().any(|pad| pad.id == pad_id)))
        .ok_or_else(|| ShortcutCommandError::not_found(format!("Clip '{pad_id}' not found.")))?;

    let Some(raw) = hotkey.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(PadHotkeyPlan {
            normalized_hotkey: None,
            cleared_conflict_pad_ids: Vec::new(),
        });
    };

    let normalized = normalize_shortcut(raw)?;
    check_reserved_os_combo(&normalized)?;

    if shortcuts_equal(&normalized, &settings.panic_shortcut) {
        return Err(ShortcutCommandError {
            kind: ShortcutErrorKind::ReservedApp,
            message: format!(
                "\"{normalized}\" is reserved for Panic Stop All ({}).",
                settings.panic_shortcut
            ),
            conflict_pad_id: None,
            conflict_pad_title: None,
            shortcut: Some(normalized),
        });
    }

    if let Some(ref toggle_hk) = settings.toggle_hotkeys_shortcut {
        if !toggle_hk.trim().is_empty() && shortcuts_equal(&normalized, toggle_hk) {
            return Err(ShortcutCommandError {
                kind: ShortcutErrorKind::ReservedApp,
                message: format!(
                    "\"{normalized}\" is reserved for toggling Global Shortcuts ({toggle_hk})."
                ),
                conflict_pad_id: None,
                conflict_pad_title: None,
                shortcut: Some(normalized),
            });
        }
    }

    if shortcuts_equal(&normalized, RESERVED_SEARCH_SHORTCUT) {
        return Err(ShortcutCommandError {
            kind: ShortcutErrorKind::ReservedApp,
            message: format!(
                "\"{normalized}\" is reserved for Quick Search ({RESERVED_SEARCH_SHORTCUT})."
            ),
            conflict_pad_id: None,
            conflict_pad_title: None,
            shortcut: Some(normalized),
        });
    }

    let mut conflicting_ids = Vec::new();
    for board in &owner_profile.boards {
        for other in &board.pads {
            if other.id == pad_id {
                continue;
            }
            if let Some(ref existing_hk) = other.hotkey {
                if !existing_hk.trim().is_empty() && shortcuts_equal(&normalized, existing_hk) {
                    if !force_reassign {
                        return Err(ShortcutCommandError {
                            kind: ShortcutErrorKind::ConflictPad,
                            message: format!(
                                "\"{normalized}\" is already assigned to \"{}\".",
                                other.title
                            ),
                            conflict_pad_id: Some(other.id.clone()),
                            conflict_pad_title: Some(other.title.clone()),
                            shortcut: Some(normalized),
                        });
                    }
                    conflicting_ids.push(other.id.clone());
                }
            }
        }
    }

    Ok(PadHotkeyPlan {
        normalized_hotkey: Some(normalized),
        cleared_conflict_pad_ids: conflicting_ids,
    })
}

/// Computes the exact list of OS global shortcuts that should currently be registered.
///
/// - When `recording_mode == true`, suspends all global shortcuts (`vec![]`).
/// - When `global_shortcuts_enabled == false`, keeps `toggle_hotkeys_shortcut` and `panic_shortcut`
///   registered while dropping every per-pad hotkey so games/apps reclaim those keys.
/// - When `global_shortcuts_enabled == true`, registers toggle + panic + all bound pads on `active_profile`.
pub fn plan_shortcut_registrations(
    settings: &ShortcutSettings,
    recording_mode: bool,
    active_profile: Option<&BoardProfile>,
) -> Vec<PlannedShortcutRegistration> {
    if recording_mode {
        return Vec::new();
    }

    let mut plan: Vec<PlannedShortcutRegistration> = Vec::new();

    if let Some(ref toggle_hk) = settings.toggle_hotkeys_shortcut {
        let trimmed = toggle_hk.trim();
        if !trimmed.is_empty() {
            plan.push(PlannedShortcutRegistration {
                target: "toggle_hotkeys".to_string(),
                label: "Toggle Global Shortcuts".to_string(),
                shortcut_str: normalize_shortcut(trimmed).unwrap_or_else(|_| trimmed.to_string()),
                action: ShortcutAction::ToggleGlobalShortcuts,
            });
        }
    }

    let panic_trimmed = settings.panic_shortcut.trim();
    if !panic_trimmed.is_empty() {
        plan.push(PlannedShortcutRegistration {
            target: "panic".to_string(),
            label: "Panic Stop All".to_string(),
            shortcut_str: normalize_shortcut(panic_trimmed)
                .unwrap_or_else(|_| panic_trimmed.to_string()),
            action: ShortcutAction::PanicStopAll,
        });
    }

    if !settings.global_shortcuts_enabled {
        return plan;
    }

    if let Some(profile) = active_profile {
        for board in &profile.boards {
            for pad in &board.pads {
                let Some(ref hk) = pad.hotkey else {
                    continue;
                };
                let trimmed = hk.trim();
                if trimmed.is_empty() {
                    continue;
                }
                plan.push(PlannedShortcutRegistration {
                    target: format!("pad:{}", pad.id),
                    label: pad.title.clone(),
                    shortcut_str: normalize_shortcut(trimmed)
                        .unwrap_or_else(|_| trimmed.to_string()),
                    action: ShortcutAction::TriggerPad(pad.id.clone()),
                });
            }
        }
    }

    plan
}

pub fn format_tray_toggle_label(settings: &ShortcutSettings) -> String {
    let base = if settings.global_shortcuts_enabled {
        "Pause Global Shortcuts"
    } else {
        "Resume Global Shortcuts"
    };
    if let Some(ref hk) = settings.toggle_hotkeys_shortcut {
        let trimmed = hk.trim();
        if !trimmed.is_empty() {
            return format!("{base} ({trimmed})");
        }
    }
    base.to_string()
}

pub fn format_tray_tooltip(settings: &ShortcutSettings) -> String {
    if settings.global_shortcuts_enabled {
        if let Some(ref hk) = settings.toggle_hotkeys_shortcut {
            let trimmed = hk.trim();
            if !trimmed.is_empty() {
                return format!("KlipDeck Studio — Hotkeys ON ({trimmed})");
            }
        }
        "KlipDeck Studio — Hotkeys ON".to_string()
    } else {
        "KlipDeck Studio — Hotkeys PAUSED".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use klipdeck_core::protocol::{Board, PadBus, PadCategory, PlayMode, SoundPad};

    fn make_pad(id: &str, board_id: &str, title: &str, hotkey: Option<&str>) -> SoundPad {
        SoundPad {
            id: id.to_string(),
            board_id: board_id.to_string(),
            title: title.to_string(),
            file_path: format!("audio/{id}.wav"),
            mode: PlayMode::OneShot,
            bus: PadBus::Sfx,
            category: PadCategory::Reaction,
            choke_group: None,
            lufs_gain_db: 0.0,
            measured_lufs: -14.0,
            user_gain_db: 0.0,
            duration_ms: 1200,
            loop_start_ms: None,
            loop_end_ms: None,
            peak_waveform: vec![0.2, 0.8],
            hotkey: hotkey.map(str::to_string),
            tags: Vec::new(),
            sort_order: 0,
        }
    }

    fn make_profiles() -> Vec<BoardProfile> {
        vec![
            BoardProfile {
                id: "prof-a".to_string(),
                name: "Gaming".to_string(),
                description: "Main".to_string(),
                auto_ducking_enabled: true,
                ducking_attenuation_db: -10.0,
                ptt_enabled: false,
                ptt_key: None,
                window_match_pattern: None,
                boards: vec![
                    Board {
                        id: "board-1".to_string(),
                        profile_id: "prof-a".to_string(),
                        name: "SFX".to_string(),
                        sort_order: 0,
                        pads: vec![
                            make_pad("pad-1", "board-1", "Airhorn", Some("F8")),
                            make_pad("pad-2", "board-1", "Rimshot", None),
                        ],
                    },
                    Board {
                        id: "board-2".to_string(),
                        profile_id: "prof-a".to_string(),
                        name: "Hold Clips".to_string(),
                        sort_order: 1,
                        pads: vec![make_pad("pad-3", "board-2", "Hold Siren", Some("Ctrl+Alt+1"))],
                    },
                ],
            },
            BoardProfile {
                id: "prof-b".to_string(),
                name: "Stream".to_string(),
                description: "Second".to_string(),
                auto_ducking_enabled: true,
                ducking_attenuation_db: -10.0,
                ptt_enabled: false,
                ptt_key: None,
                window_match_pattern: None,
                boards: vec![Board {
                    id: "board-b1".to_string(),
                    profile_id: "prof-b".to_string(),
                    name: "Intro".to_string(),
                    sort_order: 0,
                    pads: vec![make_pad("pad-b1", "board-b1", "Stream Intro", Some("F8"))],
                }],
            },
        ]
    }

    #[test]
    fn toggle_key_and_panic_stay_active_while_pad_hotkeys_unregister_on_off() {
        let profiles = make_profiles();
        let active_profile = &profiles[0];

        // 1. Enabled -> registers Toggle, Panic, and ALL active-profile pad hotkeys (across boards).
        let enabled_settings = ShortcutSettings::default();
        let on_plan = plan_shortcut_registrations(&enabled_settings, false, Some(active_profile));
        assert!(on_plan
            .iter()
            .any(|r| r.action == ShortcutAction::ToggleGlobalShortcuts && r.shortcut_str == "Ctrl+Shift+H"));
        assert!(on_plan
            .iter()
            .any(|r| r.action == ShortcutAction::PanicStopAll && r.shortcut_str == "Shift+Esc"));
        assert!(on_plan
            .iter()
            .any(|r| r.action == ShortcutAction::TriggerPad("pad-1".to_string()) && r.shortcut_str == "F8"));
        assert!(on_plan
            .iter()
            .any(|r| r.action == ShortcutAction::TriggerPad("pad-3".to_string()) && r.shortcut_str == "Ctrl+Alt+1"));

        // 2. Disabled -> unregisters EVERY per-pad hotkey while keeping toggle + panic registered.
        let paused_settings = ShortcutSettings {
            global_shortcuts_enabled: false,
            ..ShortcutSettings::default()
        };
        let off_plan = plan_shortcut_registrations(&paused_settings, false, Some(active_profile));
        assert_eq!(off_plan.len(), 2);
        assert!(off_plan
            .iter()
            .any(|r| r.action == ShortcutAction::ToggleGlobalShortcuts));
        assert!(off_plan
            .iter()
            .any(|r| r.action == ShortcutAction::PanicStopAll));
        assert!(
            !off_plan
                .iter()
                .any(|r| matches!(r.action, ShortcutAction::TriggerPad(_))),
            "pad hotkeys must unregister when global shortcuts are paused"
        );

        // 3. Recording mode -> suspends ALL global shortcuts so key recording never misfires.
        let rec_plan = plan_shortcut_registrations(&enabled_settings, true, Some(active_profile));
        assert!(
            rec_plan.is_empty(),
            "all global shortcuts must suspend during key recording"
        );
    }

    #[test]
    fn conflict_detection_catches_other_pads_and_reserved_system_or_toggle_shortcuts() {
        let profiles = make_profiles();
        let settings = ShortcutSettings::default();

        // Pad vs Pad conflict on the same profile returns ConflictPad + owner title.
        let err = validate_pad_hotkey("pad-2", Some("f8"), false, &settings, &profiles)
            .expect_err("expected conflict with pad-1");
        assert_eq!(err.kind, ShortcutErrorKind::ConflictPad);
        assert_eq!(err.conflict_pad_id.as_deref(), Some("pad-1"));
        assert_eq!(err.conflict_pad_title.as_deref(), Some("Airhorn"));

        // Reassign with force_reassign=true clears pad-1 conflict cleanly.
        let plan = validate_pad_hotkey("pad-2", Some("F8"), true, &settings, &profiles)
            .expect("force reassign succeeds");
        assert_eq!(plan.normalized_hotkey.as_deref(), Some("F8"));
        assert_eq!(plan.cleared_conflict_pad_ids, vec!["pad-1".to_string()]);

        // Reserved app shortcuts blocked on pad assignment.
        let toggle_err = validate_pad_hotkey(
            "pad-2",
            Some("control+shift+h"),
            false,
            &settings,
            &profiles,
        )
        .expect_err("toggle shortcut must be reserved");
        assert_eq!(toggle_err.kind, ShortcutErrorKind::ReservedApp);

        let panic_err =
            validate_pad_hotkey("pad-2", Some("Shift+Escape"), false, &settings, &profiles)
                .expect_err("panic shortcut must be reserved");
        assert_eq!(panic_err.kind, ShortcutErrorKind::ReservedApp);

        let search_err = validate_pad_hotkey("pad-2", Some("Ctrl+K"), false, &settings, &profiles)
            .expect_err("Ctrl+K quick search must be reserved");
        assert_eq!(search_err.kind, ShortcutErrorKind::ReservedApp);

        // Reserved OS shortcuts blocked.
        let os_err = validate_pad_hotkey("pad-2", Some("Alt+F4"), false, &settings, &profiles)
            .expect_err("Alt+F4 OS combo must be blocked");
        assert_eq!(os_err.kind, ShortcutErrorKind::ReservedSystem);

        // Toggle shortcut cannot collide with bound pad hotkey, panic_shortcut, or Ctrl+K.
        let toggle_pad_conflict =
            validate_toggle_hotkeys_shortcut(Some("Ctrl+Alt+1"), &settings, &profiles)
                .expect_err("toggle shortcut must reject existing pad hotkey");
        assert_eq!(toggle_pad_conflict.kind, ShortcutErrorKind::ConflictPad);
        assert_eq!(
            toggle_pad_conflict.conflict_pad_title.as_deref(),
            Some("Hold Siren")
        );

        let toggle_search_conflict =
            validate_toggle_hotkeys_shortcut(Some("Ctrl+K"), &settings, &profiles)
                .expect_err("toggle shortcut must reject Ctrl+K");
        assert_eq!(toggle_search_conflict.kind, ShortcutErrorKind::ReservedApp);
    }

    #[test]
    fn sqlite_persists_shortcut_settings_and_pad_hotkeys() {
        let db = Database::open_in_memory().expect("open memory db");

        // Fresh DB yields defaults.
        let initial = load_shortcut_settings(&db);
        assert_eq!(initial, ShortcutSettings::default());

        // Persist custom values including explicit None toggle shortcut.
        persist_global_shortcuts_enabled(&db, false).expect("persist enabled");
        persist_hotkey_toggle_chime_enabled(&db, false).expect("persist chime");
        persist_toggle_hotkeys_shortcut(&db, &Some("Ctrl+Alt+M".to_string()))
            .expect("persist custom toggle");
        persist_panic_shortcut(&db, "Shift+Esc").expect("persist panic");

        let custom = load_shortcut_settings(&db);
        assert!(!custom.global_shortcuts_enabled);
        assert!(!custom.hotkey_toggle_chime_enabled);
        assert_eq!(
            custom.toggle_hotkeys_shortcut.as_deref(),
            Some("Ctrl+Alt+M")
        );
        assert_eq!(custom.panic_shortcut, "Shift+Esc");

        // Explicitly clearing toggle shortcut stays None instead of reverting to default.
        persist_toggle_hotkeys_shortcut(&db, &None).expect("clear toggle");
        let cleared = load_shortcut_settings(&db);
        assert_eq!(cleared.toggle_hotkeys_shortcut, None);
    }
}
