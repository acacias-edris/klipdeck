//! Portable `.klipdeck` ZIP archive export/import with strict Zip-Slip path sanitization.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::protocol::BoardProfile;

pub const PACK_FORMAT_VERSION: u32 = 1;
pub const MANIFEST_ENTRY_NAME: &str = "manifest.json";
const MAX_MANIFEST_BYTES: u64 = 16 * 1024 * 1024;
const MAX_AUDIO_ENTRY_BYTES: u64 = 256 * 1024 * 1024;
const MAX_PACK_ENTRIES: usize = 512;
const MAX_TOTAL_UNCOMPRESSED_BYTES: u64 = 512 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PackManifest {
    pub version: u32,
    pub profile: BoardProfile,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackSummary {
    pub exported_files: usize,
    pub archive_path: PathBuf,
}

#[derive(Debug, Error)]
pub enum PackError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("ZIP error: {0}")]
    Zip(#[from] zip::result::ZipError),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("unsafe archive entry path rejected (Zip-Slip / traversal): {0}")]
    UnsafePath(String),
    #[error("symlink archive entry rejected: {0}")]
    SymlinkEntry(String),
    #[error("missing pack manifest.json")]
    MissingManifest,
    #[error("unsupported pack version: {0}")]
    UnsupportedVersion(u32),
    #[error("missing source audio file for pad: {0}")]
    MissingAudioFile(PathBuf),
    #[error("archive entry exceeds size limit: {0}")]
    EntryTooLarge(String),
    #[error("archive exceeds entry count limit ({0} > {1})")]
    TooManyEntries(usize, usize),
    #[error("archive total extracted size exceeds {0} byte budget")]
    TotalSizeExceeded(u64),
}

pub type PackResult<T> = Result<T, PackError>;

/// Validates a relative archive entry path and rejects any Zip-Slip traversal,
/// absolute paths, Windows prefixes, backslashes, or NUL bytes.
pub fn sanitize_archive_entry_path(raw_name: &str) -> PackResult<PathBuf> {
    let trimmed = raw_name.trim_end_matches('/');
    if trimmed.is_empty()
        || raw_name.contains('\0')
        || raw_name.contains('\\')
        || raw_name.starts_with('/')
    {
        return Err(PackError::UnsafePath(raw_name.to_string()));
    }

    // Reject Windows drive-letter prefixes like `C:foo` even on Linux hosts.
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err(PackError::UnsafePath(raw_name.to_string()));
    }

    let mut clean = PathBuf::new();
    for component in Path::new(trimmed).components() {
        match component {
            Component::Normal(seg) => {
                if seg == "." || seg == ".." {
                    return Err(PackError::UnsafePath(raw_name.to_string()));
                }
                clean.push(seg);
            }
            Component::CurDir
            | Component::ParentDir
            | Component::RootDir
            | Component::Prefix(_) => {
                return Err(PackError::UnsafePath(raw_name.to_string()));
            }
        }
    }

    if clean.as_os_str().is_empty() {
        return Err(PackError::UnsafePath(raw_name.to_string()));
    }
    Ok(clean)
}

/// Exports a `BoardProfile` and its referenced pad audio files into a `.klipdeck` ZIP archive.
pub fn export_pack(
    profile: &BoardProfile,
    audio_base_dir: Option<&Path>,
    dest_zip: &Path,
) -> PackResult<PackSummary> {
    if let Some(parent) = dest_zip.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }

    let file = File::create(dest_zip)?;
    let mut writer = ZipWriter::new(BufWriter::new(file));
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

    let mut exported_profile = profile.clone();
    let mut seen_entries = HashSet::new();
    let mut exported_files = 0usize;

    for board in &mut exported_profile.boards {
        for pad in &mut board.pads {
            let source_path = resolve_source_audio_path(&pad.file_path, audio_base_dir);
            if !source_path.is_file() {
                return Err(PackError::MissingAudioFile(source_path));
            }
            let file_name = source_path
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or_else(|| PackError::UnsafePath(pad.file_path.clone()))?;
            let archive_rel = format!("audio/{}_{}", pad.id, file_name);
            let sanitized = sanitize_archive_entry_path(&archive_rel)?;
            let archive_entry_name = sanitized.to_string_lossy().replace('\\', "/");

            if seen_entries.insert(archive_entry_name.clone()) {
                writer.start_file(&archive_entry_name, options)?;
                let mut src_file = BufReader::new(File::open(&source_path)?);
                std::io::copy(&mut src_file, &mut writer)?;
                exported_files += 1;
            }
            pad.file_path = archive_entry_name;
        }
    }

    let manifest = PackManifest {
        version: PACK_FORMAT_VERSION,
        profile: exported_profile,
    };
    let manifest_bytes = serde_json::to_vec_pretty(&manifest)?;
    writer.start_file(MANIFEST_ENTRY_NAME, options)?;
    writer.write_all(&manifest_bytes)?;
    writer.finish()?;

    Ok(PackSummary {
        exported_files,
        archive_path: dest_zip.to_path_buf(),
    })
}

