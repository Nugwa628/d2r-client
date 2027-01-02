//! The files mods keep outside the game: settings, tokens, stored builds.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// `<config root>/<mod id>`, a mod's own directory.
pub fn directory(mod_id: &str) -> Option<PathBuf> {
    Some(d2r_assets::app_paths::config_root()?.join(mod_id))
}

/// Writes the part of a bundled mod that runs in the local game server. The server reads mods only from the mods
/// directory and only the `enabled` value of their manifests. A mod that was never on leaves no files.
///
/// Only files that the client wrote itself are replaced, also those of another version of it, and the `known` contents.
/// When one of them or the record of what the client wrote is somebody else's, nothing is written.
pub fn install_server_part(mods: &Path, mod_id: &str, manifest: &str, module: &[u8], known: &[&[u8]], on: bool) -> Result<(), String> {
    let dir = mods.join(mod_id);
    let on_text = manifest.replace("enabled = false", "enabled = true");
    let record = dir.join(WRITTEN_FILES);
    let foreign = |path: &Path| format!("{} was changed or comes from somebody else, so it stays as it is. Move it away to use the one of the client.", path.display());
    let files = [("server.wasm", module), ("mod.toml", if on { on_text.as_bytes() } else { manifest.as_bytes() })];
    let present = [read_present(&dir.join(files[0].0))?, read_present(&dir.join(files[1].0))?];
    if !on && present.iter().all(Option::is_none) {
        return Ok(());
    }
    let mut written = match read_present(&record)? {
        Some(bytes) => digests(&bytes).ok_or_else(|| foreign(&record))?,
        None => Vec::new(),
    };
    let own = [module, manifest.as_bytes(), on_text.as_bytes()];
    let mut stale = Vec::new();
    for ((name, bytes), present) in files.into_iter().zip(present) {
        let path = dir.join(name);
        if present.as_deref().is_some_and(|p| !own.contains(&p) && !known.contains(&p) && !written.contains(&digest(p))) {
            return Err(foreign(&path));
        }
        if present.as_deref() != Some(bytes) && (on || present.is_some()) {
            stale.push((path, bytes));
        }
    }
    // First the record: a stop in between must not make the files look like somebody else's.
    let before = written.len();
    for (_, bytes) in &stale {
        let hash = digest(bytes);
        if !written.contains(&hash) {
            written.push(hash);
        }
    }
    if written.len() > before {
        write_file(&record, record_text(&written).as_bytes())?;
    }
    stale.into_iter().try_for_each(|(path, bytes)| write_file(&path, bytes))
}

/// The SHA-256 of every file that a client wrote into the directory of a server part, one in each line after
/// [`RECORD_HEAD`].
pub const WRITTEN_FILES: &str = "written-by-client.sha256";
/// Tells the record from a list of checksums that somebody else keeps.
const RECORD_HEAD: &str = "# d2r-client wrote the files with these checksums and may replace them";

/// The text of a record.
pub fn record_text(digests: &[String]) -> String {
    format!("{RECORD_HEAD}\n{}\n", digests.join("\n"))
}

/// The SHA-256 in hexadecimal digits.
pub fn digest(bytes: &[u8]) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

/// The checksums of a record, unless it holds anything that the client does not write.
fn digests(record: &[u8]) -> Option<Vec<String>> {
    let mut lines = std::str::from_utf8(record).ok()?.lines().map(|l| l.trim().to_string());
    if lines.next()? != RECORD_HEAD {
        return None;
    }
    let lines: Vec<String> = lines.collect();
    let own = |l: &String| l.len() == 64 && l.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    (!lines.is_empty() && lines.iter().all(own)).then_some(lines)
}

