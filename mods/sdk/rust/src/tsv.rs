//! Zero-copy tab-separated game-table reader for fuel-metered Wasm mods.
//!
//! A guest pays one fuel unit per executed instruction, so a table with hundreds of columns must never be expanded into a
//! `String` or `Vec` per cell. [`Table::parse`] only splits the header and the lines; a [`Picker`] then reads the few cells a
//! mod needs from each line in one forward scan that stops at the last wanted column.

use alloc::borrow::Cow;
use alloc::string::String;
use alloc::vec::Vec;

use crate::swar::{eq_bits, find_either, load};

/// Decodes table bytes as UTF-8, borrowing them when valid (`String::from_utf8_lossy` alone costs ~190 guest instructions per byte).
pub fn table_text(bytes: &[u8]) -> Cow<'_, str> {
    match core::str::from_utf8(bytes) {
        Ok(text) => Cow::Borrowed(text),
        Err(_) => String::from_utf8_lossy(bytes),
    }
}

/// A table borrowing its header and lines from the source text.
#[derive(Clone, Debug, Default)]
pub struct Table<'a> {
    header: Vec<&'a str>,
    lines: Vec<&'a str>,
}

impl<'a> Table<'a> {
    /// Splits `text` into a header and lines (a leading byte-order mark and each `\r` are dropped, trailing blank lines are ignored).
    ///
    /// Blank lines inside the table stay in place, so a row's position is its index; `None` for an empty header.
    pub fn parse(text: &'a str) -> Option<Self> {
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let mut lines = text.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l));
        let header_line = lines.next().filter(|h| !h.is_empty())?;
        let header = header_line.split('\t').collect();
        let mut lines: Vec<&str> = lines.collect();
        while lines.last().is_some_and(|l| l.is_empty()) {
            lines.pop();
        }
        Some(Self { header, lines })
    }

    /// Index of the first header that matches one of `names` (trimmed, ASCII case-insensitive).
    pub fn column(&self, names: &[&str]) -> Option<usize> {
        names.iter().find_map(|name| self.header.iter().position(|h| h.trim().eq_ignore_ascii_case(name)))
    }

    /// The data lines, in file order.
    pub fn lines(&self) -> &[&'a str] {
        &self.lines
    }

    pub fn len(&self) -> usize {
        self.lines.len()
    }

    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }
}

/// The selected columns of a table, read from a line in one scan.
#[derive(Clone, Copy, Debug)]
pub struct Picker<const N: usize> {
    wanted: [(usize, usize); N],
    count: usize,
}

impl<const N: usize> Picker<N> {
    /// `columns[slot]` is the column that fills `slot` of every [`Picker::read`] result; `None` leaves the slot empty.
    pub fn new(columns: [Option<usize>; N]) -> Self {
        let mut wanted = [(0, 0); N];
        let mut count = 0;
        for (slot, column) in columns.iter().enumerate() {
            if let Some(column) = *column {
                let at = wanted[..count].partition_point(|&(c, _)| c <= column);
                wanted.copy_within(at..count, at + 1);
                wanted[at] = (column, slot);
                count += 1;
            }
        }
        Self { wanted, count }
    }

    /// The untrimmed cells of `line` in slot order; a missing column or cell reads as an empty string.
    pub fn read<'a>(&self, line: &'a str) -> [&'a str; N] {
        let mut out = [""; N];
        let bytes = line.as_bytes();
        let (mut column, mut start, mut next) = (0, 0, 0);
        while next < self.count {
            let want = self.wanted[next].0;
            if want > column {
                // `start` is the tab ending the previous wanted cell, or 0 before the first one.
                let Some(after) = skip_tabs(bytes, start, want - column) else { return out };
                start = after;
                column = want;
            }
            let end = next_tab(bytes, start);
            let cell = &line[start..end];
            while next < self.count && self.wanted[next].0 == want {
                out[self.wanted[next].1] = cell;
                next += 1;
            }
            start = end;
        }
        out
    }
}

