//! The fixed header of the unit state messages 0xA7 to 0xAA and the wide state message, read with the catalogue decode. The catalogue keeps the
//! stat list as bytes, so the header of a well-framed message reads even when its stat list cannot be read with the
//! known send widths.

use d2_gs::d2gs_messages::ServerMessage;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StateHeader {
    pub opcode: u8,
    pub unit_type: u8,
    pub unit_id: u32,
    /// The single state of 0xA7, 0xA8 and 0xA9; `None` for the 0xAA state list.
    pub state: Option<u16>,
}

impl StateHeader {
    pub fn unit(&self) -> (u8, u32) {
        (self.unit_type, self.unit_id)
    }
}

/// `None` when the frame is not a complete unit state message.
pub fn state_header(frame: &[u8]) -> Option<StateHeader> {
    if let Some(wide) = d2_gs::unit_states::wide_state_header(frame) {
        return Some(StateHeader { opcode: wide.opcode, unit_type: wide.unit_type, unit_id: wide.unit_id, state: Some(wide.state) });
    }
    let (opcode, unit_type, unit_id, state) = match ServerMessage::decode(frame).ok()? {
        ServerMessage::DelayedState(m) => (0xA7, m.unit_type, m.unit_id, Some(m.state.into())),
        ServerMessage::SetState(m) => (0xA8, m.unit_type, m.unit_id, Some(m.state.into())),
        ServerMessage::EndState(m) => (0xA9, m.unit_type, m.unit_id, Some(m.state.into())),
        ServerMessage::AddState(m) => (0xAA, m.unit_type, m.unit_id, None),
        _ => return None,
    };
    Some(StateHeader { opcode, unit_type, unit_id, state })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headers_of_the_four_state_messages() {
        let on = [0xA7, 0, 4, 3, 2, 1, 18];
        assert_eq!(state_header(&on), Some(StateHeader { opcode: 0xA7, unit_type: 0, unit_id: 0x0102_0304, state: Some(18) }));
        let off = [0xA9, 1, 9, 0, 0, 0, 174];
        assert_eq!(state_header(&off), Some(StateHeader { opcode: 0xA9, unit_type: 1, unit_id: 9, state: Some(174) }));
        // The stat bytes stay unread: an unknown stat id still gives the header.
        let set = [0xA8, 0, 7, 0, 0, 0, 10, 174, 0xFE, 0xFF];
        assert_eq!(state_header(&set), Some(StateHeader { opcode: 0xA8, unit_type: 0, unit_id: 7, state: Some(174) }));
        let all = [0xAA, 0, 7, 0, 0, 0, 8, 0xFF];
        assert_eq!(state_header(&all).map(|h| (h.opcode, h.unit(), h.state)), Some((0xAA, (0, 7), None)));
    }

    #[test]
    fn a_wide_state_message_reads_as_the_message_it_carries() {
        let on = [0xEC, 0xFF, 0xFF, 8, 0, 0xA7, 1, 7, 0, 0, 0, 0x2C, 1];
        assert_eq!(state_header(&on), Some(StateHeader { opcode: 0xA7, unit_type: 1, unit_id: 7, state: Some(300) }));
        assert_eq!(state_header(&on[..12]), None);
    }

    #[test]
    fn short_or_misframed_messages_have_no_header() {
        assert_eq!(state_header(&[0xA7, 0, 1, 0, 0]), None, "shorter than the header");
        assert_eq!(state_header(&[0xA8, 0, 7, 0, 0, 0, 12, 174]), None, "length byte above the frame");
        assert_eq!(state_header(&[0xA8, 0, 7, 0, 0, 0, 7]), None, "0xA8 without its state byte");
        assert_eq!(state_header(&[0x0A, 1, 7, 0, 0, 0]), None, "not a state message");
    }
}
