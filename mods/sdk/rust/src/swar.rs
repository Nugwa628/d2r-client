//! Eight-bytes-per-step byte search: a guest loop costs ~17 fuel per byte, so scanning wide tables and big JSON must not go byte by byte.

const LOW_7: u64 = 0x7F7F_7F7F_7F7F_7F7F;
const HIGH: u64 = 0x8080_8080_8080_8080;
const ONES: u64 = 0x0101_0101_0101_0101;

/// The eight bytes at `at` as a little-endian word; the caller keeps `at + 8 <= bytes.len()`.
pub(crate) fn load(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap_or([0; 8]))
}

/// A set high bit for every byte of `word` equal to `needle` (exact, no cross-byte carries).
pub(crate) fn eq_bits(word: u64, needle: u8) -> u64 {
    let x = word ^ (ONES * u64::from(needle));
    !(((x & LOW_7) + LOW_7) | x) & HIGH
}

/// A set high bit for every byte above 0x20, i.e. every byte that is not whitespace or a control character.
pub(crate) fn non_ws_bits(word: u64) -> u64 {
    (((word & LOW_7) + 0x5F5F_5F5F_5F5F_5F5F) | word) & HIGH
}

/// Index of the first byte at or after `from` that equals `a` or `b`.
pub(crate) fn find_either(bytes: &[u8], from: usize, a: u8, b: u8) -> Option<usize> {
    let mut at = from;
    while at + 8 <= bytes.len() {
        let word = load(bytes, at);
        let hits = eq_bits(word, a) | eq_bits(word, b);
        if hits != 0 {
            return Some(at + (hits.trailing_zeros() / 8) as usize);
        }
        at += 8;
    }
    bytes.iter().enumerate().skip(at).find(|&(_, &c)| c == a || c == b).map(|(i, _)| i)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_either_matches_a_plain_search_from_every_offset() {
        let text = b"0123456789abcdef\"ghijklmno\\pq";
        for from in 0..=text.len() {
            let plain = text.iter().enumerate().skip(from).find(|&(_, &c)| c == b'"' || c == b'\\').map(|(i, _)| i);
            assert_eq!(find_either(text, from, b'"', b'\\'), plain, "from {from}");
        }
    }

    #[test]
    fn non_ws_bits_flags_bytes_above_space() {
        let word = u64::from_le_bytes([b' ', b'\n', b'\r', b'\t', b'a', 0x7F, 0x80, 0xFF]);
        assert_eq!(non_ws_bits(word).trailing_zeros(), 4 * 8 + 7);
        assert_eq!(non_ws_bits(word).count_ones(), 4);
    }

    #[test]
    fn eq_bits_flags_exactly_the_matching_bytes() {
        let word = u64::from_le_bytes([9, 0x89, 8, 9, 0, 0xFF, 9, 0x09]);
        assert_eq!(eq_bits(word, 9).count_ones(), 4);
        assert_eq!(eq_bits(word, 9).trailing_zeros(), 7);
    }
}
