//! Opt-in per-profile Auto Push-to-Talk (PTT) engine and 1 Hz foreground-window
//! Auto-Profile matcher for KlipDeck.
//!
//! Safety invariants:
//! - Auto-PTT defaults **OFF** globally (`PttConfig::default().enabled == false`)
//!   and uses explicit per-profile opt-in (`enabled_profile_ids`).
//! - Uses ONLY standard OS input APIs (Win32 `SendInput` via zero-dependency
//!   `extern "system"` FFI on Windows; safe `xdotool` / no-op fallback on Linux)
//!   — NEVER DLL injection, memory patching, or game process hooking.
//! - Exposes an explicit anti-cheat advisory covering Riot Vanguard, Faceit,
//!   EAC, and BattlEye.

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter};
use tracing::debug;

/// Default release tail (in milliseconds) to keep the PTT key held after the
/// last active SFX voice finishes so clipped tails are not cut off by voice chat.
pub const DEFAULT_PTT_RELEASE_TAIL_MS: u64 = 100;

/// Polling cadence (1 Hz) for foreground-window auto-profile matching.
pub const AUTO_PROFILE_POLL_INTERVAL: Duration = Duration::from_secs(1);

/// Tauri event name emitted when the 1 Hz foreground-window matcher triggers a switch.
pub const EVENT_AUTO_PROFILE_SWITCH: &str = "klipdeck://auto-profile-switch";

/// Explicit anti-cheat and OS input boundary warning shown before enabling Auto-PTT.
pub const ANTI_CHEAT_ADVISORY: &str = "Opt-in Auto Push-to-Talk uses standard OS input APIs (Win32 SendInput on Windows; xdotool on Linux X11) and never hooks game processes or injects DLLs. Strict kernel anti-cheat systems including Riot Vanguard, Faceit, EAC, and BattlEye may block or flag synthetic OS key events, and Windows UIPI blocks synthetic input in elevated games. Keep Auto-PTT disabled for protected titles and use the QR Phone PWA or hardware triggers instead.";

/// Shared opt-in Auto Push-to-Talk configuration contract.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PttConfig {
    /// Global master toggle — MUST default to `false`.
    pub enabled: bool,
    /// Per-profile opt-in list (keeps `protocol.rs` / `protocol.ts` locked).
    pub enabled_profile_ids: Vec<String>,
    /// Key or mouse side button identifier (e.g. `"V"`, `"F13"`, `"Mouse4"`).
    pub ptt_key: Option<String>,
    /// Hold tail after the last SFX voice ends before releasing the PTT key.
    pub release_tail_ms: u64,
    /// Explicit anti-cheat warning surfaced to the user in desktop settings.
    pub anti_cheat_advisory: String,
    /// Whether the user has explicitly acknowledged the anti-cheat advisory.
    pub acknowledged_advisory: bool,
}

impl Default for PttConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            enabled_profile_ids: Vec::new(),
            ptt_key: None,
            release_tail_ms: DEFAULT_PTT_RELEASE_TAIL_MS,
            anti_cheat_advisory: ANTI_CHEAT_ADVISORY.to_string(),
            acknowledged_advisory: false,
        }
    }
}

impl PttConfig {
    /// Returns `true` only when Auto-PTT is globally enabled AND `profile_id`
    /// is explicitly opted in via `enabled_profile_ids`.
    pub fn is_enabled_for_profile(&self, profile_id: &str) -> bool {
        self.enabled && self.enabled_profile_ids.iter().any(|id| id == profile_id)
    }

    fn normalized_ptt_key(&self) -> Option<String> {
        self.ptt_key
            .as_deref()
            .map(str::trim)
            .filter(|key| !key.is_empty())
            .map(str::to_string)
    }
}

/// Rule mapping a foreground application window title pattern to a KlipDeck profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoProfileRule {
    pub id: String,
    pub app_name: String,
    /// Case-insensitive substring pattern (supports `|`-delimited aliases).
    pub window_title_pattern: String,
    pub target_profile_id: String,
    pub enabled: bool,
}

/// Payload emitted over Tauri event `"klipdeck://auto-profile-switch"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoProfileSwitchEvent {
    pub matched_rule_id: String,
    pub app_name: String,
    pub window_title: String,
    pub target_profile_id: String,
}

/// Emits an [`AutoProfileSwitchEvent`] on the `"klipdeck://auto-profile-switch"` channel.
pub fn emit_auto_profile_switch(
    app: &AppHandle,
    event: &AutoProfileSwitchEvent,
) -> Result<(), String> {
    app.emit(EVENT_AUTO_PROFILE_SWITCH, event)
        .map_err(|err| format!("failed to emit {EVENT_AUTO_PROFILE_SWITCH}: {err}"))
}

/// Key press/release action emitted by [`PttStateMachine`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PttKeyAction {
    Press(String),
    Release(String),
}

/// Pure, deterministic Auto Push-to-Talk state machine.
///
/// Tracks active SFX voice count, per-profile opt-in gating, key-swap safety,
/// and the `release_tail_ms` (default 100 ms) release tail without performing I/O.
#[derive(Debug, Clone)]
pub struct PttStateMachine {
    config: PttConfig,
    active_profile_id: Option<String>,
    active_sfx_voices: usize,
    held_key: Option<String>,
    release_deadline: Option<Instant>,
}

impl Default for PttStateMachine {
    fn default() -> Self {
        Self::new(PttConfig::default())
    }
}

impl PttStateMachine {
    pub fn new(config: PttConfig) -> Self {
        Self {
            config,
            active_profile_id: None,
            active_sfx_voices: 0,
            held_key: None,
            release_deadline: None,
        }
    }

    pub fn config(&self) -> &PttConfig {
        &self.config
    }

    pub fn active_profile_id(&self) -> Option<&str> {
        self.active_profile_id.as_deref()
    }

    pub fn active_sfx_voices(&self) -> usize {
        self.active_sfx_voices
    }

    pub fn is_key_held(&self) -> bool {
        self.held_key.is_some()
    }

    pub fn held_key(&self) -> Option<&str> {
        self.held_key.as_deref()
    }

    pub fn release_deadline(&self) -> Option<Instant> {
        self.release_deadline
    }

    /// Checks whether Auto-PTT is globally enabled and opted in for `profile_id`.
    pub fn is_enabled_for_profile(&self, profile_id: &str) -> bool {
        self.config.is_enabled_for_profile(profile_id)
    }

