//! Custom audio files resolved directly from the loot filter config directory.
//!
//! Custom files live alongside `loot.fltr`, `item.filter` and `advanced.json`. Only plain
//! `.wav` (PCM RIFF/WAVE) and `.flac` filenames without path components, traversal, reserved
//! Windows device names or reparse points are loaded, and decoded clips are cached in memory
//! with bounded size and frame caps so playback never blocks the render thread.
use d2r_audio::mix::{Clip, FileDecoder, Shared, Source, VoiceSpec};
use std::collections::{HashMap, HashSet};
use std::fs::OpenOptions;
use std::io::{ErrorKind, Read};
#[cfg(windows)]
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::sync::Arc;
use std::time::SystemTime;
#[cfg(unix)]
use crate::unix_fs_compat::{MetadataExt, OpenOptionsExt};

pub(crate) use crate::ui_sounds::{
    LootSoundSpec, is_custom_loot_sound, validate_loot_sound_spec as validate_spec,
};

/// Maximum encoded file size for a custom loot alert sound (16 MiB).
pub const MAX_CUSTOM_SOUND_BYTES: usize = 16 * 1024 * 1024;
/// Maximum decoded stereo frames for one custom loot alert clip (60 s at 48 kHz; ~23 MiB f32).
pub const MAX_CUSTOM_SOUND_FRAMES: usize = 2_880_000;
const MAX_CACHED_CLIPS: usize = 32;
const MAX_CACHED_PCM_BYTES: usize = 64 * 1024 * 1024;
const LOOT_CUSTOM_PRIORITY: i64 = 200;
const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const REPARSE_POINT: u32 = 0x400;

/// Whether `sound` can actually play (either an allowlisted `sounds.txt` row or a valid custom filename).
pub(crate) fn is_playable(sound: &str) -> bool {
    crate::ui_sounds::loot_alert_row(sound).is_some() || is_custom_loot_sound(sound)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: Option<SystemTime>,
}

enum CacheValue {
    Clip(Arc<Clip>),
    Invalid(String),
}

struct CacheEntry {
    stamp: FileStamp,
    value: CacheValue,
    pcm_bytes: usize,
    last_used: u64,
}

/// Decodes, caches and plays custom `.wav`/`.flac` loot filter alerts on the client mixer.
#[derive(Default)]
pub struct CustomSoundPlayer {
    entries: HashMap<String, CacheEntry>,
    total_pcm_bytes: usize,
    use_tick: u64,
    logged_errors: HashSet<String>,
}

