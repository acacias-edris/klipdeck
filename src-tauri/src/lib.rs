//! Tauri v2 desktop shell entrypoints for KlipDeck.

use klipdeck_audio as _;
use klipdeck_core as _;
use klipdeck_server as _;
use serde as _;
use serde_json as _;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_store::Builder::new().build())
        .plugin(tauri_plugin_window_state::Builder::default().build())
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .run(tauri::generate_context!())
        .expect("error while running KlipDeck Tauri application");
}
