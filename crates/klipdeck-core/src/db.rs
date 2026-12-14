//! SQLite WAL persistence with `STRICT` tables for KlipDeck profiles, boards, pads,
//! pre-computed `-14.0 LUFS` offsets, peak waveforms, and application settings.

use std::path::Path;

use rusqlite::{params, Connection, OptionalExtension};
use thiserror::Error;

use crate::protocol::{Board, BoardProfile, PadBus, PadCategory, PlayMode, SoundPad};

#[derive(Debug, Error)]
pub enum DbError {
    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("invalid database enum value for {field}: {value}")]
    InvalidEnum { field: &'static str, value: String },
}

pub type DbResult<T> = Result<T, DbError>;

const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS profiles (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    description TEXT NOT NULL,
    auto_ducking_enabled INTEGER NOT NULL,
    ducking_attenuation_db REAL NOT NULL,
    ptt_enabled INTEGER NOT NULL,
    ptt_key TEXT,
    window_match_pattern TEXT,
    sort_order INTEGER NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS boards (
    id TEXT PRIMARY KEY,
    profile_id TEXT NOT NULL REFERENCES profiles(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    sort_order INTEGER NOT NULL
) STRICT;

CREATE INDEX IF NOT EXISTS idx_boards_profile_id ON boards(profile_id, sort_order);

CREATE TABLE IF NOT EXISTS pads (
    id TEXT PRIMARY KEY,
    board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    title TEXT NOT NULL,
    file_path TEXT NOT NULL,
    mode TEXT NOT NULL,
    bus TEXT NOT NULL,
    category TEXT NOT NULL,
    choke_group TEXT,
    lufs_gain_db REAL NOT NULL,
    measured_lufs REAL NOT NULL,
    user_gain_db REAL NOT NULL,
    duration_ms INTEGER NOT NULL,
    loop_start_ms INTEGER,
    loop_end_ms INTEGER,
    peak_waveform_json TEXT NOT NULL,
    hotkey TEXT,
    tags_json TEXT NOT NULL,
    sort_order INTEGER NOT NULL
) STRICT;

CREATE INDEX IF NOT EXISTS idx_pads_board_id ON pads(board_id, sort_order);

CREATE TABLE IF NOT EXISTS settings (
    key TEXT PRIMARY KEY,
    value_json TEXT NOT NULL
) STRICT;
"#;

/// Persistent SQLite store backed by WAL mode and `STRICT` tables.
pub struct Database {
    conn: Connection,
}

impl Database {
    /// Opens or creates a file-backed SQLite database in WAL mode and runs schema migrations.
    pub fn open(path: &Path) -> DbResult<Self> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let conn = Connection::open(path)?;
        Self::configure_and_migrate(&conn, true)?;
        Ok(Self { conn })
    }

    /// Opens an in-memory SQLite database (useful for tests) and runs schema migrations.
    pub fn open_in_memory() -> DbResult<Self> {
        let conn = Connection::open_in_memory()?;
        Self::configure_and_migrate(&conn, false)?;
        Ok(Self { conn })
    }

    fn configure_and_migrate(conn: &Connection, enable_wal: bool) -> DbResult<()> {
        if enable_wal {
            conn.execute_batch(
                "PRAGMA journal_mode = WAL;
                 PRAGMA synchronous = NORMAL;
                 PRAGMA foreign_keys = ON;
                 PRAGMA busy_timeout = 5000;",
            )?;
        } else {
            conn.execute_batch(
                "PRAGMA foreign_keys = ON;
                 PRAGMA busy_timeout = 5000;",
            )?;
        }
        conn.execute_batch(SCHEMA_SQL)?;
        Ok(())
    }

    /// Returns the active SQLite `PRAGMA journal_mode` string (e.g. `"wal"` for disk DBs).
    pub fn journal_mode(&self) -> DbResult<String> {
        let mode: String = self
            .conn
            .query_row("PRAGMA journal_mode;", [], |row| row.get(0))?;
        Ok(mode)
    }

    pub fn upsert_profile(&self, profile: &BoardProfile, sort_order: u32) -> DbResult<()> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            "INSERT INTO profiles (
                id, name, description, auto_ducking_enabled, ducking_attenuation_db,
                ptt_enabled, ptt_key, window_match_pattern, sort_order
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(id) DO UPDATE SET
                name = excluded.name,
                description = excluded.description,
                auto_ducking_enabled = excluded.auto_ducking_enabled,
                ducking_attenuation_db = excluded.ducking_attenuation_db,
                ptt_enabled = excluded.ptt_enabled,
                ptt_key = excluded.ptt_key,
                window_match_pattern = excluded.window_match_pattern,
                sort_order = excluded.sort_order",
            params![
                profile.id,
                profile.name,
                profile.description,
                i64::from(profile.auto_ducking_enabled),
                f64::from(profile.ducking_attenuation_db),
                i64::from(profile.ptt_enabled),
                profile.ptt_key,
                profile.window_match_pattern,
                i64::from(sort_order),
            ],
        )?;

        for board in &profile.boards {
            Self::upsert_board_inner(&tx, board)?;
        }

        tx.commit()?;
        Ok(())
    }

    pub fn get_profile(&self, id: &str) -> DbResult<Option<BoardProfile>> {
        let row = self
            .conn
            .query_row(
                "SELECT id, name, description, auto_ducking_enabled, ducking_attenuation_db,
                        ptt_enabled, ptt_key, window_match_pattern
                 FROM profiles WHERE id = ?1",
                params![id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, i64>(3)? != 0,
                        r.get::<_, f64>(4)? as f32,
                        r.get::<_, i64>(5)? != 0,
                        r.get::<_, Option<String>>(6)?,
                        r.get::<_, Option<String>>(7)?,
                    ))
                },
            )
            .optional()?;

        let Some((
            id,
            name,
            description,
            auto_ducking_enabled,
            ducking_attenuation_db,
            ptt_enabled,
            ptt_key,
            window_match_pattern,
        )) = row
        else {
            return Ok(None);
        };

        let boards = self.list_boards_for_profile(&id)?;
        Ok(Some(BoardProfile {
            id,
            name,
            description,
            auto_ducking_enabled,
            ducking_attenuation_db,
            ptt_enabled,
            ptt_key,
            window_match_pattern,
            boards,
        }))
    }

    pub fn list_profiles(&self) -> DbResult<Vec<BoardProfile>> {
        let mut stmt = self
            .conn
            .prepare("SELECT id FROM profiles ORDER BY sort_order ASC, name ASC")?;
        let ids: Vec<String> = stmt
            .query_map([], |r| r.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some(profile) = self.get_profile(&id)? {
                out.push(profile);
            }
        }
        Ok(out)
    }

    pub fn delete_profile(&self, id: &str) -> DbResult<()> {
        self.conn
            .execute("DELETE FROM profiles WHERE id = ?1", params![id])?;
        Ok(())
    }

    pub fn upsert_board(&self, board: &Board) -> DbResult<()> {
        let tx = self.conn.unchecked_transaction()?;
        Self::upsert_board_inner(&tx, board)?;
        tx.commit()?;
        Ok(())
    }

    fn upsert_board_inner(conn: &Connection, board: &Board) -> DbResult<()> {
        conn.execute(
            "INSERT INTO boards (id, profile_id, name, sort_order)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(id) DO UPDATE SET
                profile_id = excluded.profile_id,
                name = excluded.name,
                sort_order = excluded.sort_order",
            params![
                board.id,
                board.profile_id,
                board.name,
                i64::from(board.sort_order),
            ],
        )?;
        for pad in &board.pads {
            Self::upsert_pad_inner(conn, pad)?;
        }
        Ok(())
    }

    pub fn list_boards_for_profile(&self, profile_id: &str) -> DbResult<Vec<Board>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, profile_id, name, sort_order
             FROM boards WHERE profile_id = ?1
             ORDER BY sort_order ASC, name ASC",
        )?;
        let rows = stmt
            .query_map(params![profile_id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)? as u32,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut boards = Vec::with_capacity(rows.len());
        for (id, profile_id, name, sort_order) in rows {
            let pads = self.list_pads_for_board(&id)?;
            boards.push(Board {
                id,
                profile_id,
                name,
                sort_order,
                pads,
            });
        }
        Ok(boards)
    }

    pub fn upsert_pad(&self, pad: &SoundPad) -> DbResult<()> {
        Self::upsert_pad_inner(&self.conn, pad)
    }

    fn upsert_pad_inner(conn: &Connection, pad: &SoundPad) -> DbResult<()> {
        let peak_waveform_json = serde_json::to_string(&pad.peak_waveform)?;
        let tags_json = serde_json::to_string(&pad.tags)?;
        conn.execute(
            "INSERT INTO pads (
                id, board_id, title, file_path, mode, bus, category, choke_group,
                lufs_gain_db, measured_lufs, user_gain_db, duration_ms,
                loop_start_ms, loop_end_ms, peak_waveform_json, hotkey, tags_json, sort_order
             ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8,
                ?9, ?10, ?11, ?12,
                ?13, ?14, ?15, ?16, ?17, ?18
             )
             ON CONFLICT(id) DO UPDATE SET
                board_id = excluded.board_id,
                title = excluded.title,
                file_path = excluded.file_path,
                mode = excluded.mode,
                bus = excluded.bus,
                category = excluded.category,
                choke_group = excluded.choke_group,
                lufs_gain_db = excluded.lufs_gain_db,
                measured_lufs = excluded.measured_lufs,
                user_gain_db = excluded.user_gain_db,
                duration_ms = excluded.duration_ms,
                loop_start_ms = excluded.loop_start_ms,
                loop_end_ms = excluded.loop_end_ms,
                peak_waveform_json = excluded.peak_waveform_json,
                hotkey = excluded.hotkey,
                tags_json = excluded.tags_json,
                sort_order = excluded.sort_order",
            params![
                pad.id,
                pad.board_id,
                pad.title,
                pad.file_path,
                play_mode_to_str(pad.mode),
                pad_bus_to_str(pad.bus),
                pad_category_to_str(pad.category),
                pad.choke_group,
                f64::from(pad.lufs_gain_db),
                f64::from(pad.measured_lufs),
                f64::from(pad.user_gain_db),
                pad.duration_ms as i64,
                pad.loop_start_ms.map(|v| v as i64),
                pad.loop_end_ms.map(|v| v as i64),
                peak_waveform_json,
                pad.hotkey,
                tags_json,
                i64::from(pad.sort_order),
            ],
        )?;
        Ok(())
    }

    pub fn get_pad(&self, id: &str) -> DbResult<Option<SoundPad>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, board_id, title, file_path, mode, bus, category, choke_group,
                    lufs_gain_db, measured_lufs, user_gain_db, duration_ms,
                    loop_start_ms, loop_end_ms, peak_waveform_json, hotkey, tags_json, sort_order
             FROM pads WHERE id = ?1",
        )?;
        let mut rows = stmt.query(params![id])?;
        if let Some(row) = rows.next()? {
            Ok(Some(Self::pad_from_row(row)?))
        } else {
            Ok(None)
        }
    }

    pub fn list_pads_for_board(&self, board_id: &str) -> DbResult<Vec<SoundPad>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, board_id, title, file_path, mode, bus, category, choke_group,
                    lufs_gain_db, measured_lufs, user_gain_db, duration_ms,
                    loop_start_ms, loop_end_ms, peak_waveform_json, hotkey, tags_json, sort_order
             FROM pads WHERE board_id = ?1
             ORDER BY sort_order ASC, title ASC",
        )?;
        let mut rows = stmt.query(params![board_id])?;
        let mut pads = Vec::new();
        while let Some(row) = rows.next()? {
            pads.push(Self::pad_from_row(row)?);
        }
        Ok(pads)
    }

    fn pad_from_row(r: &rusqlite::Row<'_>) -> DbResult<SoundPad> {
        let mode_str: String = r.get(4)?;
        let bus_str: String = r.get(5)?;
        let category_str: String = r.get(6)?;
        let peaks_json: String = r.get(14)?;
        let tags_json: String = r.get(16)?;

        Ok(SoundPad {
            id: r.get(0)?,
            board_id: r.get(1)?,
            title: r.get(2)?,
            file_path: r.get(3)?,
            mode: str_to_play_mode(&mode_str)?,
            bus: str_to_pad_bus(&bus_str)?,
            category: str_to_pad_category(&category_str)?,
            choke_group: r.get(7)?,
            lufs_gain_db: r.get::<_, f64>(8)? as f32,
            measured_lufs: r.get::<_, f64>(9)? as f32,
            user_gain_db: r.get::<_, f64>(10)? as f32,
            duration_ms: r.get::<_, i64>(11)?.max(0) as u64,
            loop_start_ms: r.get::<_, Option<i64>>(12)?.map(|v| v.max(0) as u64),
            loop_end_ms: r.get::<_, Option<i64>>(13)?.map(|v| v.max(0) as u64),
            peak_waveform: serde_json::from_str(&peaks_json)?,
            hotkey: r.get(15)?,
            tags: serde_json::from_str(&tags_json)?,
            sort_order: r.get::<_, i64>(17)?.max(0) as u32,
        })
    }

    pub fn update_pad_analysis(
        &self,
        pad_id: &str,
        lufs_gain_db: f32,
        measured_lufs: f32,
        duration_ms: u64,
        peak_waveform: &[f32],
    ) -> DbResult<()> {
        let peaks_json = serde_json::to_string(peak_waveform)?;
        self.conn.execute(
            "UPDATE pads
             SET lufs_gain_db = ?2,
                 measured_lufs = ?3,
                 duration_ms = ?4,
                 peak_waveform_json = ?5
             WHERE id = ?1",
            params![
                pad_id,
                f64::from(lufs_gain_db),
                f64::from(measured_lufs),
                duration_ms as i64,
                peaks_json,
            ],
        )?;
        Ok(())
    }

    pub fn delete_pad(&self, pad_id: &str) -> DbResult<bool> {
        let deleted = self
            .conn
            .execute("DELETE FROM pads WHERE id = ?1", params![pad_id])?;
        Ok(deleted > 0)
    }

    pub fn set_setting(&self, key: &str, value_json: &str) -> DbResult<()> {
        self.conn.execute(
            "INSERT INTO settings (key, value_json) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json",
            params![key, value_json],
        )?;
        Ok(())
    }

    pub fn get_setting(&self, key: &str) -> DbResult<Option<String>> {
        let val = self
            .conn
            .query_row(
                "SELECT value_json FROM settings WHERE key = ?1",
                params![key],
                |r| r.get(0),
            )
            .optional()?;
        Ok(val)
    }

    pub fn raw_connection(&self) -> &Connection {
        &self.conn
    }
}

