//! The Hugging Face token for models that need an account, encrypted for the current Windows user.
//!
//! It is sent only to huggingface.co and never appears in settings, logs or command lines.

use std::path::PathBuf;

use super::settings::directory;
use crate::mods::files::write_file;

fn file() -> Option<PathBuf> {
    Some(directory()?.join("huggingface-token.bin"))
}

/// A token as Hugging Face writes it. Anything else could change the request it is put into.
fn valid(token: &str) -> bool {
    (8..=200).contains(&token.len()) && token.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

pub fn present() -> bool {
    file().is_some_and(|f| f.is_file())
}

pub fn token() -> Option<String> {
    let bytes = crypt(&std::fs::read(file()?).ok()?, false).ok()?;
    String::from_utf8(bytes).ok().filter(|t| valid(t))
}

pub fn store(token: &str) -> Result<(), String> {
    let token = token.trim();
    if !valid(token) {
        return Err("This is no Hugging Face token. It starts with hf_ and has only letters and digits.".into());
    }
    write_file(&file().ok_or("no settings directory")?, &crypt(token.as_bytes(), true)?)
}

pub fn remove() {
    if let Some(f) = file() {
        let _ = std::fs::remove_file(f);
    }
}

#[cfg(windows)]
fn crypt(data: &[u8], protect: bool) -> Result<Vec<u8>, String> {
    use windows_sys::Win32::Foundation::{GetLastError, LocalFree};
    use windows_sys::Win32::Security::Cryptography::{CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData};
    const PURPOSE: &[u8] = b"d2r-client clanker huggingface token";
    let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr().cast_mut() };
    let purpose = CRYPT_INTEGER_BLOB { cbData: PURPOSE.len() as u32, pbData: PURPOSE.as_ptr().cast_mut() };
    let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
    // SAFETY: the input blobs point at live slices for the call; the system allocates the output, which is copied
    // and freed once.
    unsafe {
        let done = if protect {
            CryptProtectData(&input, std::ptr::null(), &purpose, std::ptr::null(), std::ptr::null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out)
        } else {
            CryptUnprotectData(&input, std::ptr::null_mut(), &purpose, std::ptr::null(), std::ptr::null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out)
        };
        if done == 0 {
            return Err(format!("Windows cannot encrypt or read the token (error {})", GetLastError()));
        }
        let bytes = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        LocalFree(out.pbData as _);
        Ok(bytes)
    }
}

#[cfg(not(windows))]
fn crypt(_: &[u8], _: bool) -> Result<Vec<u8>, String> {
    Err("The token can be stored only on Windows.".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plain_tokens_are_taken() {
        assert!(valid("hf_abcDEF0123456789"));
        for bad in ["", "hf_", "hf_abc def ghi", "hf_abc\"\nurl = x", "hf_äöüäöüäöü"] {
            assert!(!valid(bad), "{bad}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_stored_token_is_not_readable() {
        let hidden = crypt(b"hf_abcDEF0123456789", true).unwrap();
        assert!(!hidden.windows(6).any(|w| w == b"abcDEF"));
        assert_eq!(crypt(&hidden, false).unwrap(), b"hf_abcDEF0123456789");
    }
}