    fn is_active_for_current_profile(&self) -> bool {
        self.active_profile_id
            .as_deref()
            .is_some_and(|profile_id| self.is_enabled_for_profile(profile_id))
    }

    /// Updates the PTT configuration and returns any immediate key actions needed
    /// to avoid leaving an old key stuck down.
    pub fn set_config(&mut self, config: PttConfig, now: Instant) -> Vec<PttKeyAction> {
        self.config = config;
        self.reconcile(now)
    }

    /// Updates the active KlipDeck profile and reconciles any held PTT key.
    pub fn set_active_profile(
        &mut self,
        profile_id: Option<String>,
        now: Instant,
    ) -> Vec<PttKeyAction> {
        self.active_profile_id = profile_id;
        self.reconcile(now)
    }

    /// Records a newly started SFX voice and returns a key press action if needed.
    pub fn on_voice_started(&mut self, now: Instant) -> Option<PttKeyAction> {
        self.set_active_sfx_voices(self.active_sfx_voices.saturating_add(1), now)
    }

    /// Records a stopped/finished SFX voice, arming the 100 ms release tail when
    /// active voices drop to zero.
    pub fn on_voice_stopped(&mut self, now: Instant) -> Option<PttKeyAction> {
        self.set_active_sfx_voices(self.active_sfx_voices.saturating_sub(1), now)
    }

    /// Synchronizes the exact active SFX voice count from the mixer/playback state.
    pub fn set_active_sfx_voices(&mut self, count: usize, now: Instant) -> Option<PttKeyAction> {
        self.active_sfx_voices = count;
        self.reconcile(now).into_iter().next()
    }

    /// Returns `true` when the PTT key is held, zero SFX voices remain active,
    /// and the configured `release_tail_ms` has elapsed at `now`.
    pub fn should_release_at(&self, now: Instant) -> bool {
        self.held_key.is_some()
            && self.active_sfx_voices == 0
            && self
                .release_deadline
                .is_some_and(|deadline| now >= deadline)
    }

    /// Releases the held PTT key if [`Self::should_release_at`] is `true` at `now`.
    pub fn poll_release(&mut self, now: Instant) -> Option<PttKeyAction> {
        if !self.should_release_at(now) {
            return None;
        }
        self.release_deadline = None;
        self.held_key.take().map(PttKeyAction::Release)
    }

    /// Immediately releases any held PTT key (e.g. on PanicStopAll or shutdown).
    pub fn force_release(&mut self) -> Option<PttKeyAction> {
        self.release_deadline = None;
        self.held_key.take().map(PttKeyAction::Release)
    }

    fn reconcile(&mut self, now: Instant) -> Vec<PttKeyAction> {
        let mut actions = Vec::new();
        let active_key = if self.is_active_for_current_profile() {
            self.config.normalized_ptt_key()
        } else {
            None
        };

        let desired_key = if self.active_sfx_voices > 0 {
            active_key.clone()
        } else {
            None
        };

        match (self.held_key.clone(), desired_key) {
            (Some(held), Some(desired)) => {
                self.release_deadline = None;
                if held != desired {
                    self.held_key = Some(desired.clone());
                    actions.push(PttKeyAction::Release(held));
                    actions.push(PttKeyAction::Press(desired));
                }
            }
            (None, Some(desired)) => {
                self.release_deadline = None;
                self.held_key = Some(desired.clone());
                actions.push(PttKeyAction::Press(desired));
            }
            (Some(held), None) => {
                // Keep the key held through the release tail only while PTT remains
                // validly enabled for the active profile and bound to the same key.
                if self.active_sfx_voices == 0 && active_key.as_deref() == Some(held.as_str()) {
                    if self.release_deadline.is_none() {
                        self.release_deadline =
                            Some(now + Duration::from_millis(self.config.release_tail_ms));
                    }
                } else {
                    self.release_deadline = None;
                    self.held_key = None;
                    actions.push(PttKeyAction::Release(held));
                }
            }
            (None, None) => {
                self.release_deadline = None;
            }
        }

        actions
    }
}

/// Abstraction over OS-level synthetic key injection for testability and platform safety.
pub trait PttInputDriver: Send + Sync {
    fn press_key(&self, key: &str) -> Result<(), String>;
    fn release_key(&self, key: &str) -> Result<(), String>;
}

/// Standard OS input driver:
/// - Windows: zero-dependency `SendInput` Win32 FFI (`user32.dll`)
/// - Linux: `xdotool` when an X11 display is present, with a clean no-op fallback
///   when headless or on Wayland without synthetic X11 input
#[derive(Debug, Default, Clone, Copy)]
pub struct OsPttInputDriver;

impl PttInputDriver for OsPttInputDriver {
    fn press_key(&self, key: &str) -> Result<(), String> {
        os_send_ptt_key(key, true)
    }

    fn release_key(&self, key: &str) -> Result<(), String> {
        os_send_ptt_key(key, false)
    }
}

/// Stateful Auto Push-to-Talk engine pairing [`PttStateMachine`] with a [`PttInputDriver`].
pub struct PttEngine {
    state: PttStateMachine,
    driver: Arc<dyn PttInputDriver>,
}

impl Default for PttEngine {
    fn default() -> Self {
        Self::new(PttConfig::default())
    }
}

impl PttEngine {
    pub fn new(config: PttConfig) -> Self {
        Self::with_driver(config, Arc::new(OsPttInputDriver))
    }

    pub fn with_driver(config: PttConfig, driver: Arc<dyn PttInputDriver>) -> Self {
        Self {
            state: PttStateMachine::new(config),
            driver,
        }
    }

    pub fn config(&self) -> &PttConfig {
        self.state.config()
    }

    pub fn active_profile_id(&self) -> Option<&str> {
        self.state.active_profile_id()
    }

    pub fn active_sfx_voices(&self) -> usize {
        self.state.active_sfx_voices()
    }

    pub fn is_key_held(&self) -> bool {
        self.state.is_key_held()
    }

    pub fn release_deadline(&self) -> Option<Instant> {
        self.state.release_deadline()
    }

    pub fn is_enabled_for_profile(&self, profile_id: &str) -> bool {
        self.state.is_enabled_for_profile(profile_id)
    }

    pub fn should_release_at(&self, now: Instant) -> bool {
        self.state.should_release_at(now)
    }

    pub fn set_config(&mut self, config: PttConfig, now: Instant) {
        let actions = self.state.set_config(config, now);
        self.dispatch_actions(actions);
    }