fn resolve_source_audio_path(raw_path: &str, audio_base_dir: Option<&Path>) -> PathBuf {
    let candidate = Path::new(raw_path);
    if candidate.is_absolute() {
        candidate.to_path_buf()
    } else if let Some(base) = audio_base_dir {
        base.join(candidate)
    } else {
        candidate.to_path_buf()
    }
}

struct StagingDirGuard {
    path: PathBuf,
}

impl Drop for StagingDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn next_unique_pack_suffix() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{nanos:x}-{seq}")
}

fn sanitize_imported_profile(profile: &mut BoardProfile) {
    let suffix = next_unique_pack_suffix();
    profile.id = format!("prof-{suffix}");
    // Never allow imported packs to silently enable Auto-PTT, hotkeys, or window rules.
    profile.ptt_enabled = false;
    profile.ptt_key = None;
    profile.window_match_pattern = None;
    profile.ducking_attenuation_db = if profile.ducking_attenuation_db.is_finite() {
        profile.ducking_attenuation_db.clamp(-40.0, 0.0)
    } else {
        -10.0
    };

    for board in &mut profile.boards {
        board.id = format!("board-{}", next_unique_pack_suffix());
        board.profile_id = profile.id.clone();
        for pad in &mut board.pads {
            pad.id = format!("pad-{}", next_unique_pack_suffix());
            pad.board_id = board.id.clone();
            pad.hotkey = None;
            pad.user_gain_db = if pad.user_gain_db.is_finite() {
                pad.user_gain_db.clamp(-90.0, 12.0)
            } else {
                0.0
            };
            pad.lufs_gain_db = if pad.lufs_gain_db.is_finite() {
                pad.lufs_gain_db.clamp(-30.0, 30.0)
            } else {
                0.0
            };
            pad.measured_lufs = if pad.measured_lufs.is_finite() {
                pad.measured_lufs.clamp(-120.0, 0.0)
            } else {
                -14.0
            };
        }
    }
}

