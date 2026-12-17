//! The manifest id a client builtin runs under.
//!
//! A package names its builtin with `builtin_plugin = "<name>"` and may use any id of its own (the exported feature
//! packages are `median-xl-2012-<name>`). The server's channels, the `input.action` payloads and the panel owners all
//! carry that id, so a builtin looks them up by the id it was enabled under, never by its own name.

use std::sync::{Arc, Mutex};

use d2_mod::{ModContext, ModNetSender, ModNetTarget};

/// The id a builtin was enabled under; clones share it.
#[derive(Clone, Default)]
pub struct PackageId(Arc<Mutex<Option<String>>>);

impl PackageId {
    fn slot(&self) -> std::sync::MutexGuard<'_, Option<String>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Records the id of the package `ctx` belongs to (call from `on_enable`).
    pub fn bind(&self, ctx: &ModContext) {
        *self.slot() = Some(ctx.plugin_id().as_str().to_owned());
    }

    /// Forgets the id (call from `on_disable`).
    pub fn unbind(&self) {
        *self.slot() = None;
    }

    /// Whether the builtin is enabled under some id.
    pub fn is_bound(&self) -> bool {
        self.slot().is_some()
    }

    /// The enabled id, or `builtin` itself for a package named like its builtin.
    pub fn get(&self, builtin: &str) -> String {
        self.slot().clone().unwrap_or_else(|| builtin.to_owned())
    }

    /// Whether `mod_id` is this package.
    pub fn matches(&self, builtin: &str, mod_id: Option<&str>) -> bool {
        mod_id.is_some_and(|id| self.slot().as_deref().unwrap_or(builtin) == id)
    }

    /// `sender` with the lookup of `builtin` resolved to this package's channel.
    pub fn sender(&self, builtin: &'static str, sender: &Arc<dyn ModNetSender>) -> Arc<dyn ModNetSender> {
        Arc::new(PackageSender { inner: Arc::clone(sender), builtin, package: self.clone() })
    }
}

struct PackageSender {
    inner: Arc<dyn ModNetSender>,
    builtin: &'static str,
    package: PackageId,
}

impl ModNetSender for PackageSender {
    fn send_mod_message(&self, target: ModNetTarget, channel_id: u16, payload: &[u8]) -> Result<(), String> {
        self.inner.send_mod_message(target, channel_id, payload)
    }

    fn channel_for_mod(&self, mod_id: &str) -> Option<u16> {
        if mod_id == self.builtin { self.inner.channel_for_mod(&self.package.get(self.builtin)) } else { self.inner.channel_for_mod(mod_id) }
    }

    fn send_packet(&self, target: ModNetTarget, opcode: u8, packet_bin: &[u8]) -> Result<(), String> {
        self.inner.send_packet(target, opcode, packet_bin)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Channels;

    impl ModNetSender for Channels {
        fn send_mod_message(&self, _: ModNetTarget, _: u16, _: &[u8]) -> Result<(), String> {
            Ok(())
        }

        fn channel_for_mod(&self, mod_id: &str) -> Option<u16> {
            match mod_id {
                "median-xl-2012-pages" => Some(5),
                "pages" => Some(9),
                _ => None,
            }
        }
    }

    #[test]
    fn the_builtin_name_resolves_to_the_channel_of_the_package_it_runs_under() {
        let package = PackageId::default();
        let sender = package.sender("pages", &(Arc::new(Channels) as Arc<dyn ModNetSender>));
        assert_eq!(sender.channel_for_mod("pages"), Some(9), "an unbound package is named like its builtin");
        *package.slot() = Some("median-xl-2012-pages".to_owned());
        assert_eq!(sender.channel_for_mod("pages"), Some(5));
        assert_eq!(sender.channel_for_mod("median-xl-2012-pages"), Some(5));
        assert_eq!(sender.channel_for_mod("other"), None);
    }

    #[test]
    fn a_payload_matches_only_the_bound_package() {
        let package = PackageId::default();
        assert!(package.matches("dev-menu", Some("dev-menu")) && !package.is_bound());
        *package.slot() = Some("median-xl-2012-dev-menu".to_owned());
        assert!(package.matches("dev-menu", Some("median-xl-2012-dev-menu")));
        assert!(!package.matches("dev-menu", Some("dev-menu")) && !package.matches("dev-menu", None));
        package.unbind();
        assert!(!package.is_bound());
    }
}