    pub fn set_active_profile(&mut self, profile_id: Option<String>, now: Instant) {
        let actions = self.state.set_active_profile(profile_id, now);
        self.dispatch_actions(actions);
    }

    pub fn on_voice_started(&mut self, now: Instant) {
        if let Some(action) = self.state.on_voice_started(now) {
            self.dispatch_action(action);
        }
    }

    pub fn on_voice_stopped(&mut self, now: Instant) {
        if let Some(action) = self.state.on_voice_stopped(now) {
            self.dispatch_action(action);
        }
    }

    pub fn set_active_sfx_voices(&mut self, count: usize, now: Instant) {
        if let Some(action) = self.state.set_active_sfx_voices(count, now) {
            self.dispatch_action(action);
        }
    }

    pub fn poll_release(&mut self, now: Instant) -> bool {
        if let Some(action) = self.state.poll_release(now) {
            self.dispatch_action(action);
            return true;
        }
        false
    }

    pub fn force_release(&mut self) -> bool {
        if let Some(action) = self.state.force_release() {
            self.dispatch_action(action);
            return true;
        }
        false
    }

    fn dispatch_actions(&self, actions: Vec<PttKeyAction>) {
        for action in actions {
            self.dispatch_action(action);
        }
    }

    fn dispatch_action(&self, action: PttKeyAction) {
        let result = match &action {
            PttKeyAction::Press(key) => self.driver.press_key(key),
            PttKeyAction::Release(key) => self.driver.release_key(key),
        };
        if let Err(err) = result {
            debug!("Auto-PTT input action {action:?} skipped/failed: {err}");
        }
    }
}

impl Drop for PttEngine {
    fn drop(&mut self) {
        let _ = self.force_release();
    }
}

/// Default foreground-window Auto-Profile rule presets (shipped disabled until user creates/maps targets).
pub fn default_auto_profile_rules() -> Vec<AutoProfileRule> {
    vec![
        AutoProfileRule {
            id: "rule-discord".to_string(),
            app_name: "Discord".to_string(),
            window_title_pattern: "discord".to_string(),
            target_profile_id: "profile-discord".to_string(),
            enabled: false,
        },
        AutoProfileRule {
            id: "rule-valorant".to_string(),
            app_name: "Valorant".to_string(),
            window_title_pattern: "valorant".to_string(),
            target_profile_id: "profile-valorant".to_string(),
            enabled: false,
        },
        AutoProfileRule {
            id: "rule-cs2".to_string(),
            app_name: "CS2".to_string(),
            window_title_pattern: "counter-strike 2|cs2".to_string(),
            target_profile_id: "profile-cs2".to_string(),
            enabled: false,
        },
        AutoProfileRule {
            id: "rule-obs".to_string(),
            app_name: "OBS".to_string(),
            window_title_pattern: "obs".to_string(),
            target_profile_id: "profile-obs".to_string(),
            enabled: false,
        },
        AutoProfileRule {
            id: "rule-foundry-vtt".to_string(),
            app_name: "Foundry VTT".to_string(),
            window_title_pattern: "foundry vtt|foundry virtual tabletop".to_string(),
            target_profile_id: "profile-foundry-vtt".to_string(),
            enabled: false,
        },
        AutoProfileRule {
            id: "rule-zoom".to_string(),
            app_name: "Zoom".to_string(),
            window_title_pattern: "zoom".to_string(),
            target_profile_id: "profile-zoom".to_string(),
            enabled: false,
        },
    ]
}

/// Pure foreground-window matcher evaluating `rules` in order using case-insensitive
/// substring matching (with optional `|`-separated aliases) and skipping disabled rules.
pub fn match_foreground_window(
    window_title: &str,
    rules: &[AutoProfileRule],
) -> Option<AutoProfileSwitchEvent> {
    if window_title.trim().is_empty() {
        return None;
    }

    let normalized_title = window_title.to_lowercase();
    for rule in rules {
        if !rule.enabled {
            continue;
        }
        let pattern = rule.window_title_pattern.trim();
        if pattern.is_empty() {
            continue;
        }

        let matched = pattern
            .split('|')
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .any(|part| normalized_title.contains(&part.to_lowercase()));

        if matched {
            return Some(AutoProfileSwitchEvent {
                matched_rule_id: rule.id.clone(),
                app_name: rule.app_name.clone(),
                window_title: window_title.to_string(),
                target_profile_id: rule.target_profile_id.clone(),
            });
        }
    }

    None
}

/// Lightweight 1 Hz foreground-window matcher with debouncing so identical
/// consecutive window titles (or repeated matches to the same target profile)
/// do not spam [`AutoProfileSwitchEvent`] notifications.
#[derive(Debug, Clone)]
pub struct AutoProfileMatcher {
    rules: Vec<AutoProfileRule>,
    last_window_title: Option<String>,
    last_target_profile_id: Option<String>,
}

impl Default for AutoProfileMatcher {
    fn default() -> Self {
        Self::new(default_auto_profile_rules())
    }
}

impl AutoProfileMatcher {
    pub fn new(rules: Vec<AutoProfileRule>) -> Self {
        Self {
            rules,
            last_window_title: None,
            last_target_profile_id: None,
        }
    }

    pub fn rules(&self) -> &[AutoProfileRule] {
        &self.rules
    }

    pub fn set_rules(&mut self, rules: Vec<AutoProfileRule>) {
        self.rules = rules;
        self.reset_debounce();
    }

    pub fn reset_debounce(&mut self) {
        self.last_window_title = None;
        self.last_target_profile_id = None;
    }

    /// Evaluates a polled foreground window title, suppressing duplicate events
    /// for identical consecutive titles or unchanged matched target profiles.
    pub fn evaluate_window_title(
        &mut self,
        window_title: Option<&str>,
    ) -> Option<AutoProfileSwitchEvent> {
        let trimmed = window_title.map(str::trim).filter(|title| !title.is_empty())?;

        if self.last_window_title.as_deref() == Some(trimmed) {
            return None;
        }
        self.last_window_title = Some(trimmed.to_string());

        let matched = match_foreground_window(trimmed, &self.rules)?;
        if self.last_target_profile_id.as_deref() == Some(matched.target_profile_id.as_str()) {
            return None;
        }

        self.last_target_profile_id = Some(matched.target_profile_id.clone());
        Some(matched)
    }

    /// Polls the OS foreground window title once and returns a debounced switch event.
    pub fn poll_once(&mut self) -> Option<AutoProfileSwitchEvent> {
        let title = poll_active_window_title();
        self.evaluate_window_title(title.as_deref())
    }
}

