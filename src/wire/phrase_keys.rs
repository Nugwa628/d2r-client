//! clientwire W5.2: the phrase keys, which send client 0x3F (`WireCommand::Phrase`) with sound 0x19..=0x20.
//!
//! Commands 27 through 33 send sounds 0x19 through 0x1F on VK_NUMPAD0 through VK_NUMPAD6
//! (0x60..=0x66). Command 55 sends 0x20 on VK_NUMPAD7 (0x67). The engine's `GameKeys` defaults carry these records
//! (slot 1 with the second slot unbound, `d2r_ui::bindings::game_keys`); an explicit unbind stays unbound.
//!
//! A key file record or a Controls row for one of these ids replaces the default. A phrase key sends one
//! 0x3F per press, with or without Shift (HYPOTHESIS: the classic table lookup ignores the modifier keys, which are
//! commands of their own). The server validates the phrase and plays it to the players in range.
//!
//! The numpad digits reach the window as their logical digit too; `game_keys::vk_for` takes the numpad code first
//! (clientwire HOOK there), so Numpad 3 is VK_NUMPAD3 and not belt key 3. HYPOTHESIS: with NumLock off the
//! original's key is the navigation key's VK (for example VK_INSERT for Numpad 0) and no phrase plays; the window
//! receives the same physical numpad code either way, so the port still sends the phrase.

use d2r_ui::bindings::game_keys::GameKeys;
use d2r_ui::bindings::Input;

/// {key file command id, default virtual-key code, 0x3F sound}.
pub const PHRASE_KEYS: [(u32, u16, u16); 8] = [
    (27, 0x60, 0x19),
    (28, 0x61, 0x1A),
    (29, 0x62, 0x1B),
    (30, 0x63, 0x1C),
    (31, 0x64, 0x1D),
    (32, 0x65, 0x1E),
    (33, 0x66, 0x1F),
    (55, 0x67, 0x20),
];

/// The 0x3F sound of an input (key, chord or mouse button), if it is bound to a phrase command (module notes).
pub fn phrase_for_input(keys: &GameKeys, input: Input) -> Option<u16> {
    PHRASE_KEYS.iter().find_map(|&(id, _, sound)| keys.by_id(id).contains(&Some(input)).then_some(sound))
}

/// The 0x3F sound of a plain key press, if it is a phrase key (module notes).
pub fn phrase_for(keys: &GameKeys, vk: u16) -> Option<u16> {
    phrase_for_input(keys, Input::Key(vk))
}

#[cfg(test)]
mod tests {
    use super::*;
    use d2r_ui::bindings::game_keys::vk_for;

    #[test]
    fn wire_phrase_keys_follow_the_classic_defaults() {
        let keys = GameKeys::defaults();
        let sounds: Vec<_> = (0..8u8).map(|d| vk_for(Some(char::from(b'0' + d)), &format!("Numpad{d}")).and_then(|vk| phrase_for(&keys, vk))).collect();
        assert_eq!(sounds, (0x19..=0x20).map(Some).collect::<Vec<_>>());
        // The digit row stays the belt (no phrase); Numpad 8 and 9 are not bound.
        assert_eq!(vk_for(Some('3'), "Digit3").and_then(|vk| phrase_for(&keys, vk)), None);
        assert_eq!(phrase_for(&keys, 0x68), None);
        assert_eq!(phrase_for(&keys, 0x69), None);
        // Every phrase encodes as the classic 3-byte 0x3F.
        let world = crate::world::ClientWorld::new("CapDuo");
        let mut wire = super::super::Wire::new();
        let first = wire.command(&super::super::commands::WireCommand::Phrase(0x19), &world).unwrap();
        assert_eq!(first.encode(), [0x3F, 0x19, 0x00]);
    }

    #[test]
    fn phrase_for_input_follows_the_records_only() {
        let mut keys = GameKeys::defaults();
        assert_eq!(phrase_for_input(&keys, Input::Key(0x60)), Some(0x19));
        keys.set_by_id(27, [None, None]);
        assert_eq!(phrase_for_input(&keys, Input::Key(0x60)), None);
        keys.set_by_id(28, [Some(Input::Mouse(4)), Some(Input::ShiftKey(0x51))]);
        assert_eq!(phrase_for_input(&keys, Input::Mouse(4)), Some(0x1A));
        assert_eq!(phrase_for_input(&keys, Input::ShiftKey(0x51)), Some(0x1A));
        assert_eq!(phrase_for(&keys, 0x61), None);
    }
}