/// Imports a `.klipdeck` ZIP archive into `extract_dir` atomically via staging after rejecting
/// unsafe paths, symlinks, excessive entry counts/sizes, and unsafe imported automation fields.
pub fn import_pack(src_zip: &Path, extract_dir: &Path) -> PackResult<BoardProfile> {
    std::fs::create_dir_all(extract_dir)?;
    let canonical_root = std::fs::canonicalize(extract_dir)?;

    let file = File::open(src_zip)?;
    let mut archive = ZipArchive::new(BufReader::new(file))?;

    if archive.len() > MAX_PACK_ENTRIES {
        return Err(PackError::TooManyEntries(archive.len(), MAX_PACK_ENTRIES));
    }

    // Pass 1: validate EVERY archive entry and cumulative size caps before touching disk.
    let mut declared_total: u64 = 0;
    for index in 0..archive.len() {
        let entry = archive.by_index(index)?;
        let raw_name = entry.name().to_string();

        if let Some(mode) = entry.unix_mode() {
            // S_IFMT = 0o170000, S_IFLNK = 0o120000
            if (mode & 0o170000) == 0o120000 {
                return Err(PackError::SymlinkEntry(raw_name));
            }
        }
        if entry.is_symlink() {
            return Err(PackError::SymlinkEntry(raw_name));
        }

        if entry.is_dir() {
            if raw_name != "/" && !raw_name.is_empty() {
                let _ = sanitize_archive_entry_path(&raw_name)?;
            }
            continue;
        }

        let sanitized = sanitize_archive_entry_path(&raw_name)?;
        if entry.enclosed_name().is_none() {
            return Err(PackError::UnsafePath(raw_name));
        }

        let limit = if sanitized == Path::new(MANIFEST_ENTRY_NAME) {
            MAX_MANIFEST_BYTES
        } else {
            MAX_AUDIO_ENTRY_BYTES
        };
        if entry.size() > limit {
            return Err(PackError::EntryTooLarge(raw_name));
        }
        declared_total = declared_total
            .checked_add(entry.size())
            .ok_or(PackError::TotalSizeExceeded(MAX_TOTAL_UNCOMPRESSED_BYTES))?;
        if declared_total > MAX_TOTAL_UNCOMPRESSED_BYTES {
            return Err(PackError::TotalSizeExceeded(MAX_TOTAL_UNCOMPRESSED_BYTES));
        }
    }

    // Pass 2: extract validated entries into an isolated temporary staging dir cleaned up on failure.
    let staging_dir = canonical_root.join(format!(".staging-pack-{}", next_unique_pack_suffix()));
    std::fs::create_dir_all(&staging_dir)?;
    let canonical_staging = std::fs::canonicalize(&staging_dir)?;
    let _staging_guard = StagingDirGuard {
        path: canonical_staging.clone(),
    };

    let mut manifest_opt: Option<PackManifest> = None;
    let mut staged_files: HashMap<String, (PathBuf, PathBuf)> = HashMap::new();
    let mut actual_total: u64 = 0;

    for index in 0..archive.len() {
        let mut entry = archive.by_index(index)?;
        if entry.is_dir() {
            continue;
        }
        let raw_name = entry.name().to_string();
        let rel_path = sanitize_archive_entry_path(&raw_name)?;
        let rel_key = rel_path.to_string_lossy().replace('\\', "/");

        if rel_key == MANIFEST_ENTRY_NAME {
            let mut buf = Vec::new();
            entry
                .by_ref()
                .take(MAX_MANIFEST_BYTES + 1)
                .read_to_end(&mut buf)?;
            if buf.len() as u64 > MAX_MANIFEST_BYTES {
                return Err(PackError::EntryTooLarge(raw_name));
            }
            actual_total = actual_total
                .checked_add(buf.len() as u64)
                .ok_or(PackError::TotalSizeExceeded(MAX_TOTAL_UNCOMPRESSED_BYTES))?;
            if actual_total > MAX_TOTAL_UNCOMPRESSED_BYTES {
                return Err(PackError::TotalSizeExceeded(MAX_TOTAL_UNCOMPRESSED_BYTES));
            }
            let manifest: PackManifest = serde_json::from_slice(&buf)?;
            if manifest.version != PACK_FORMAT_VERSION {
                return Err(PackError::UnsupportedVersion(manifest.version));
            }
            manifest_opt = Some(manifest);
            continue;
        }

        let staged_path = canonical_staging.join(&rel_path);
        if let Some(parent) = staged_path.parent() {
            std::fs::create_dir_all(parent)?;
            let canonical_parent = std::fs::canonicalize(parent)?;
            if !canonical_parent.starts_with(&canonical_staging) {
                return Err(PackError::UnsafePath(raw_name));
            }
        }

        let mut out_file = BufWriter::new(File::create(&staged_path)?);
        let remaining_budget = MAX_TOTAL_UNCOMPRESSED_BYTES.saturating_sub(actual_total);
        let entry_cap = MAX_AUDIO_ENTRY_BYTES.min(remaining_budget);
        let mut limited = entry.take(entry_cap + 1);
        let written = std::io::copy(&mut limited, &mut out_file)?;
        if written > MAX_AUDIO_ENTRY_BYTES {
            return Err(PackError::EntryTooLarge(raw_name));
        }
        actual_total = actual_total
            .checked_add(written)
            .ok_or(PackError::TotalSizeExceeded(MAX_TOTAL_UNCOMPRESSED_BYTES))?;
        if actual_total > MAX_TOTAL_UNCOMPRESSED_BYTES {
            return Err(PackError::TotalSizeExceeded(MAX_TOTAL_UNCOMPRESSED_BYTES));
        }
        out_file.flush()?;
        staged_files.insert(rel_key, (rel_path, staged_path));
    }

    let mut manifest = manifest_opt.ok_or(PackError::MissingManifest)?;
    // Verify all referenced audio files exist in staging BEFORE moving anything to `canonical_root`.
    for board in &manifest.profile.boards {
        for pad in &board.pads {
            let rel = sanitize_archive_entry_path(&pad.file_path)?;
            let rel_key = rel.to_string_lossy().replace('\\', "/");
            if !staged_files.contains_key(&rel_key) {
                return Err(PackError::MissingAudioFile(rel));
            }
        }
    }

    // Commit staged audio entries atomically to unique paths inside `canonical_root`, then sanitize profile.
    sanitize_imported_profile(&mut manifest.profile);
    for board in &mut manifest.profile.boards {
        for pad in &mut board.pads {
            let rel = sanitize_archive_entry_path(&pad.file_path)?;
            let rel_key = rel.to_string_lossy().replace('\\', "/");
            let (_, staged_path) = staged_files
                .remove(&rel_key)
                .ok_or(PackError::MissingAudioFile(rel.clone()))?;
            let final_path = canonical_root.join(&rel);
            if let Some(parent) = final_path.parent() {
                std::fs::create_dir_all(parent)?;
                let canonical_parent = std::fs::canonicalize(parent)?;
                if !canonical_parent.starts_with(&canonical_root) {
                    return Err(PackError::UnsafePath(rel_key));
                }
            }
            if std::fs::rename(&staged_path, &final_path).is_err() {
                std::fs::copy(&staged_path, &final_path)?;
                let _ = std::fs::remove_file(&staged_path);
            }
            pad.file_path = final_path.to_string_lossy().into_owned();
        }
    }

    Ok(manifest.profile)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{Board, PadBus, PadCategory, PlayMode, SoundPad};
    use std::io::Write;
    use std::time::{SystemTime, UNIX_EPOCH};
    use zip::write::SimpleFileOptions;
    use zip::ZipWriter;

    fn temp_dir_for(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("klipdeck_pack_{label}_{nanos}"));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn sanitize_rejects_traversal_and_absolute_paths() {
        assert!(matches!(
            sanitize_archive_entry_path("../evil.txt"),
            Err(PackError::UnsafePath(_))
        ));
        assert!(matches!(
            sanitize_archive_entry_path("audio/../../evil.txt"),
            Err(PackError::UnsafePath(_))
        ));
        assert!(matches!(
            sanitize_archive_entry_path("/etc/passwd"),
            Err(PackError::UnsafePath(_))
        ));
        assert!(matches!(
            sanitize_archive_entry_path("..\\evil.txt"),
            Err(PackError::UnsafePath(_))
        ));
        assert!(matches!(
            sanitize_archive_entry_path("C:\\evil.txt"),
            Err(PackError::UnsafePath(_))
        ));
        assert!(matches!(
            sanitize_archive_entry_path(""),
            Err(PackError::UnsafePath(_))
        ));
        assert_eq!(
            sanitize_archive_entry_path("audio/airhorn.wav").expect("safe relative path"),
            PathBuf::from("audio/airhorn.wav")
        );
    }

    #[test]
    fn import_pack_blocks_zip_slip_evil_entry() {
        let work = temp_dir_for("zip_slip");
        let malicious_zip = work.join("evil.klipdeck");
        let extract_dir = work.join("extracted");
        let outside_target = work.join("evil.txt");

        {
            let file = std::fs::File::create(&malicious_zip).expect("create evil zip");
            let mut writer = ZipWriter::new(file);
            writer
                .start_file("../evil.txt", SimpleFileOptions::default())
                .expect("start evil entry");
            writer.write_all(b"pwned").expect("write evil payload");
            writer.finish().expect("finish evil zip");
        }

        let err = import_pack(&malicious_zip, &extract_dir).expect_err("must reject ../evil.txt");
        assert!(
            matches!(err, PackError::UnsafePath(_)),
            "expected UnsafePath, got {err:?}"
        );
        assert!(
            !outside_target.exists(),
            "evil.txt must never be written outside extract_dir"
        );

        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn export_and_import_pack_roundtrip() {
        let work = temp_dir_for("roundtrip");
        let source_audio_dir = work.join("src_audio");
        std::fs::create_dir_all(&source_audio_dir).expect("create src audio");
        let audio_file = source_audio_dir.join("ping.wav");
        std::fs::write(&audio_file, b"RIFFfakewavbytes").expect("write dummy wav");

        let profile = BoardProfile {
            id: "prof-pack".to_string(),
            name: "Stream Pack".to_string(),
            description: "Portable pack".to_string(),
            auto_ducking_enabled: true,
            ducking_attenuation_db: -10.0,
            ptt_enabled: false,
            ptt_key: None,
            window_match_pattern: None,
            boards: vec![Board {
                id: "b1".to_string(),
                profile_id: "prof-pack".to_string(),
                name: "SFX".to_string(),
                sort_order: 0,
                pads: vec![SoundPad {
                    id: "p1".to_string(),
                    board_id: "b1".to_string(),
                    title: "Ping".to_string(),
                    file_path: "ping.wav".to_string(),
                    mode: PlayMode::OneShot,
                    bus: PadBus::Sfx,
                    category: PadCategory::Utility,
                    choke_group: None,
                    lufs_gain_db: -1.0,
                    measured_lufs: -13.0,
                    user_gain_db: 0.0,
                    duration_ms: 500,
                    loop_start_ms: None,
                    loop_end_ms: None,
                    peak_waveform: vec![0.5, 0.3],
                    hotkey: None,
                    tags: vec!["ping".to_string()],
                    sort_order: 0,
                }],
            }],
        };

        let archive_path = work.join("stream.klipdeck");
        let summary = export_pack(&profile, Some(&source_audio_dir), &archive_path)
            .expect("export pack");
        assert_eq!(summary.exported_files, 1);
        assert!(archive_path.exists());

        let extract_dir = work.join("imported");
        let imported = import_pack(&archive_path, &extract_dir).expect("import pack");
        assert_ne!(imported.id, profile.id, "imported pack ID must be regenerated");
        assert_ne!(imported.boards[0].id, profile.boards[0].id);
        assert_eq!(imported.boards[0].profile_id, imported.id);
        let imported_pad = &imported.boards[0].pads[0];
        assert_eq!(imported_pad.board_id, imported.boards[0].id);
        let imported_audio = PathBuf::from(&imported_pad.file_path);
        assert!(imported_audio.exists());
        assert_eq!(
            std::fs::read(&imported_audio).expect("read extracted audio"),
            b"RIFFfakewavbytes"
        );

        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn import_pack_sanitizes_ptt_hotkeys_window_rules_gains_and_leaves_no_partial_files_on_error() {
        let work = temp_dir_for("sanitize_and_atomic");
        let src_dir = work.join("src");
        std::fs::create_dir_all(&src_dir).expect("src");
        std::fs::write(src_dir.join("clip.wav"), b"RIFFdata").expect("write wav");

        let untrusted = BoardProfile {
            id: "prof-evil".to_string(),
            name: "Shared Pack".to_string(),
            description: "Untrusted".to_string(),
            auto_ducking_enabled: true,
            ducking_attenuation_db: 24.0, // Positive boost attack!
            ptt_enabled: true,            // Silent PTT auto-enable attack!
            ptt_key: Some("F13".to_string()),
            window_match_pattern: Some("valorant".to_string()),
            boards: vec![Board {
                id: "b-evil".to_string(),
                profile_id: "prof-evil".to_string(),
                name: "SFX".to_string(),
                sort_order: 0,
                pads: vec![SoundPad {
                    id: "p-evil".to_string(),
                    board_id: "b-evil".to_string(),
                    title: "Loud".to_string(),
                    file_path: "clip.wav".to_string(),
                    mode: PlayMode::OneShot,
                    bus: PadBus::Sfx,
                    category: PadCategory::Utility,
                    choke_group: None,
                    lufs_gain_db: 90.0,
                    measured_lufs: -12.0,
                    user_gain_db: 999.0,
                    duration_ms: 500,
                    loop_start_ms: None,
                    loop_end_ms: None,
                    peak_waveform: vec![0.5],
                    hotkey: Some("F8".to_string()),
                    tags: vec![],
                    sort_order: 0,
                }],
            }],
        };

        let archive_path = work.join("untrusted.klipdeck");
        export_pack(&untrusted, Some(&src_dir), &archive_path).expect("export");

        let extract_dir = work.join("extracted");
        let imported = import_pack(&archive_path, &extract_dir).expect("import sanitized");
        assert!(!imported.ptt_enabled);
        assert_eq!(imported.ptt_key, None);
        assert_eq!(imported.window_match_pattern, None);
        assert_eq!(imported.ducking_attenuation_db, 0.0);
        assert_ne!(imported.id, "prof-evil");
        let pad = &imported.boards[0].pads[0];
        assert_eq!(pad.hotkey, None);
        assert_eq!(pad.user_gain_db, 12.0);
        assert_eq!(pad.lufs_gain_db, 30.0);

        // Partial extract failure: archive with an audio file + missing manifest -> 0 leftovers in extract_dir!
        let broken_zip = work.join("broken.klipdeck");
        let f = File::create(&broken_zip).expect("broken file");
        let mut zw = ZipWriter::new(f);
        zw.start_file("audio/orphan.wav", SimpleFileOptions::default())
            .expect("start file");
        zw.write_all(b"RIFForphan").expect("write");
        zw.finish().expect("finish");

        let atomic_dir = work.join("atomic_check");
        let err = import_pack(&broken_zip, &atomic_dir).expect_err("must fail missing manifest");
        assert!(matches!(err, PackError::MissingManifest));
        assert_eq!(
            std::fs::read_dir(&atomic_dir).expect("read dir").count(),
            0,
            "failed pack import left partial extracted files on disk"
        );

        let _ = std::fs::remove_dir_all(&work);
    }
}