/// `None` only when there is no such file.
fn read_present(path: &Path) -> Result<Option<Vec<u8>>, String> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// A new file beside `path` that nobody had before.
fn staged(path: &Path) -> std::io::Result<(PathBuf, std::fs::File)> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    loop {
        let staged = path.with_file_name(format!("{name}.{}.{}.tmp", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        match std::fs::File::create_new(&staged) {
            Ok(file) => return Ok((staged, file)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
}

/// Writes a file next to its target first, so that a stop in between leaves the old file.
pub fn write_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let text = |e: std::io::Error| format!("{}: {e}", path.display());
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(text)?;
    }
    let (staged, mut file) = staged(path).map_err(text)?;
    let written = file.write_all(bytes);
    drop(file);
    written.and_then(|()| std::fs::rename(&staged, path)).map_err(|e| {
        let _ = std::fs::remove_file(&staged);
        text(e)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const MANIFEST: &str = "id = \"part\"\nenabled = false\n";

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("d2r-files-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("part")).unwrap();
        dir
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut all: Vec<_> = std::fs::read_dir(dir).unwrap().map(|f| f.unwrap().file_name().into_string().unwrap()).collect();
        all.sort();
        all
    }

    fn install(mods: &Path, on: bool) -> Result<(), String> {
        install_server_part(mods, "part", MANIFEST, b"module", &[], on)
    }

    #[test]
    fn other_files_beside_a_server_part_stay() {
        let mods = temp("beside");
        let dir = mods.join("part");
        let own = ["mod.new", "server.new", "written-by-client.new"];
        let mut own: Vec<String> = own.iter().map(|n| n.to_string()).collect();
        // The next names for files in the making are taken as well.
        let (taken, _) = staged(&dir.join("x")).unwrap();
        let number: u64 = taken.file_stem().unwrap().to_str().unwrap().rsplit('.').next().unwrap().parse().unwrap();
        std::fs::remove_file(taken).unwrap();
        for name in ["server.wasm", "mod.toml", WRITTEN_FILES] {
            own.extend((1..=20).map(|i| format!("{name}.{}.{}.tmp", std::process::id(), number + i)));
        }
        own.iter().for_each(|n| std::fs::write(dir.join(n), b"mine").unwrap());
        for on in [true, false, true] {
            install(&mods, on).unwrap();
            assert_eq!(std::fs::read_to_string(dir.join("mod.toml")).unwrap().contains("enabled = true"), on);
            assert!(own.iter().all(|n| std::fs::read(dir.join(n)).unwrap() == b"mine"));
            assert_eq!(names(&dir).len(), own.len() + 3, "nothing of the making is left: {:?}", names(&dir));
        }
        std::fs::remove_dir_all(mods).unwrap();
    }

    #[test]
    fn a_record_of_somebody_else_stays_and_proves_nothing() {
        let module = digest(b"my module");
        let after_head = |rest: &str| format!("{RECORD_HEAD}\n{rest}");
        let bare = format!("{module}\n{}\n", digest(b"my other file"));
        for text in ["my notes".to_string(), String::new(), bare, after_head(""), after_head(&format!("{module}\nand more")),
            after_head(&format!("{module} *server.wasm\n")), after_head(&module.to_uppercase())] {
            let mods = temp("record");
            let dir = mods.join("part");
            std::fs::write(dir.join(WRITTEN_FILES), &text).unwrap();
            install(&mods, false).unwrap();
            assert!(install(&mods, true).unwrap_err().contains(WRITTEN_FILES), "{text}");
            assert_eq!(names(&dir), [WRITTEN_FILES]);
            std::fs::write(dir.join("server.wasm"), b"my module").unwrap();
            assert!(install(&mods, true).is_err() && install(&mods, false).is_err());
            assert_eq!(std::fs::read(dir.join("server.wasm")).unwrap(), b"my module");
            assert_eq!(std::fs::read_to_string(dir.join(WRITTEN_FILES)).unwrap(), text);
            std::fs::remove_dir_all(mods).unwrap();
        }
    }

    #[test]
    fn a_file_that_cannot_be_replaced_leaves_nothing_beside_it() {
        let mods = temp("blocked");
        std::fs::create_dir_all(mods.join("part/target/full")).unwrap();
        assert!(write_file(&mods.join("part/target"), b"x").is_err());
        assert_eq!(names(&mods.join("part")), ["target"]);
        std::fs::remove_dir_all(mods).unwrap();
    }
}
