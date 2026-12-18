//! Generate a per-run self-signed Ed25519 TLS 1.3 certificate and PKCS#8 private key in pure Rust
//! (`d2-realm-tls`) for the packaged local private realm (`LocalRealm.ps1`).
//!
//! Usage:
//!   d2r-realm ephemeral-cert --cert PATH --key PATH [--name HOST]

use std::fs::OpenOptions;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use d2_realm_tls::EphemeralServerIdentity;

use crate::Args;

const DEFAULT_NAME: &str = "localhost";

pub fn run(args: &[String]) -> Result<u8, String> {
    let mut cert_path: Option<PathBuf> = None;
    let mut key_path: Option<PathBuf> = None;
    let mut name: Option<String> = None;
    let mut it = Args { rest: args.iter() };
    while let Some(arg) = it.rest.next() {
        match arg.as_str() {
            "--cert" => {
                if cert_path.is_some() {
                    return Err("Supply --cert once.".into());
                }
                let v = it.value(arg)?;
                if v.trim().is_empty() {
                    return Err("--cert requires a non-empty path.".into());
                }
                cert_path = Some(PathBuf::from(v));
            }
            "--key" => {
                if key_path.is_some() {
                    return Err("Supply --key once.".into());
                }
                let v = it.value(arg)?;
                if v.trim().is_empty() {
                    return Err("--key requires a non-empty path.".into());
                }
                key_path = Some(PathBuf::from(v));
            }
            "--name" => {
                if name.is_some() {
                    return Err("Supply --name once.".into());
                }
                let v = it.value(arg)?.trim();
                if v.is_empty() || !v.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-') {
                    return Err("--name needs a DNS name or IPv4 address.".into());
                }
                name = Some(v.to_owned());
            }
            _ => return Err("unknown ephemeral-cert option. Use --cert PATH --key PATH [--name HOST].".into()),
        }
    }
    let Some(cert_path) = cert_path else {
        return Err("ephemeral-cert requires --cert PATH.".into());
    };
    let Some(key_path) = key_path else {
        return Err("ephemeral-cert requires --key PATH.".into());
    };
    if cert_path == key_path {
        return Err("--cert and --key must be distinct paths.".into());
    }
    let host = name.as_deref().unwrap_or(DEFAULT_NAME);
    write_ephemeral_pem(&cert_path, &key_path, host)?;
    Ok(0)
}

pub fn write_ephemeral_pem(cert_path: &Path, key_path: &Path, host: &str) -> Result<(), String> {
    let identity = EphemeralServerIdentity::generate(host)?;
    let cert_pem = encode_pem("CERTIFICATE", identity.cert_der.as_ref());
    let mut key_pem = encode_pem("PRIVATE KEY", &identity.key_pkcs8_der);
    let cert_res = write_new_file(cert_path, cert_pem.as_bytes());
    if let Err(e) = cert_res {
        wipe_string(&mut key_pem);
        return Err(format!("cannot write {}: {e}", cert_path.display()));
    }
    let key_res = write_new_file(key_path, key_pem.as_bytes());
    wipe_string(&mut key_pem);
    if let Err(e) = key_res {
        let _ = std::fs::remove_file(cert_path);
        return Err(format!("cannot write {}: {e}", key_path.display()));
    }
    Ok(())
}

fn write_new_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }
    let mut file = opts.open(path)?;
    file.write_all(bytes)?;
    file.flush()
}

fn encode_pem(label: &str, der: &[u8]) -> String {
    const TABLE: &[u8; 64] =
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut b64 = String::with_capacity(der.len().div_ceil(3) * 4);
    for chunk in der.chunks(3) {
        let b0 = chunk[0];
        let b1 = *chunk.get(1).unwrap_or(&0);
        let b2 = *chunk.get(2).unwrap_or(&0);
        b64.push(TABLE[(b0 >> 2) as usize] as char);
        b64.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
        if chunk.len() > 1 {
            b64.push(TABLE[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char);
        } else {
            b64.push('=');
        }
        if chunk.len() > 2 {
            b64.push(TABLE[(b2 & 0x3f) as usize] as char);
        } else {
            b64.push('=');
        }
    }
    let mut out = String::with_capacity(b64.len() + label.len() * 2 + 64);
    out.push_str("-----BEGIN ");
    out.push_str(label);
    out.push_str("-----\n");
    for line in b64.as_bytes().chunks(64) {
        out.push_str(std::str::from_utf8(line).expect("ASCII base64"));
        out.push('\n');
    }
    out.push_str("-----END ");
    out.push_str(label);
    out.push_str("-----\n");
    out
}

fn wipe_string(s: &mut String) {
    // SAFETY: filling with ASCII NUL keeps the buffer valid UTF-8.
    unsafe {
        for byte in s.as_bytes_mut() {
            std::ptr::write_volatile(byte, 0);
        }
    }
    s.clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(words: &[&str]) -> Vec<String> {
        words.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn ephemeral_cert_subcommand_writes_loadable_tls13_pems_and_refuses_overwrite() {
        let dir = std::env::temp_dir().join(format!("d2r-realm-ephemeral-cert-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cert = dir.join("cert.pem");
        let key = dir.join("key.pem");
        let argv = args(&[
            "--cert",
            cert.to_str().unwrap(),
            "--key",
            key.to_str().unwrap(),
            "--name",
            "localhost",
        ]);
        assert_eq!(run(&argv).unwrap(), 0);
        let certs = d2_realm_tls::load_pem_certs(&cert).expect("load_pem_certs");
        let priv_key = d2_realm_tls::load_pem_private_key(&key).expect("load_pem_private_key");
        let _server = d2_realm_tls::build_tls_server_config(certs.clone(), priv_key)
            .expect("build_tls_server_config");
        let _client = d2_realm_tls::build_tls_client_config(
            &certs,
            &[d2_gs::d2r::REALM_PROOF_ALPN],
        )
        .expect("build_tls_client_config");

        // Refuses to overwrite existing files (create_new).
        assert!(run(&argv).is_err());

        // Validation errors.
        for bad in [
            &[][..],
            &["--cert", "a.pem"],
            &["--key", "b.pem"],
            &["--cert", "same.pem", "--key", "same.pem"],
            &["--cert", "a.pem", "--key", "b.pem", "--name", "bad host"],
            &["--cert", "a.pem", "--key", "b.pem", "--unknown"],
        ] {
            assert!(run(&args(bad)).is_err(), "expected error for {bad:?}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