/// Polls the currently focused OS foreground window title.
///
/// - Windows: zero-dependency Win32 FFI (`GetForegroundWindow` / `GetWindowTextW`).
/// - Linux: safe `xdotool` / `xprop` fallback that returns `None` cleanly in
///   headless or Wayland-isolated environments without ever panicking.
pub fn poll_active_window_title() -> Option<String> {
    os_poll_active_window_title()
}

#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ParsedPttKey {
    Keyboard {
        vk: u16,
        extended: bool,
        x11_name: &'static str,
    },
    MouseX {
        x_button: u32,
        x11_button: &'static str,
    },
}

const fn ascii_letter_x11(upper: u8) -> &'static str {
    match upper {
        b'A' => "a",
        b'B' => "b",
        b'C' => "c",
        b'D' => "d",
        b'E' => "e",
        b'F' => "f",
        b'G' => "g",
        b'H' => "h",
        b'I' => "i",
        b'J' => "j",
        b'K' => "k",
        b'L' => "l",
        b'M' => "m",
        b'N' => "n",
        b'O' => "o",
        b'P' => "p",
        b'Q' => "q",
        b'R' => "r",
        b'S' => "s",
        b'T' => "t",
        b'U' => "u",
        b'V' => "v",
        b'W' => "w",
        b'X' => "x",
        b'Y' => "y",
        b'Z' => "z",
        _ => "v",
    }
}

const fn ascii_digit_x11(digit: u8) -> &'static str {
    match digit {
        b'0' => "0",
        b'1' => "1",
        b'2' => "2",
        b'3' => "3",
        b'4' => "4",
        b'5' => "5",
        b'6' => "6",
        b'7' => "7",
        b'8' => "8",
        b'9' => "9",
        _ => "0",
    }
}

fn parse_ptt_key(raw: &str) -> Option<ParsedPttKey> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    if trimmed.len() == 1 {
        let byte = trimmed.as_bytes()[0];
        if byte.is_ascii_alphabetic() {
            let upper = byte.to_ascii_uppercase();
            return Some(ParsedPttKey::Keyboard {
                vk: upper as u16,
                extended: false,
                x11_name: ascii_letter_x11(upper),
            });
        }
        if byte.is_ascii_digit() {
            return Some(ParsedPttKey::Keyboard {
                vk: byte as u16,
                extended: false,
                x11_name: ascii_digit_x11(byte),
            });
        }
    }

    let lower = trimmed.to_ascii_lowercase();
    let fn_keys: [(&str, u16, &'static str); 24] = [
        ("f1", 0x70, "F1"),
        ("f2", 0x71, "F2"),
        ("f3", 0x72, "F3"),
        ("f4", 0x73, "F4"),
        ("f5", 0x74, "F5"),
        ("f6", 0x75, "F6"),
        ("f7", 0x76, "F7"),
        ("f8", 0x77, "F8"),
        ("f9", 0x78, "F9"),
        ("f10", 0x79, "F10"),
        ("f11", 0x7A, "F11"),
        ("f12", 0x7B, "F12"),
        ("f13", 0x7C, "F13"),
        ("f14", 0x7D, "F14"),
        ("f15", 0x7E, "F15"),
        ("f16", 0x7F, "F16"),
        ("f17", 0x80, "F17"),
        ("f18", 0x81, "F18"),
        ("f19", 0x82, "F19"),
        ("f20", 0x83, "F20"),
        ("f21", 0x84, "F21"),
        ("f22", 0x85, "F22"),
        ("f23", 0x86, "F23"),
        ("f24", 0x87, "F24"),
    ];
    for (name, vk, x11_name) in fn_keys {
        if lower == name {
            return Some(ParsedPttKey::Keyboard {
                vk,
                extended: false,
                x11_name,
            });
        }
    }

    match lower.as_str() {
        "mouse4" | "xbutton1" => Some(ParsedPttKey::MouseX {
            x_button: 1,
            x11_button: "8",
        }),
        "mouse5" | "xbutton2" => Some(ParsedPttKey::MouseX {
            x_button: 2,
            x11_button: "9",
        }),
        "space" => Some(ParsedPttKey::Keyboard {
            vk: 0x20,
            extended: false,
            x11_name: "space",
        }),
        "tab" => Some(ParsedPttKey::Keyboard {
            vk: 0x09,
            extended: false,
            x11_name: "Tab",
        }),
        "capslock" | "caps_lock" => Some(ParsedPttKey::Keyboard {
            vk: 0x14,
            extended: false,
            x11_name: "Caps_Lock",
        }),
        "shift" | "lshift" | "leftshift" | "shift_l" => Some(ParsedPttKey::Keyboard {
            vk: 0xA0,
            extended: false,
            x11_name: "Shift_L",
        }),
        "rshift" | "rightshift" | "shift_r" => Some(ParsedPttKey::Keyboard {
            vk: 0xA1,
            extended: false,
            x11_name: "Shift_R",
        }),
        "ctrl" | "control" | "lctrl" | "leftctrl" | "control_l" => Some(ParsedPttKey::Keyboard {
            vk: 0xA2,
            extended: false,
            x11_name: "Control_L",
        }),
        "rctrl" | "rightctrl" | "control_r" => Some(ParsedPttKey::Keyboard {
            vk: 0xA3,
            extended: true,
            x11_name: "Control_R",
        }),
        "alt" | "lalt" | "leftalt" | "alt_l" => Some(ParsedPttKey::Keyboard {
            vk: 0xA4,
            extended: false,
            x11_name: "Alt_L",
        }),
        "ralt" | "rightalt" | "alt_r" => Some(ParsedPttKey::Keyboard {
            vk: 0xA5,
            extended: true,
            x11_name: "Alt_R",
        }),
        "insert" => Some(ParsedPttKey::Keyboard {
            vk: 0x2D,
            extended: true,
            x11_name: "Insert",
        }),
        "home" => Some(ParsedPttKey::Keyboard {
            vk: 0x24,
            extended: true,
            x11_name: "Home",
        }),
        "end" => Some(ParsedPttKey::Keyboard {
            vk: 0x23,
            extended: true,
            x11_name: "End",
        }),
        "pageup" | "prior" => Some(ParsedPttKey::Keyboard {
            vk: 0x21,
            extended: true,
            x11_name: "Prior",
        }),
        "pagedown" | "next" => Some(ParsedPttKey::Keyboard {
            vk: 0x22,
            extended: true,
            x11_name: "Next",
        }),
        "pause" => Some(ParsedPttKey::Keyboard {
            vk: 0x13,
            extended: false,
            x11_name: "Pause",
        }),
        "scrolllock" | "scroll_lock" => Some(ParsedPttKey::Keyboard {
            vk: 0x91,
            extended: false,
            x11_name: "Scroll_Lock",
        }),
        "backquote" | "grave" | "`" | "~" => Some(ParsedPttKey::Keyboard {
            vk: 0xC0,
            extended: false,
            x11_name: "grave",
        }),
        "numpad0" => Some(ParsedPttKey::Keyboard {
            vk: 0x60,
            extended: false,
            x11_name: "KP_0",
        }),
        "numpad1" => Some(ParsedPttKey::Keyboard {
            vk: 0x61,
            extended: false,
            x11_name: "KP_1",
        }),
        "numpad2" => Some(ParsedPttKey::Keyboard {
            vk: 0x62,
            extended: false,
            x11_name: "KP_2",
        }),
        "numpad3" => Some(ParsedPttKey::Keyboard {
            vk: 0x63,
            extended: false,
            x11_name: "KP_3",
        }),
        "numpad4" => Some(ParsedPttKey::Keyboard {
            vk: 0x64,
            extended: false,
            x11_name: "KP_4",
        }),
        "numpad5" => Some(ParsedPttKey::Keyboard {
            vk: 0x65,
            extended: false,
            x11_name: "KP_5",
        }),
        "numpad6" => Some(ParsedPttKey::Keyboard {
            vk: 0x66,
            extended: false,
            x11_name: "KP_6",
        }),
        "numpad7" => Some(ParsedPttKey::Keyboard {
            vk: 0x67,
            extended: false,
            x11_name: "KP_7",
        }),
        "numpad8" => Some(ParsedPttKey::Keyboard {
            vk: 0x68,
            extended: false,
            x11_name: "KP_8",
        }),
        "numpad9" => Some(ParsedPttKey::Keyboard {
            vk: 0x69,
            extended: false,
            x11_name: "KP_9",
        }),
        "numpadmultiply" | "numpad*" => Some(ParsedPttKey::Keyboard {
            vk: 0x6A,
            extended: false,
            x11_name: "KP_Multiply",
        }),
        "numpadadd" | "numpad+" => Some(ParsedPttKey::Keyboard {
            vk: 0x6B,
            extended: false,
            x11_name: "KP_Add",
        }),
        "numpadsubtract" | "numpad-" => Some(ParsedPttKey::Keyboard {
            vk: 0x6D,
            extended: false,
            x11_name: "KP_Subtract",
        }),
        "numpaddivide" | "numpad/" => Some(ParsedPttKey::Keyboard {
            vk: 0x6F,
            extended: true,
            x11_name: "KP_Divide",
        }),
        _ => None,
    }
}