fn play_mode_to_str(mode: PlayMode) -> &'static str {
    match mode {
        PlayMode::OneShot => "OneShot",
        PlayMode::Restart => "Restart",
        PlayMode::Toggle => "Toggle",
        PlayMode::Hold => "Hold",
        PlayMode::Loop => "Loop",
    }
}

fn str_to_play_mode(s: &str) -> DbResult<PlayMode> {
    match s {
        "OneShot" => Ok(PlayMode::OneShot),
        "Restart" => Ok(PlayMode::Restart),
        "Toggle" => Ok(PlayMode::Toggle),
        "Hold" => Ok(PlayMode::Hold),
        "Loop" => Ok(PlayMode::Loop),
        _ => Err(DbError::InvalidEnum {
            field: "mode",
            value: s.to_string(),
        }),
    }
}

fn pad_bus_to_str(bus: PadBus) -> &'static str {
    match bus {
        PadBus::Sfx => "sfx",
        PadBus::Ambience => "ambience",
    }
}

fn str_to_pad_bus(s: &str) -> DbResult<PadBus> {
    match s {
        "sfx" => Ok(PadBus::Sfx),
        "ambience" => Ok(PadBus::Ambience),
        _ => Err(DbError::InvalidEnum {
            field: "bus",
            value: s.to_string(),
        }),
    }
}