impl CustomSoundPlayer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Play `filename` from the active loot filter config folder on the active client mixer.
    pub fn play(&mut self, filename: &str) -> bool {
        let Some(mixer) = crate::ui::audio::record_mixer() else {
            return false;
        };
        let dir = match super::store::directory() {
            Ok(dir) => dir,
            Err(error) => {
                self.log_once(filename, &error);
                return false;
            }
        };
        self.play_in(&dir, &mixer, filename)
    }

    /// Play `filename` from `dir` on `mixer`. Returns whether a voice started.
    pub fn play_in(&mut self, dir: &Path, mixer: &Shared, filename: &str) -> bool {
        if !is_custom_loot_sound(filename) {
            self.log_once(filename, "invalid custom sound filename");
            return false;
        }
        let clip = match self.load_clip_in(dir, filename) {
            Ok(clip) => clip,
            Err(reason) => {
                self.log_once(filename, &reason);
                return false;
            }
        };
        let spec = VoiceSpec {
            gain: 1.0,
            pitch_percent: 100,
            fade_in_ticks: 0,
            fade_out_ticks: 0,
            looped: false,
            loop_start: 0,
            is_2d: true,
            bus: None,
        };
        let started = match mixer.lock() {
            Ok(mut m) => m.start_at_prio(Source::Clip(clip), spec, None, LOOT_CUSTOM_PRIORITY),
            Err(_) => {
                self.log_once(filename, "audio mixer unavailable");
                return false;
            }
        };
        if started.is_some() {
            true
        } else {
            self.log_once(filename, "refused by mixer voice cap");
            false
        }
    }

    fn load_clip_in(&mut self, dir: &Path, filename: &str) -> Result<Arc<Clip>, String> {
        let key = filename.to_ascii_lowercase();
        let _guards = super::store::pin(dir, false)
            .map_err(|e| format!("unsafe loot config folder: {e}"))?;
        let file = match OpenOptions::new()
            .read(true)
            .share_mode(1)
            .custom_flags(OPEN_REPARSE_POINT)
            .open(dir.join(filename))
        {
            Ok(file) => file,
            Err(e) if e.kind() == ErrorKind::NotFound => {
                self.remove_entry(&key);
                return Err("file not found in loot config folder".into());
            }
            Err(e) => return Err(format!("could not open file: {e}")),
        };
        let meta = file
            .metadata()
            .map_err(|e| format!("could not inspect file: {e}"))?;
        if !meta.is_file() || meta.file_attributes() & REPARSE_POINT != 0 {
            self.remove_entry(&key);
            return Err("custom sound must be a regular file (symlinks and junctions are rejected)".into());
        }
        if meta.len() == 0 {
            self.remove_entry(&key);
            return Err("custom sound file is empty".into());
        }
        if meta.len() > MAX_CUSTOM_SOUND_BYTES as u64 {
            self.remove_entry(&key);
            return Err(format!(
                "custom sound file exceeds {} MiB",
                MAX_CUSTOM_SOUND_BYTES / (1024 * 1024)
            ));
        }
        let stamp = FileStamp {
            len: meta.len(),
            modified: meta.modified().ok(),
        };
        self.use_tick = self.use_tick.wrapping_add(1);
        let tick = self.use_tick;
        if let Some(entry) = self.entries.get_mut(&key)
            && entry.stamp == stamp
        {
            entry.last_used = tick;
            return match &entry.value {
                CacheValue::Clip(clip) => Ok(Arc::clone(clip)),
                CacheValue::Invalid(reason) => Err(reason.clone()),
            };
        }

        let mut bytes = Vec::with_capacity((meta.len() as usize).min(MAX_CUSTOM_SOUND_BYTES));
        file.take(MAX_CUSTOM_SOUND_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| format!("could not read file: {e}"))?;
        if bytes.len() > MAX_CUSTOM_SOUND_BYTES {
            self.remove_entry(&key);
            return Err(format!(
                "custom sound file exceeds {} MiB",
                MAX_CUSTOM_SOUND_BYTES / (1024 * 1024)
            ));
        }

        match decode_bounded_clip(filename, bytes) {
            Ok(clip) => {
                let pcm_bytes = clip.bytes();
                self.insert_entry(
                    key,
                    CacheEntry {
                        stamp,
                        value: CacheValue::Clip(Arc::clone(&clip)),
                        pcm_bytes,
                        last_used: tick,
                    },
                );
                Ok(clip)
            }
            Err(reason) => {
                self.insert_entry(
                    key,
                    CacheEntry {
                        stamp,
                        value: CacheValue::Invalid(reason.clone()),
                        pcm_bytes: 0,
                        last_used: tick,
                    },
                );
                Err(reason)
            }
        }
    }

    fn insert_entry(&mut self, key: String, entry: CacheEntry) {
        self.remove_entry(&key);
        self.total_pcm_bytes += entry.pcm_bytes;
        self.entries.insert(key.clone(), entry);
        while self.entries.len() > MAX_CACHED_CLIPS || self.total_pcm_bytes > MAX_CACHED_PCM_BYTES {
            let Some(oldest) = self
                .entries
                .iter()
                .filter(|(k, _)| **k != key)
                .min_by_key(|(_, v)| v.last_used)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            self.remove_entry(&oldest);
        }
    }

    fn remove_entry(&mut self, key: &str) {
        if let Some(old) = self.entries.remove(key) {
            self.total_pcm_bytes = self.total_pcm_bytes.saturating_sub(old.pcm_bytes);
        }
    }

    fn log_once(&mut self, filename: &str, reason: &str) {
        let key = format!("{}:{reason}", filename.to_ascii_lowercase());
        if self.logged_errors.insert(key) {
            eprintln!("loot sounds: {filename}: {reason}");
        }
    }
}

