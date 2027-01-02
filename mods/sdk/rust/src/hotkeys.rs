//! Commands that the player starts with a key.
//!
//! The `[[hotkeys]]` of `mod.toml` list them, and the player can change their keys in Options > Controls. Call
//! [`listen`] from `init` and export [`export_hotkeys!`](crate::export_hotkeys). A mod that also has tools for
//! Clanker passes its keys on in
//! `export_clanker_tools!(run, |id, ptr, len| hotkeys::invoke(id, ptr, len, key))`.

use alloc::string::String;

use crate::abi::{HookPhase, host_register_hook};
use crate::clanker::Json;

/// The callback number of the hook for keys. Use other numbers for your own hooks.
pub const CALLBACK: u32 = 0xA552;

/// The key of a command went down or up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Press {
    /// The command's id in `mod.toml`.
    pub hotkey: String,
    /// False for the release. Every press gets one, unless the mod was switched off in between.
    pub pressed: bool,
    /// The unit id of the item under the cursor, for the press of a command with `on_item = true`.
    pub item: Option<u32>,
}

/// Listens to the hook for keys. Call it from `init`.
pub fn listen(mod_id: &str) -> bool {
    let hook = alloc::format!("mod:{}.hotkey", mod_id.replace('.', "-"));
    host_register_hook(&hook, HookPhase::Before, 0, CALLBACK) > 0
}

fn parse(payload: &str) -> Option<Press> {
    let payload = Json::parse(payload)?;
    let item = match payload.get("item") {
        Some(Json::Number(id)) => Some(*id as u32),
        _ => None,
    };
    match (payload.get("hotkey")?, payload.get("pressed")?) {
        (Json::Text(hotkey), Json::Bool(pressed)) => Some(Press { hotkey: hotkey.clone(), pressed: *pressed, item }),
        _ => None,
    }
}

/// Gives a key to `run` when the callback is the one of [`listen`]. Leaves every other callback alone.
pub fn invoke(callback_id: u32, ptr: i32, len: i32, run: fn(&Press)) -> i64 {
    if callback_id != CALLBACK {
        return 0;
    }
    if ptr <= 0 || len <= 0 {
        return -2;
    }
    // SAFETY: the host wrote `len` bytes into memory that `d2r_mod_alloc` gave it.
    let payload = unsafe { core::slice::from_raw_parts(ptr as *const u8, len as usize) };
    match core::str::from_utf8(payload).ok().and_then(parse) {
        Some(press) => {
            run(&press);
            0
        }
        None => -3,
    }
}

/// Exports `d2r_mod_invoke` for the hotkeys of the mod. A second function gets the callbacks of your other hooks.
#[macro_export]
macro_rules! export_hotkeys {
    ($run:path) => {
        $crate::export_hotkeys!($run, |_: u32, _: i32, _: i32| 0i64);
    };
    ($run:path, $other:expr) => {
        #[unsafe(no_mangle)]
        pub extern "C" fn d2r_mod_invoke(callback_id: u32, payload_ptr: i32, payload_len: i32) -> i64 {
            if callback_id == $crate::hotkeys::CALLBACK {
                $crate::hotkeys::invoke(callback_id, payload_ptr, payload_len, $run)
            } else {
                ($other)(callback_id, payload_ptr, payload_len)
            }
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_is_read_from_its_payload() {
        assert_eq!(parse(r#"{"hotkey":"reset","pressed":true}"#), Some(Press { hotkey: "reset".into(), pressed: true, item: None }));
        assert_eq!(parse(r#"{"hotkey":"mark","item":7,"pressed":true}"#).unwrap().item, Some(7));
        assert_eq!(parse(r#"{"hotkey":"reset"}"#), None);
        assert_eq!(parse(r#"{"hotkey":1,"pressed":true}"#), None);
        assert_eq!(invoke(7, 0, 0, |_| panic!("not a key")), 0);
    }
}