fn pad_category_to_str(category: PadCategory) -> &'static str {
    match category {
        PadCategory::Stinger => "stinger",
        PadCategory::Reaction => "reaction",
        PadCategory::Ambience => "ambience",
        PadCategory::Combat => "combat",
        PadCategory::Utility => "utility",
    }
}

fn str_to_pad_category(s: &str) -> DbResult<PadCategory> {
    match s {
        "stinger" => Ok(PadCategory::Stinger),
        "reaction" => Ok(PadCategory::Reaction),
        "ambience" => Ok(PadCategory::Ambience),
        "combat" => Ok(PadCategory::Combat),
        "utility" => Ok(PadCategory::Utility),
        _ => Err(DbError::InvalidEnum {
            field: "category",
            value: s.to_string(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{PadBus, PadCategory, PlayMode};
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_temp_db_path(name: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock")
            .as_nanos();
        std::env::temp_dir().join(format!("klipdeck_{name}_{nanos}.sqlite3"))
    }

    fn sample_profile() -> BoardProfile {
        BoardProfile {
            id: "prof-1".to_string(),
            name: "Gamer Discord".to_string(),
            description: "Default profile".to_string(),
            auto_ducking_enabled: true,
            ducking_attenuation_db: -10.0,
            ptt_enabled: false,
            ptt_key: None,
            window_match_pattern: Some("Discord".to_string()),
            boards: vec![Board {
                id: "board-1".to_string(),
                profile_id: "prof-1".to_string(),
                name: "Main".to_string(),
                sort_order: 0,
                pads: vec![SoundPad {
                    id: "pad-1".to_string(),
                    board_id: "board-1".to_string(),
                    title: "Airhorn".to_string(),
                    file_path: "audio/airhorn.wav".to_string(),
                    mode: PlayMode::Restart,
                    bus: PadBus::Sfx,
                    category: PadCategory::Stinger,
                    choke_group: Some("stinger".to_string()),
                    lufs_gain_db: -2.1,
                    measured_lufs: -11.9,
                    user_gain_db: 0.5,
                    duration_ms: 1450,
                    loop_start_ms: None,
                    loop_end_ms: None,
                    peak_waveform: vec![0.1, 0.9, 0.4, 0.2],
                    hotkey: Some("F1".to_string()),
                    tags: vec!["horn".to_string(), "hype".to_string()],
                    sort_order: 0,
                }],
            }],
        }
    }

    #[test]
    fn disk_database_enables_wal_and_strict_tables() {
        let path = unique_temp_db_path("wal_strict");
        let db = Database::open(&path).expect("open disk db");
        assert_eq!(
            db.journal_mode().expect("journal mode").to_lowercase(),
            "wal"
        );

        // STRICT tables must reject inserting a text string into an INTEGER column.
        let strict_err = db.raw_connection().execute(
            "INSERT INTO profiles (id, name, description, auto_ducking_enabled, ducking_attenuation_db, ptt_enabled, sort_order) VALUES ('p2', 'Bad', 'Desc', 'not_an_int', -10.0, 0, 1)",
            [],
        );
        assert!(
            strict_err.is_err(),
            "STRICT table should reject invalid column type"
        );

        drop(db);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(path.with_extension("sqlite3-wal"));
        let _ = std::fs::remove_file(path.with_extension("sqlite3-shm"));
    }

    #[test]
    fn profile_board_pad_lufs_and_settings_roundtrip() {
        let db = Database::open_in_memory().expect("open memory db");
        let profile = sample_profile();
        db.upsert_profile(&profile, 0).expect("upsert profile");

        let loaded = db
            .get_profile("prof-1")
            .expect("get profile")
            .expect("exists");
        assert_eq!(loaded, profile);

        db.update_pad_analysis("pad-1", -3.25, -10.75, 1600, &[0.2, 0.8, 1.0])
            .expect("update pad analysis");
        let updated_pad = db.get_pad("pad-1").expect("get pad").expect("pad exists");
        assert!((updated_pad.lufs_gain_db - (-3.25)).abs() < 1e-5);
        assert!((updated_pad.measured_lufs - (-10.75)).abs() < 1e-5);
        assert_eq!(updated_pad.duration_ms, 1600);
        assert_eq!(updated_pad.peak_waveform, vec![0.2, 0.8, 1.0]);

        db.set_setting("monitor_mic_muted", "true")
            .expect("set setting");
        assert_eq!(
            db.get_setting("monitor_mic_muted")
                .expect("get setting")
                .as_deref(),
            Some("true")
        );

        assert!(db.delete_pad("pad-1").expect("delete pad"));
        assert!(db.get_pad("pad-1").expect("pad removed").is_none());
        assert!(!db.delete_pad("pad-1").expect("delete nonexistent pad"));

        db.upsert_profile(&profile, 0).expect("re-insert profile");
        db.delete_profile("prof-1").expect("delete profile");
        assert!(db.get_profile("prof-1").expect("get after delete").is_none());
        assert!(db.get_pad("pad-1").expect("pad cascaded").is_none());
    }
}