/// Index just past the `n`-th tab at or after `from`; `None` when the line has fewer. Eight bytes per step: a guest loop costs ~17 fuel a byte.
fn skip_tabs(bytes: &[u8], from: usize, n: usize) -> Option<usize> {
    let (mut at, mut left) = (from, n);
    while at + 8 <= bytes.len() {
        let tabs = eq_bits(load(bytes, at), b'\t').count_ones() as usize;
        if tabs >= left {
            break;
        }
        left -= tabs;
        at += 8;
    }
    for (i, &byte) in bytes.iter().enumerate().skip(at) {
        if byte == b'\t' {
            left -= 1;
            if left == 0 {
                return Some(i + 1);
            }
        }
    }
    None
}

/// Index of the first tab at or after `from`, or the line length.
fn next_tab(bytes: &[u8], from: usize) -> usize {
    find_either(bytes, from, b'\t', b'\t').unwrap_or(bytes.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_splits_header_and_lines_and_drops_cr_bom_and_trailing_blanks() {
        let t = Table::parse("\u{feff}Id\tName\r\n1\tA\r\n\r\n2\tB\r\n\r\n").unwrap();
        assert_eq!(t.lines(), &["1\tA", "", "2\tB"]);
        assert_eq!((t.len(), t.is_empty()), (3, false));
        assert!(Table::parse("").is_none() && Table::parse("\n1\t2").is_none());
        assert!(Table::parse("a\tb").unwrap().is_empty());
    }

    #[test]
    fn column_matches_trimmed_names_ignoring_case_and_prefers_the_first_name() {
        let t = Table::parse("Id\t Level(N) \tLevel\n").unwrap();
        assert_eq!(t.column(&["level(n)"]), Some(1));
        assert_eq!(t.column(&["nope", "LEVEL"]), Some(2));
        assert_eq!(t.column(&["Level", "Id"]), Some(2));
        assert_eq!(t.column(&["nope"]), None);
    }

    #[test]
    fn picker_reads_cells_in_slot_order_whatever_the_column_order() {
        let p = Picker::new([Some(3), Some(0), None, Some(3), Some(1)]);
        assert_eq!(p.read("a\tb\tc\td\te"), ["d", "a", "", "d", "b"]);
    }

    #[test]
    fn picker_reads_empty_for_missing_cells_and_short_lines() {
        let p = Picker::new([Some(0), Some(2), Some(9)]);
        assert_eq!(p.read("x\t\ty"), ["x", "y", ""]);
        assert_eq!(p.read("x"), ["x", "", ""]);
        assert_eq!(p.read(""), ["", "", ""]);
        assert_eq!(Picker::new([None, None]).read("a\tb"), ["", ""]);
    }

    #[test]
    fn picker_keeps_the_trailing_cell_and_empty_leading_cells() {
        let p = Picker::new([Some(0), Some(1), Some(2)]);
        assert_eq!(p.read("\t\tlast"), ["", "", "last"]);
        assert_eq!(p.read("a\tb\t"), ["a", "b", ""]);
    }

    #[test]
    fn picker_matches_a_plain_split_across_word_boundaries_and_multibyte_cells() {
        let mut seed = 0x2545_F491_4F6C_DD1Du64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let words = ["", "", "", "a", "bc", "defgh", "ijklmnopq", "é", "日本語", " sp ", "0123456789abcdef"];
        for _ in 0..400 {
            let cells = (next() % 40) as usize;
            let line = (0..cells).map(|_| words[(next() % words.len() as u64) as usize]).collect::<Vec<_>>().join("\t");
            let columns = [0, 1, 2, 3, 4].map(|_| (next() % 3 != 0).then(|| (next() % 45) as usize));
            let got = Picker::new(columns).read(&line);
            let plain: Vec<&str> = line.split('\t').collect();
            let want = columns.map(|c| c.and_then(|c| plain.get(c).copied()).unwrap_or(""));
            assert_eq!(got, want, "{line:?} {columns:?}");
        }
    }

    #[test]
    fn table_text_borrows_valid_utf8_and_repairs_invalid_bytes() {
        assert!(matches!(table_text("héllo".as_bytes()), Cow::Borrowed("héllo")));
        assert_eq!(table_text(&[b'a', 0xFF, b'b']), "a\u{fffd}b");
    }
}
