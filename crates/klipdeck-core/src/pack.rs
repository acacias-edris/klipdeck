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

/// Imports a `.klipdeck` ZIP archive into `extract_dir` after rejecting any unsafe paths or symlinks.
pub fn import_pack(src_zip: &Path, extract_dir: &Path) -> PackResult<BoardProfile> {
    std::fs::create_dir_all(extract_dir)?;
    let canonical_root = std::fs::canonicalize(extract_dir)?;

    let file = File::open(src_zip)?;
    let mut archive = ZipArchive::new(BufReader::new(file))?;

    // Pass 1: validate EVERY archive entry before touching disk so malicious archives fail atomically.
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
    }

    // Pass 2: extract validated entries strictly inside `canonical_root`.
    let mut manifest_opt: Option<PackManifest> = None;
    let mut extracted_files: HashMap<String, PathBuf> = HashMap::new();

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
            let manifest: PackManifest = serde_json::from_slice(&buf)?;
            if manifest.version != PACK_FORMAT_VERSION {
                return Err(PackError::UnsupportedVersion(manifest.version));
            }
            manifest_opt = Some(manifest);
            continue;
        }

        let dest_path = canonical_root.join(&rel_path);
        if let Some(parent) = dest_path.parent() {
            std::fs::create_dir_all(parent)?;
            let canonical_parent = std::fs::canonicalize(parent)?;
            if !canonical_parent.starts_with(&canonical_root) {
                return Err(PackError::UnsafePath(raw_name));
            }
        }

        let mut out_file = BufWriter::new(File::create(&dest_path)?);
        let mut limited = entry.take(MAX_AUDIO_ENTRY_BYTES + 1);
        let written = std::io::copy(&mut limited, &mut out_file)?;
        if written > MAX_AUDIO_ENTRY_BYTES {
            let _ = std::fs::remove_file(&dest_path);
            return Err(PackError::EntryTooLarge(raw_name));
        }
        out_file.flush()?;
        extracted_files.insert(rel_key, dest_path);
    }

    let mut manifest = manifest_opt.ok_or(PackError::MissingManifest)?;
    for board in &mut manifest.profile.boards {
        for pad in &mut board.pads {
            let rel = sanitize_archive_entry_path(&pad.file_path)?;
            let rel_key = rel.to_string_lossy().replace('\\', "/");
            if let Some(abs_path) = extracted_files.get(&rel_key) {
                pad.file_path = abs_path.to_string_lossy().into_owned();
            } else {
                return Err(PackError::MissingAudioFile(rel));
            }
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
        assert_eq!(imported.id, profile.id);
        let imported_pad = &imported.boards[0].pads[0];
        let imported_audio = PathBuf::from(&imported_pad.file_path);
        assert!(imported_audio.exists());
        assert_eq!(
            std::fs::read(&imported_audio).expect("read extracted audio"),
            b"RIFFfakewavbytes"
        );

        let _ = std::fs::remove_dir_all(&work);
    }
}