fn decode_bounded_clip(filename: &str, bytes: Vec<u8>) -> Result<Arc<Clip>, String> {
    let mut decoder = FileDecoder::open(bytes.into())
        .map_err(|e| format!("decode failed (expected PCM .wav or .flac): {e}"))?;
    if decoder
        .declared_frames
        .is_some_and(|n| n > MAX_CUSTOM_SOUND_FRAMES as u64)
    {
        return Err("custom sound exceeds maximum decoded duration".into());
    }
    let cap = decoder
        .declared_frames
        .unwrap_or(0)
        .min(MAX_CUSTOM_SOUND_FRAMES as u64) as usize;
    let mut frames = Vec::with_capacity(cap);
    while decoder
        .next_into(&mut frames)
        .map_err(|e| format!("decode failed: {e}"))?
    {
        if frames.len() > MAX_CUSTOM_SOUND_FRAMES {
            return Err("custom sound exceeds maximum decoded duration".into());
        }
    }
    if frames.is_empty() {
        return Err("custom sound contains no audio frames".into());
    }
    Ok(Arc::new(Clip {
        path: filename.to_owned(),
        rate: decoder.rate,
        source_channels: decoder.channels,
        frames: frames.into_boxed_slice(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use d2r_audio::mix::Mixer;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::Mutex;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "d2r-loot-sounds-{tag}-{}-{n}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn pcm_wav(frames: u32, amplitude: i16) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(36 + frames * 4).to_le_bytes());
        out.extend_from_slice(b"WAVEfmt ");
        for v in [16u32, 0x0002_0001, 44_100, 176_400, 0x0010_0004] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.extend_from_slice(b"data");
        out.extend_from_slice(&(frames * 4).to_le_bytes());
        for i in 0..frames {
            let sample = if (i / 16) % 2 == 0 { amplitude } else { -amplitude };
            out.extend_from_slice(&sample.to_le_bytes());
            out.extend_from_slice(&sample.to_le_bytes());
        }
        out
    }

    #[test]
    fn validates_installed_keys_and_safe_custom_filenames() {
        for key in ["item_rune", "item_gold", "Drop_1", "A"] {
            assert_eq!(validate_spec(key), Ok(LootSoundSpec::Installed(key)), "{key}");
            assert!(!is_custom_loot_sound(key), "{key}");
        }
        for name in [
            "ding.wav",
            "HIGH_RUNE.WAV",
            "drop-alert_01.flac",
            "my.drop.v2.FLAC",
            "console.wav",
            "auxiliary.flac",
        ] {
            assert_eq!(validate_spec(name), Ok(LootSoundSpec::CustomFile(name)), "{name}");
            assert!(is_custom_loot_sound(name), "{name}");
            assert!(is_playable(name), "{name}");
        }
        let too_long = format!("{}.wav", "a".repeat(125));
        for bad in [
            "",
            ".wav",
            ".hidden.wav",
            "foo..wav",
            "foo..bar.wav",
            "../ding.wav",
            "..\\ding.wav",
            "sub/ding.wav",
            "sub\\ding.wav",
            "C:\\ding.wav",
            "C:ding.wav",
            "ding.wav:stream",
            "ding.ogg",
            "ding.mp3",
            "ding.exe",
            "ding.wav ",
            " ding.wav",
            "ding\0.wav",
            "ding\n.wav",
            "%name",
            "%name.wav",
            "ding-no-ext",
            "CON.wav",
            "nul.flac",
            "aux.alert.wav",
            "COM1.wav",
            "lpt9.FLAC",
            too_long.as_str(),
        ] {
            assert!(validate_spec(bad).is_err(), "must reject {bad:?}");
            assert!(!is_custom_loot_sound(bad), "must reject {bad:?}");
            assert!(!is_playable(bad), "must reject {bad:?}");
        }
    }

    #[test]
    fn plays_caches_reloads_and_rejects_missing_corrupt_oversize_and_directories() {
        let dir = TempDir::new("playback");
        let mixer: Shared = Arc::new(Mutex::new(Mixer::new(48_000, [8, 8])));
        let mut player = CustomSoundPlayer::new();

        // Missing file logs once and skips cleanly.
        assert!(!player.play_in(&dir.0, &mixer, "missing.wav"));
        assert!(!player.play_in(&dir.0, &mixer, "missing.wav"));
        assert_eq!(player.logged_errors.len(), 1);
        assert_eq!(mixer.lock().unwrap().active(), 0);

        // Corrupt file fails decode cleanly, caches the failure, and never starts a voice.
        fs::write(dir.0.join("corrupt.wav"), b"not a wave file").unwrap();
        assert!(!player.play_in(&dir.0, &mixer, "corrupt.wav"));
        assert!(!player.play_in(&dir.0, &mixer, "corrupt.wav"));
        assert_eq!(mixer.lock().unwrap().active(), 0);
        assert!(matches!(
            player.entries.get("corrupt.wav").map(|e| &e.value),
            Some(CacheValue::Invalid(_))
        ));

        // Directory with .wav name is rejected.
        fs::create_dir(dir.0.join("folder.wav")).unwrap();
        assert!(!player.play_in(&dir.0, &mixer, "folder.wav"));

        // Empty and oversized files are rejected.
        fs::write(dir.0.join("empty.wav"), b"").unwrap();
        assert!(!player.play_in(&dir.0, &mixer, "empty.wav"));
        {
            let big = fs::File::create(dir.0.join("huge.wav")).unwrap();
            big.set_len(MAX_CUSTOM_SOUND_BYTES as u64 + 1).unwrap();
        }
        assert!(!player.play_in(&dir.0, &mixer, "huge.wav"));

        // Valid PCM WAV decodes, caches, mixes non-zero PCM, and serves case-insensitive hits from cache.
        fs::write(dir.0.join("ding.wav"), pcm_wav(2048, 12_000)).unwrap();
        assert!(player.play_in(&dir.0, &mixer, "ding.wav"));
        assert_eq!(mixer.lock().unwrap().active(), 1);
        let pcm = mixer.lock().unwrap().pull(256).unwrap();
        assert!(pcm.iter().any(|x| x.abs() > 1e-3));
        // The hit under another case needs a case-insensitive filesystem (Windows).
        #[cfg(windows)]
        assert!(player.play_in(&dir.0, &mixer, "DING.WAV"));
        let voices = if cfg!(windows) { 2 } else { 1 };
        assert_eq!(mixer.lock().unwrap().active(), voices);
        assert_eq!(player.entries.len(), 2); // corrupt.wav + ding.wav

        // Fixing corrupt.wav on disk updates the stamp and plays immediately.
        fs::write(dir.0.join("corrupt.wav"), pcm_wav(1024, 8_000)).unwrap();
        assert!(player.play_in(&dir.0, &mixer, "corrupt.wav"));
        assert_eq!(mixer.lock().unwrap().active(), voices + 1);
    }

    #[cfg(windows)]
    #[test]
    fn rejects_symlinked_or_junctioned_loot_sound_and_directory() {
        use std::os::windows::fs::symlink_file;
        use std::process::Command;

        let dir = TempDir::new("reparse");
        let outside = TempDir::new("outside");
        let target = outside.0.join("secret.wav");
        fs::write(&target, pcm_wav(1024, 9_000)).unwrap();
        let mixer: Shared = Arc::new(Mutex::new(Mixer::new(48_000, [8, 8])));
        let mut player = CustomSoundPlayer::new();

        // Test junction directory rejection (always available without elevated privileges on Windows).
        let junction = dir.0.join("linked_dir");
        let status = Command::new("cmd")
            .args([
                "/c",
                "mklink",
                "/J",
                &junction.to_string_lossy(),
                &outside.0.to_string_lossy(),
            ])
            .status()
            .unwrap();
        assert!(status.success(), "mklink /J failed");
        assert!(!player.play_in(&junction, &mixer, "secret.wav"));
        assert_eq!(mixer.lock().unwrap().active(), 0);

        // If developer mode / symlink privileges allow file symlinks, verify file symlink rejection too.
        let link = dir.0.join("link.wav");
        if symlink_file(&target, &link).is_ok() {
            assert!(!player.play_in(&dir.0, &mixer, "link.wav"));
            assert_eq!(mixer.lock().unwrap().active(), 0);
        }
    }
}