#[cfg(target_os = "windows")]
#[allow(dead_code)]
mod win32_ffi {
    use core::ffi::c_void;

    pub const INPUT_MOUSE: u32 = 0;
    pub const INPUT_KEYBOARD: u32 = 1;
    pub const KEYEVENTF_EXTENDEDKEY: u32 = 0x0001;
    pub const KEYEVENTF_KEYUP: u32 = 0x0002;
    pub const MOUSEEVENTF_XDOWN: u32 = 0x0080;
    pub const MOUSEEVENTF_XUP: u32 = 0x0100;
    pub const MAPVK_VK_TO_VSC: u32 = 0;

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct MouseInput {
        pub dx: i32,
        pub dy: i32,
        pub mouse_data: u32,
        pub dw_flags: u32,
        pub time: u32,
        pub dw_extra_info: usize,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct KeybdInput {
        pub w_vk: u16,
        pub w_scan: u16,
        pub dw_flags: u32,
        pub time: u32,
        pub dw_extra_info: usize,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct HardwareInput {
        pub u_msg: u32,
        pub w_param_l: u16,
        pub w_param_h: u16,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub union InputUnion {
        pub mi: MouseInput,
        pub ki: KeybdInput,
        pub hi: HardwareInput,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct Input {
        pub r#type: u32,
        pub u: InputUnion,
    }

    #[link(name = "user32")]
    extern "system" {
        pub fn SendInput(c_inputs: u32, p_inputs: *const Input, cb_size: i32) -> u32;
        pub fn MapVirtualKeyW(u_code: u32, u_map_type: u32) -> u32;
        pub fn GetForegroundWindow() -> *mut c_void;
        pub fn GetWindowTextLengthW(h_wnd: *mut c_void) -> i32;
        pub fn GetWindowTextW(h_wnd: *mut c_void, lp_string: *mut u16, n_max_count: i32) -> i32;
    }
}

#[cfg(target_os = "windows")]
fn os_send_ptt_key(key: &str, pressed: bool) -> Result<(), String> {
    let parsed = parse_ptt_key(key)
        .ok_or_else(|| format!("unsupported PTT key identifier: '{key}'"))?;

    let input = match parsed {
        ParsedPttKey::Keyboard { vk, extended, .. } => {
            // SAFETY: MapVirtualKeyW takes integer codes only and has no pointer preconditions.
            let scan = unsafe { win32_ffi::MapVirtualKeyW(vk as u32, win32_ffi::MAPVK_VK_TO_VSC) }
                as u16;
            let mut flags = if extended {
                win32_ffi::KEYEVENTF_EXTENDEDKEY
            } else {
                0
            };
            if !pressed {
                flags |= win32_ffi::KEYEVENTF_KEYUP;
            }
            win32_ffi::Input {
                r#type: win32_ffi::INPUT_KEYBOARD,
                u: win32_ffi::InputUnion {
                    ki: win32_ffi::KeybdInput {
                        w_vk: vk,
                        w_scan: scan,
                        dw_flags: flags,
                        time: 0,
                        dw_extra_info: 0,
                    },
                },
            }
        }
        ParsedPttKey::MouseX { x_button, .. } => {
            let flags = if pressed {
                win32_ffi::MOUSEEVENTF_XDOWN
            } else {
                win32_ffi::MOUSEEVENTF_XUP
            };
            win32_ffi::Input {
                r#type: win32_ffi::INPUT_MOUSE,
                u: win32_ffi::InputUnion {
                    mi: win32_ffi::MouseInput {
                        dx: 0,
                        dy: 0,
                        mouse_data: x_button,
                        dw_flags: flags,
                        time: 0,
                        dw_extra_info: 0,
                    },
                },
            }
        }
    };

    // SAFETY: `input` is a stack-allocated, fully initialized `INPUT` struct whose
    // exact byte size is passed to `SendInput`.
    let sent = unsafe {
        win32_ffi::SendInput(1, &input as *const win32_ffi::Input, std::mem::size_of::<win32_ffi::Input>() as i32)
    };
    if sent == 0 {
        Err(format!(
            "SendInput injected 0 events for '{key}' (blocked by UIPI or kernel anti-cheat)"
        ))
    } else {
        Ok(())
    }
}

#[cfg(target_os = "windows")]
fn os_poll_active_window_title() -> Option<String> {
    // SAFETY: Win32 window title inspection with null-handle checks and bounded buffer sizing.
    unsafe {
        let hwnd = win32_ffi::GetForegroundWindow();
        if hwnd.is_null() {
            return None;
        }
        let len = win32_ffi::GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return None;
        }
        let mut buf = vec![0u16; (len as usize) + 1];
        let written = win32_ffi::GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
        if written <= 0 {
            return None;
        }
        let title = String::from_utf16_lossy(&buf[..written as usize]);
        let trimmed = title.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    }
}

#[cfg(target_os = "linux")]
fn os_send_ptt_key(key: &str, pressed: bool) -> Result<(), String> {
    let parsed = parse_ptt_key(key)
        .ok_or_else(|| format!("unsupported PTT key identifier: '{key}'"))?;

    // Clean no-op fallback when headless or when X11 display is absent (e.g. strict Wayland).
    if std::env::var_os("DISPLAY").is_none() {
        debug!("skipping Linux xdotool Auto-PTT because DISPLAY is not set");
        return Ok(());
    }

    let (subcmd, target) = match parsed {
        ParsedPttKey::Keyboard { x11_name, .. } => {
            (if pressed { "keydown" } else { "keyup" }, x11_name)
        }
        ParsedPttKey::MouseX { x11_button, .. } => {
            (if pressed { "mousedown" } else { "mouseup" }, x11_button)
        }
    };

    match std::process::Command::new("xdotool")
        .args([subcmd, target])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
    {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => {
            debug!("xdotool {subcmd} {target} exited with {status}; continuing with no-op fallback");
            Ok(())
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            debug!("xdotool not installed; Auto-PTT falling back cleanly to no-op");
            Ok(())
        }
        Err(err) => {
            debug!("xdotool invocation failed cleanly: {err}");
            Ok(())
        }
    }
}

#[cfg(target_os = "linux")]
fn os_poll_active_window_title() -> Option<String> {
    if std::env::var_os("DISPLAY").is_none() {
        return None;
    }

    if let Ok(output) = std::process::Command::new("xdotool")
        .args(["getactivewindow", "getwindowname"])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
    {
        if output.status.success() {
            let title = String::from_utf8_lossy(&output.stdout).trim().to_string();
            if !title.is_empty() {
                return Some(title);
            }
        }
    }

    let root_out = std::process::Command::new("xprop")
        .args(["-root", "_NET_ACTIVE_WINDOW"])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !root_out.status.success() {
        return None;
    }
    let root_text = String::from_utf8_lossy(&root_out.stdout);
    let window_id = parse_xprop_active_window_id(&root_text)?;

    let wm_out = std::process::Command::new("xprop")
        .args(["-id", window_id, "_NET_WM_NAME", "WM_NAME"])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !wm_out.status.success() {
        return None;
    }
    let wm_text = String::from_utf8_lossy(&wm_out.stdout);
    parse_xprop_window_title(&wm_text)
}

#[cfg(not(any(target_os = "windows", target_os = "linux")))]
fn os_send_ptt_key(_key: &str, _pressed: bool) -> Result<(), String> {
    Ok(())
}

#[cfg(not(any(target_os = "windows", target_os = "linux")))]
fn os_poll_active_window_title() -> Option<String> {
    None
}

#[cfg(any(target_os = "linux", test))]
fn parse_xprop_active_window_id(stdout: &str) -> Option<&str> {
    let token = stdout
        .split_whitespace()
        .find(|part| part.starts_with("0x"))?
        .trim_end_matches(',');
    let hex_digits = token.strip_prefix("0x")?;
    if hex_digits.is_empty() || hex_digits.chars().all(|c| c == '0') {
        return None;
    }
    Some(token)
}

#[cfg(any(target_os = "linux", test))]
fn parse_xprop_window_title(stdout: &str) -> Option<String> {
    for line in stdout.lines() {
        if let Some((_, rhs)) = line.split_once('=') {
            let trimmed = rhs.trim();
            if trimmed.starts_with('"') && trimmed.ends_with('"') && trimmed.len() >= 2 {
                let inner = trimmed[1..trimmed.len() - 1]
                    .replace("\\\"", "\"")
                    .replace("\\\\", "\\");
                let title = inner.trim();
                if !title.is_empty() {
                    return Some(title.to_string());
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Default)]
    struct RecordingDriver {
        events: Mutex<Vec<PttKeyAction>>,
    }

    impl RecordingDriver {
        fn snapshot(&self) -> Vec<PttKeyAction> {
            self.events.lock().expect("recording lock").clone()
        }
    }

    impl PttInputDriver for RecordingDriver {
        fn press_key(&self, key: &str) -> Result<(), String> {
            self.events
                .lock()
                .expect("recording lock")
                .push(PttKeyAction::Press(key.to_string()));
            Ok(())
        }

        fn release_key(&self, key: &str) -> Result<(), String> {
            self.events
                .lock()
                .expect("recording lock")
                .push(PttKeyAction::Release(key.to_string()));
            Ok(())
        }
    }

    #[test]
    fn default_ptt_config_is_globally_disabled_and_emits_zero_key_presses() {
        let cfg = PttConfig::default();
        assert!(!cfg.enabled);
        assert!(cfg.enabled_profile_ids.is_empty());
        assert_eq!(cfg.release_tail_ms, DEFAULT_PTT_RELEASE_TAIL_MS);
        assert_eq!(cfg.release_tail_ms, 100);
        assert!(!cfg.acknowledged_advisory);

        let driver = Arc::new(RecordingDriver::default());
        let mut engine = PttEngine::with_driver(cfg, driver.clone());
        let t0 = Instant::now();

        engine.set_active_profile(Some("profile-default".to_string()), t0);
        engine.on_voice_started(t0 + Duration::from_millis(5));
        engine.on_voice_stopped(t0 + Duration::from_millis(250));
        engine.poll_release(t0 + Duration::from_millis(500));

        assert!(!engine.is_key_held());
        assert!(driver.snapshot().is_empty());
    }

    #[test]
    fn per_profile_opt_in_gating_only_activates_for_opted_in_profiles() {
        let cfg = PttConfig {
            enabled: true,
            enabled_profile_ids: vec!["profile-discord".to_string()],
            ptt_key: Some("V".to_string()),
            acknowledged_advisory: true,
            ..PttConfig::default()
        };

        assert!(cfg.is_enabled_for_profile("profile-discord"));
        assert!(!cfg.is_enabled_for_profile("profile-valorant"));
        assert!(!cfg.is_enabled_for_profile("profile-default"));

        let disabled_global = PttConfig {
            enabled: false,
            ..cfg.clone()
        };
        assert!(!disabled_global.is_enabled_for_profile("profile-discord"));

        let driver = Arc::new(RecordingDriver::default());
        let mut engine = PttEngine::with_driver(cfg, driver.clone());
        let t0 = Instant::now();

        // Non-opted-in profile must emit zero presses.
        engine.set_active_profile(Some("profile-valorant".to_string()), t0);
        engine.on_voice_started(t0 + Duration::from_millis(10));
        engine.on_voice_stopped(t0 + Duration::from_millis(20));
        assert!(driver.snapshot().is_empty());

        // Opted-in profile activates PTT on voice start.
        engine.set_active_profile(Some("profile-discord".to_string()), t0 + Duration::from_millis(30));
        engine.on_voice_started(t0 + Duration::from_millis(40));
        assert!(engine.is_key_held());
        assert_eq!(driver.snapshot(), vec![PttKeyAction::Press("V".to_string())]);

        // Switching away to a non-opted-in profile immediately releases the held key.
        engine.set_active_profile(Some("profile-valorant".to_string()), t0 + Duration::from_millis(50));
        assert!(!engine.is_key_held());
        assert_eq!(
            driver.snapshot(),
            vec![
                PttKeyAction::Press("V".to_string()),
                PttKeyAction::Release("V".to_string()),
            ]
        );
    }

    #[test]
    fn hold_and_100ms_release_tail_timing_prevents_chatter() {
        let cfg = PttConfig {
            enabled: true,
            enabled_profile_ids: vec!["profile-discord".to_string()],
            ptt_key: Some("Mouse4".to_string()),
            release_tail_ms: DEFAULT_PTT_RELEASE_TAIL_MS,
            acknowledged_advisory: true,
            ..PttConfig::default()
        };

        let mut sm = PttStateMachine::new(cfg);
        let t0 = Instant::now();
        sm.set_active_profile(Some("profile-discord".to_string()), t0);

        // First voice presses key.
        assert_eq!(
            sm.on_voice_started(t0),
            Some(PttKeyAction::Press("Mouse4".to_string()))
        );
        // Overlapping second voice does not re-press.
        assert_eq!(sm.on_voice_started(t0 + Duration::from_millis(20)), None);
        assert_eq!(sm.active_sfx_voices(), 2);

        // Stopping first voice keeps holding without arming release deadline.
        assert_eq!(sm.on_voice_stopped(t0 + Duration::from_millis(50)), None);
        assert_eq!(sm.active_sfx_voices(), 1);
        assert!(!sm.should_release_at(t0 + Duration::from_millis(500)));

        // Stopping last voice arms 100 ms release tail.
        let t_stop = t0 + Duration::from_millis(120);
        assert_eq!(sm.on_voice_stopped(t_stop), None);
        assert!(sm.is_key_held());
        assert!(!sm.should_release_at(t_stop + Duration::from_millis(99)));
        assert_eq!(sm.poll_release(t_stop + Duration::from_millis(99)), None);

        // Re-triggering within the 100 ms tail cancels release without key bounce.
        let t_retrigger = t_stop + Duration::from_millis(60);
        assert_eq!(sm.on_voice_started(t_retrigger), None);
        assert!(!sm.should_release_at(t_stop + Duration::from_millis(150)));

        // Final stop releases strictly at +100 ms.
        let t_final_stop = t_retrigger + Duration::from_millis(40);
        assert_eq!(sm.on_voice_stopped(t_final_stop), None);
        assert!(!sm.should_release_at(t_final_stop + Duration::from_millis(99)));
        assert!(sm.should_release_at(t_final_stop + Duration::from_millis(100)));
        assert_eq!(
            sm.poll_release(t_final_stop + Duration::from_millis(100)),
            Some(PttKeyAction::Release("Mouse4".to_string()))
        );
        assert!(!sm.is_key_held());
    }

    #[test]
    fn anti_cheat_advisory_mentions_required_kernel_anti_cheats() {
        let cfg = PttConfig::default();
        for required in ["Riot Vanguard", "Faceit", "EAC", "BattlEye"] {
            assert!(
                ANTI_CHEAT_ADVISORY.contains(required),
                "ANTI_CHEAT_ADVISORY missing {required}"
            );
            assert!(
                cfg.anti_cheat_advisory.contains(required),
                "PttConfig::default().anti_cheat_advisory missing {required}"
            );
        }
    }

    #[test]
    fn foreground_window_matcher_covers_presets_case_insensitively_and_skips_disabled() {
        let mut rules = default_auto_profile_rules();
        assert!(
            rules.iter().all(|r| !r.enabled),
            "default auto-profile rules must ship disabled until bound to real profiles"
        );
        for rule in &mut rules {
            rule.enabled = true;
        }

        let cases = [
            ("#general - My Server - DISCORD", "rule-discord", "Discord", "profile-discord"),
            ("VALORANT  ", "rule-valorant", "Valorant", "profile-valorant"),
            ("Counter-Strike 2", "rule-cs2", "CS2", "profile-cs2"),
            ("cs2 - Deathmatch", "rule-cs2", "CS2", "profile-cs2"),
            ("OBS 30.2.3 - Profile: Stream", "rule-obs", "OBS", "profile-obs"),
            ("Foundry VTT • Campaign", "rule-foundry-vtt", "Foundry VTT", "profile-foundry-vtt"),
            ("Foundry Virtual Tabletop", "rule-foundry-vtt", "Foundry VTT", "profile-foundry-vtt"),
            ("Zoom Workplace Meeting", "rule-zoom", "Zoom", "profile-zoom"),
        ];

        for (title, expected_rule_id, expected_app, expected_profile) in cases {
            let matched = match_foreground_window(title, &rules)
                .unwrap_or_else(|| panic!("expected match for '{title}'"));
            assert_eq!(matched.matched_rule_id, expected_rule_id);
            assert_eq!(matched.app_name, expected_app);
            assert_eq!(matched.window_title, title);
            assert_eq!(matched.target_profile_id, expected_profile);
        }

        // Disabled rule must be skipped.
        rules[0].enabled = false;
        assert_eq!(match_foreground_window("#general - Discord", &rules), None);
        assert_eq!(match_foreground_window("   ", &rules), None);
    }

    #[test]
    fn auto_profile_matcher_debounces_identical_consecutive_titles() {
        let mut rules = default_auto_profile_rules();
        for rule in &mut rules {
            rule.enabled = true;
        }
        let mut matcher = AutoProfileMatcher::new(rules);

        let first = matcher.evaluate_window_title(Some("#general - Discord"));
        assert!(first.is_some());
        assert_eq!(first.unwrap().target_profile_id, "profile-discord");

        // Identical consecutive title must not re-emit.
        assert_eq!(
            matcher.evaluate_window_title(Some("#general - Discord")),
            None
        );

        // Channel change within the same matched target profile also stays debounced.
        assert_eq!(
            matcher.evaluate_window_title(Some("#voice-chat - Discord")),
            None
        );

        // Switching to a different matched app emits a new switch event.
        let second = matcher.evaluate_window_title(Some("VALORANT  "));
        assert!(second.is_some());
        assert_eq!(second.unwrap().target_profile_id, "profile-valorant");

        // Returning to Discord after Valorant emits again.
        let third = matcher.evaluate_window_title(Some("#general - Discord"));
        assert!(third.is_some());
        assert_eq!(third.unwrap().target_profile_id, "profile-discord");
    }

    #[test]
    fn ptt_key_parser_and_xprop_helpers_handle_edge_cases() {
        assert!(parse_ptt_key("V").is_some());
        assert!(parse_ptt_key("F13").is_some());
        assert!(parse_ptt_key("Mouse4").is_some());
        assert!(parse_ptt_key("Mouse5").is_some());
        assert!(parse_ptt_key("   ").is_none());

        assert_eq!(
            parse_xprop_active_window_id("_NET_ACTIVE_WINDOW(WINDOW): window id # 0x3a00007\n"),
            Some("0x3a00007")
        );
        assert_eq!(
            parse_xprop_active_window_id("_NET_ACTIVE_WINDOW(WINDOW): window id # 0x0\n"),
            None
        );
        assert_eq!(
            parse_xprop_window_title("_NET_WM_NAME(UTF8_STRING) = \"OBS 30.2.3\"\n"),
            Some("OBS 30.2.3".to_string())
        );
    }

    #[test]
    fn ptt_json_contracts_serialize_in_snake_case() {
        let cfg = PttConfig::default();
        let json = serde_json::to_value(&cfg).expect("serialize PttConfig");
        assert_eq!(json["enabled"], false);
        assert_eq!(json["enabled_profile_ids"], serde_json::json!([]));
        assert_eq!(json["release_tail_ms"], 100);
        assert_eq!(json["acknowledged_advisory"], false);
        assert!(json["anti_cheat_advisory"]
            .as_str()
            .unwrap()
            .contains("Riot Vanguard"));

        let evt = AutoProfileSwitchEvent {
            matched_rule_id: "rule-cs2".to_string(),
            app_name: "CS2".to_string(),
            window_title: "Counter-Strike 2".to_string(),
            target_profile_id: "profile-cs2".to_string(),
        };
        let evt_json = serde_json::to_value(&evt).expect("serialize AutoProfileSwitchEvent");
        assert_eq!(evt_json["matched_rule_id"], "rule-cs2");
        assert_eq!(evt_json["app_name"], "CS2");
        assert_eq!(evt_json["window_title"], "Counter-Strike 2");
        assert_eq!(evt_json["target_profile_id"], "profile-cs2");
    }

    #[test]
    fn config_key_swap_disable_and_force_release_never_leave_stuck_keys() {
        let cfg = PttConfig {
            enabled: true,
            enabled_profile_ids: vec!["profile-discord".to_string()],
            ptt_key: Some("V".to_string()),
            release_tail_ms: DEFAULT_PTT_RELEASE_TAIL_MS,
            acknowledged_advisory: true,
            ..PttConfig::default()
        };

        let driver = Arc::new(RecordingDriver::default());
        let mut engine = PttEngine::with_driver(cfg.clone(), driver.clone());
        let t0 = Instant::now();

        engine.set_active_profile(Some("profile-discord".to_string()), t0);
        engine.on_voice_started(t0 + Duration::from_millis(5));
        assert!(engine.is_key_held());

        // Swapping PTT key while active must release old key before pressing new key.
        let swapped = PttConfig {
            ptt_key: Some("F13".to_string()),
            ..cfg.clone()
        };
        engine.set_config(swapped.clone(), t0 + Duration::from_millis(15));
        assert!(engine.is_key_held());

        // Disabling PTT while inside the 100 ms release tail must release immediately.
        engine.on_voice_stopped(t0 + Duration::from_millis(25));
        let disabled = PttConfig {
            enabled: false,
            ..swapped
        };
        engine.set_config(disabled, t0 + Duration::from_millis(40));
        assert!(!engine.is_key_held());

        assert_eq!(
            driver.snapshot(),
            vec![
                PttKeyAction::Press("V".to_string()),
                PttKeyAction::Release("V".to_string()),
                PttKeyAction::Press("F13".to_string()),
                PttKeyAction::Release("F13".to_string()),
            ]
        );

        // force_release immediately releases any held key (PanicStopAll safety).
        engine.set_config(cfg, t0 + Duration::from_millis(50));
        engine.on_voice_started(t0 + Duration::from_millis(60));
        assert!(engine.force_release());
        assert!(!engine.is_key_held());
    }

    #[test]
    fn os_wrappers_are_safe_in_headless_environments() {
        let driver = OsPttInputDriver;
        assert!(driver.press_key("InvalidKeyNameXYZ").is_err());

        #[cfg(target_os = "linux")]
        if std::env::var_os("DISPLAY").is_none() {
            assert!(driver.press_key("V").is_ok());
            assert!(driver.release_key("V").is_ok());
        }

        // Read-only active window polling must never panic headless or in CI.
        let _ = poll_active_window_title();
    }
}
