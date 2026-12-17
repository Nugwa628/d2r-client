//! Classic equipment from a validated local image. A fresh listing cannot
//! certify a Leave. Only confirm accepts evidence from a return generation.
use std::collections::{HashMap, HashSet};

use d2_compat::{Converter, LATER_BUILD, Profile};
use d2_items::item_codec::{Item, MODE_EQUIP, MODE_SOCKETED, Quality, TablesData, visit_item_records};
use d2_items::items::ItemFlags;
use d2_save::layout::head::{Head, Header, Params, Reader};
use d2_save::save_header::SaveHeader;
use d2_save::save_sections::{CharacterSections, SKILL_COUNT, STATS_OFFSET};
use d2_tables::{SaveTables, TxtSaveTables, table::Table};

use super::SinkReport;

#[cfg(d2r_private_overlay)]
include!(concat!(env!("CARGO_MANIFEST_DIR"), "/.workspace/private/src/open_game/confirmed_gear/_hook_confirmed_gear.rs"));

const SLOTS: [(u32, &str); 4] = [(1, "head"), (3, "tors"), (4, "rarm"), (5, "larm")];
const CLASSES: [&str; 7] = ["ama", "sor", "nec", "pal", "bar", "dru", "ass"];

struct Fit {
    slots: [bool; 4],
    class: Option<usize>,
}

/// Only a verified classic projection may supply widths. Keep this with the
/// session's table owner, never on a roster row or in a process-wide fallback.
pub(super) struct ClassicTables {
    columns: TxtSaveTables,
    fit: HashMap<String, Fit>,
}

impl ClassicTables {
    /// Already resident original Excel bytes in ItemStatCost, ItemTypes, Weapons,
    /// Armor, Misc order. No unverified build override or native-width retry.
    pub(super) fn project(build: u32, excel: [&[u8]; 5]) -> Option<Self> {
        let names = ["itemstatcost", "itemtypes", "weapons", "armor", "misc"];
        let mut converter = Converter::new(&LATER_BUILD, Profile::CLASSIC, build, false).ok()?;
        let mut source = |key: &str| {
            let raw = excel[names.iter().position(|&n| n == key)?];
            Some(raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(raw).to_vec())
        };
        // Fit first. Keep the later column names and implicit record IDs for
        // the checked text loader. Host column renaming would lose that schema.
        let mut fitted = |name: &str| {
            let bytes = converter.table(name, &mut source).ok()??.to_bytes();
            Some(Table::parse(name, &bytes))
        };
        let isc = fitted(names[0])?;
        let types = fitted(names[1])?;
        let bases = [fitted(names[2])?, fitted(names[3])?, fitted(names[4])?];
        let mut columns = TxtSaveTables::from_d2r_with_profile(&isc, &types, bases.each_ref(), crate::native_profile::data_profile()).ok()?;
        let rules = &LATER_BUILD.stats;
        if isc.records().len() != rules.count {
            return None;
        }
        columns.retain_stats(|id| usize::from(id) < rules.count && rules.unused(usize::from(id)).is_none());
        Self::checked(columns, &types, [&bases[0], &bases[1]])
    }

    fn checked(columns: TxtSaveTables, types: &Table, bases: [&Table; 2]) -> Option<Self> {
        let level = columns.stat(12)?;
        if (level.csv_bits, level.csv_param) != (7, 0) {
            return None;
        }
        // In particular a nine-bit native resistance shifts every later record.
        for (id, bits, add) in [(31, 11, 10), (39, 8, 50), (72, 9, 0), (73, 8, 0)] {
            let s = columns.stat(id)?;
            if (s.save_bits, s.save_add, s.save_param_bits) != (bits, add, 0) {
                return None;
            }
        }
        for col in ["BodyLoc1", "BodyLoc2", "Class"] {
            types.col(col)?;
        }
        let by_type: HashMap<_, _> = types
            .records()
            .into_iter()
            .map(|r| (types.get(r, "Code").trim(), r))
            .collect();
        let mut fit = HashMap::new();
        for table in bases {
            for row in table.records() {
                let code = table.get(row, "code").trim();
                let ty = by_type.get(table.get(row, "type").trim())?;
                let slots = SLOTS.map(|(_, loc)| {
                    ["BodyLoc1", "BodyLoc2"]
                        .iter()
                        .any(|col| types.get(ty, col).trim().eq_ignore_ascii_case(loc))
                });
                let class = match types.get(ty, "Class").trim() {
                    "" => None,
                    name => Some(CLASSES.iter().position(|c| c.eq_ignore_ascii_case(name))?),
                };
                if fit.insert(code.to_owned(), Fit { slots, class }).is_some() {
                    return None;
                }
            }
        }
        Some(Self { columns, fit })
    }
}

/// Supply the original upload and the last successfully written complete
/// post-leave image from that same sink. The caller must discard both on any
/// interruption, path or generation change. Pass the exact bounded image used by
/// the roster refresh. Do not retain it across selections.
/// Output is (exact base code, active body location), in body order. Rendering
/// still has to verify component agreement before applying an own-unit override.
pub(super) fn confirm(
    upload: &[u8],
    returned: &[u8],
    report: &SinkReport,
    bytes: &[u8],
    tables: &ClassicTables,
) -> Option<Vec<(String, String)>> {
    if !report.ended
        || report.after_leave == 0
        || report.after_leave > report.written
        || !report.errors.is_empty()
        || report.join_failed.is_some()
        || returned.len() >= d2_gs::open_game::UPLOAD_LIMIT as usize
        || returned != bytes
    {
        return None;
    }
    let start = header(upload)?;
    let end = header(returned)?;
    if start.name != end.name
        || start.class != end.class
        || start.create_time != end.create_time
        || (start.status ^ end.status) & (0x04 | 0x20 | 0x40) != 0
    {
        return None;
    }
    equipped(returned, end, tables)
}

/// Fresh offline character select only. This never obtains a sink, creates a
/// receipt or asserts that a game ended. Check the image before loading tables.
#[cfg(d2r_world_host)]
pub(crate) fn snapshot_worn(bytes: &[u8]) -> Option<Vec<(String, String)>> {
    if crate::ruleset::d2r() {
        return None;
    }
    let end = header(bytes)?;
    equipped(bytes, end, super::worn_receipt::installed()?)
}

fn equipped(returned: &[u8], end: Header, tables: &ClassicTables) -> Option<Vec<(String, String)>> {
    if end.weapon_switch != 0
        || end.component[..11] == [0xff; 11]
        || [1, 2, 3, 4, 8, 9]
            .into_iter()
            .any(|i| !matches!(end.component[i], 0..=3 | 0xff))
    {
        return None;
    }

    let sections = CharacterSections::parse(returned, |id| {
        let s = tables.columns.stat(id.try_into().ok()?)?;
        (s.csv_bits != 0).then_some((s.csv_bits, s.csv_param))
    })
    .ok()?;
    let mut seen = HashSet::new();
    for stat in sections.stats {
        if !seen.insert((stat.id, stat.param)) || (stat.id == 12 && stat.value != u32::from(end.level)) {
            return None;
        }
    }
    if !seen.contains(&(12, 0)) {
        return None;
    }

    let mut input = Inventory {
        bytes: returned,
        pos: sections.items_offset,
        data: TablesData(&tables.columns),
    };
    let mut worn: [Option<(String, String)>; 4] = [const { None }; 4];
    for _ in 0..input.count()? {
        let item = input.root()?;
        if item.mode != MODE_EQUIP {
            // Stored, belt and cursor are the only other player root modes.
            if !matches!(item.mode, 0 | 2 | 4) {
                return None;
            }
            continue;
        }
        let Some(index) = SLOTS.iter().position(|&(body, _)| item.body_loc == body) else {
            // Jewelry, belt, boots, gloves and the inactive switch pair.
            if !matches!(item.body_loc, 2 | 6..=12) {
                return None;
            }
            continue;
        };
        let code = item.code_str();
        let base = tables.columns.base(item.code)?;
        let fit = tables.fit.get(&code)?;
        let ext = item.ext.as_ref()?;
        if worn[index].is_some()
            || item.page != 0
            || item.ground.is_some()
            || item.flags
                & (ItemFlags::DELETED
                    | ItemFlags::BROKEN
                    | ItemFlags::NO_EQUIP
                    | ItemFlags::SWITCH_OUT
                    | ItemFlags::COMPACT_SAVE
                    | ItemFlags::EAR)
                != 0
            || !fit.slots[index]
            || fit.class.is_some_and(|class| class != usize::from(end.class))
            || base.armor == base.weapon
            || (index < 2 && !base.armor)
            || matches!(ext.quality, Quality::Other(_))
            || ext.quantity == Some(0)
            || !matches!((ext.max_dur, ext.cur_dur), (Some(0), None) | (Some(1..), Some(1..)))
        {
            return None;
        }
        worn[index] = Some((code, SLOTS[index].1.to_owned()));
    }
    // Never use a prefix just because the desired equipment was readable.
    input.finish(&end)?;
    let worn: Vec<_> = worn.into_iter().flatten().collect();
    (!worn.is_empty()).then_some(worn)
}

fn header(bytes: &[u8]) -> Option<Header> {
    if bytes.len() >= d2_gs::open_game::UPLOAD_LIMIT as usize {
        return None;
    }
    let envelope = SaveHeader::parse(bytes).ok()?;
    let mut r = Reader::new(bytes);
    let head = Head::read(&mut r, &Params::default()).ok()?;
    let h = head.header;
    let expansion = h.status & 0x20 != 0;
    if r.pos() != STATS_OFFSET
        || head.quests.version != 6
        || head.quests.size != 298
        || head.waypoints.unk_02 != 1
        || head.waypoints.size != 80
        || head.intro.size != 52
        || head
            .waypoints
            .records
            .iter()
            .any(|rec| !matches!(rec.history[0], 0 | 0x101 | 0x102))
        || !(1..=15).contains(&envelope.name.len())
        || h.name[envelope.name.len()..].iter().any(|&b| b != 0)
        || std::str::from_utf8(envelope.name).ok()?.chars().any(char::is_control)
        || !(1..=99).contains(&h.level)
        || h.class > 6
        || (!expansion && (h.class > 4 || envelope.hireling.is_some()))
        || h.status & 1 != 0
        || h.status & 0x0c == 0x0c
        || usize::from(h.skills) != SKILL_COUNT
    {
        return None;
    }
    Some(h)
}

// Read counted lists at the actual section cursor. The iterative codec walks
// socket records without recursion or allocation from untrusted list counts.
struct Inventory<'a> {
    bytes: &'a [u8],
    pos: usize,
    data: TablesData<'a>,
}

impl Inventory<'_> {
    fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        let value = *self.bytes.get(self.pos..)?.first_chunk::<N>()?;
        self.pos += N;
        Some(value)
    }

    fn count(&mut self) -> Option<u16> {
        (self.take::<2>()? == *b"JM").then_some(())?;
        Some(u16::from_le_bytes(self.take()?))
    }

    fn root(&mut self) -> Option<Item> {
        let mut root = None;
        let mut valid = true;
        visit_item_records(self.bytes, &mut self.pos, &self.data, |item, _, children| {
            if root.is_none() {
                let capacity = item.ext.as_ref().and_then(|e| e.sockets).unwrap_or(0);
                valid &= item.mode != MODE_SOCKETED && children <= capacity as usize;
                root = Some(item);
            } else {
                valid &= item.mode == MODE_SOCKETED && children == 0;
            }
        })
        .ok()?;
        if valid { root } else { None }
    }

    fn skip_list(&mut self) -> Option<()> {
        for _ in 0..self.count()? {
            self.root()?;
        }
        Some(())
    }

    fn finish(&mut self, h: &Header) -> Option<()> {
        match self.count()? {
            0 => (),
            1 => {
                self.take::<12>()?;
                self.skip_list()?;
            }
            _ => return None,
        }
        if h.status & 0x20 != 0 {
            (self.take::<2>()? == *b"jf").then_some(())?;
            if h.merc.seed != 0 || h.merc.name != 0 || h.merc.experience != 0 {
                self.skip_list()?;
            }
            (self.take::<2>()? == *b"kf").then_some(())?;
            match self.take::<1>()? {
                [0] => (),
                [1] => {
                    self.root()?;
                }
                _ => return None,
            }
        }
        (self.pos == self.bytes.len()).then_some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use d2_items::item_codec::{Extended, MODE_STORED, Stat, write_item};
    use d2_save::save_header::{HEADER_LEN, MAGIC, VERSION, checksum};
    use d2_save::save_sections::{CharStat, initialize_empty_v96_save};

    fn fixture(resist_bits: u8) -> Option<ClassicTables> {
        let isc = Table::parse(
            "itemstatcost",
            format!(
                "ID\tSave Bits\tSave Add\tSave Param Bits\tCSvBits\tCSvParam\n\
             12\t0\t0\t0\t7\t0\n31\t11\t10\t0\t0\t0\n39\t{resist_bits}\t50\t0\t0\t0\n\
             72\t9\t0\t0\t0\t0\n73\t8\t0\t0\t0\t0\n194\t4\t0\t0\t0\t0\n"
            )
            .as_bytes(),
        );
        let types = Table::parse(
            "itemtypes",
            b"Code\tEquiv1\tBodyLoc1\tBodyLoc2\tClass\n\
              orb\tweap\trarm\tlarm\tsor\npelt\tarmo\thead\thead\tdru\n\
              ashd\tarmo\trarm\tlarm\tpal\nshie\tarmo\trarm\tlarm\t\n\
              helm\tarmo\thead\thead\t\ntors\tarmo\ttors\ttors\t\n",
        );
        let weapons = Table::parse("weapons", b"code\ttype\noba\torb\nob4\torb\n");
        let armor = Table::parse(
            "armor",
            b"code\ttype\ndra\tpelt\npa9\tashd\nuit\tshie\nuap\thelm\nutp\ttors\n",
        );
        let misc = Table::parse("misc", b"code\ttype\nr01\trune\n");
        let columns = TxtSaveTables::from_tables(&isc, &types, [&weapons, &armor, &misc]);
        ClassicTables::checked(columns, &types, [&weapons, &armor])
    }

    fn item(code: &[u8; 4], body_loc: u32) -> Item {
        Item {
            flags: ItemFlags::IDENTIFIED | ItemFlags::JUST_SAVED,
            format: 101,
            mode: MODE_EQUIP,
            ground: None,
            body_loc,
            x: 0,
            y: 0,
            page: 0,
            ear: None,
            code: *code,
            gold: None,
            quest_diff: None,
            name: None,
            realm: None,
            socketed: Vec::new(),
            ext: Some(Extended {
                n_socketed: 0,
                seed: 1,
                ilvl: 70,
                quality: Quality::Normal(Default::default()),
                gfx: None,
                auto_affix: None,
                runeword: None,
                defense: (!code.starts_with(b"ob")).then_some(20),
                max_dur: Some(40),
                cur_dur: Some(35),
                gold: None,
                quantity: None,
                sockets: None,
                set_mask: None,
                lists: vec![vec![Stat {
                    id: 39,
                    param: 0,
                    value: 25,
                }]],
            }),
        }
    }

    fn seal(b: &mut [u8]) {
        let len = b.len() as u32;
        b[8..12].copy_from_slice(&len.to_le_bytes());
        let sum = checksum(b);
        b[12..16].copy_from_slice(&sum.to_le_bytes());
    }

    fn save(t: &ClassicTables, class: u8, items: &[Item]) -> Vec<u8> {
        let mut fresh = [0; HEADER_LEN];
        fresh[..4].copy_from_slice(&MAGIC);
        fresh[4..8].copy_from_slice(&VERSION.to_le_bytes());
        fresh[20..24].copy_from_slice(b"Test");
        fresh[36] = 0x21;
        fresh[40] = class;
        fresh[43] = 1;
        fresh[44] = 42;
        fresh[136..168].fill(0xff);
        fresh[141] = 0x35;
        seal(&mut fresh);
        let mut b = initialize_empty_v96_save(
            &fresh,
            &[CharStat {
                id: 12,
                param: 0,
                value: 1,
            }],
            &[0; SKILL_COUNT],
            |id| (id == 12).then_some((7, 0)),
        )
        .unwrap();
        let tail = b.split_off(b.len() - 9);
        b.truncate(b.len() - 2);
        b.extend_from_slice(&(items.len() as u16).to_le_bytes());
        for it in items {
            write_item(&mut b, it, &TablesData(&t.columns)).unwrap();
        }
        b.extend(tail);
        seal(&mut b);
        b
    }

    fn success() -> SinkReport {
        SinkReport {
            ended: true,
            written: 2,
            after_leave: 1,
            ..Default::default()
        }
    }

    fn read(b: &[u8], t: &ClassicTables) -> Option<Vec<(String, String)>> {
        confirm(b, b, &success(), b, t)
    }

    #[test]
    fn snapshot_decoding_does_not_authorize_an_unconfirmed_leave() {
        let t = fixture(8).unwrap();
        let image = save(&t, 1, &[item(b"oba ", 4)]);
        let snapshot = |b: &[u8]| equipped(b, header(b)?, &t);
        assert_eq!(snapshot(&image), Some(vec![("oba".to_owned(), "rarm".to_owned())]));
        assert!(confirm(&image, &image, &SinkReport::default(), &image, &t).is_none());
        let other = save(&t, 1, &[item(b"ob4 ", 4)]);
        assert_eq!(image[136..168], other[136..168]);
        assert_ne!(snapshot(&other), snapshot(&image));
        assert!(confirm(&image, &image, &success(), &other, &t).is_none());

        let mut bad = image.clone();
        bad[12] ^= 1;
        assert!(snapshot(&bad).is_none());
        bad.push(0);
        seal(&mut bad);
        assert!(snapshot(&bad).is_none());
        assert!(snapshot(&save(&t, 1, &[item(b"oba ", 4), item(b"ob4 ", 4)])).is_none());
        let mut blank = image;
        blank[136..147].fill(0xff);
        seal(&mut blank);
        assert!(snapshot(&blank).is_none());
    }

    #[test]
    fn exact_primary_codes_survive_aliases_and_missing_hand_components() {
        let t = fixture(8).unwrap();
        let upload = save(&t, 1, &[]);
        for code in [b"oba ", b"ob4 "] {
            let b = save(
                &t,
                1,
                &[item(b"uit ", 5), item(code, 4), item(b"utp ", 3), item(b"uap ", 1)],
            );
            let decoded = d2_save::character::read(&b, &t.columns).unwrap();
            assert!(decoded.d2r.is_none() && decoded.trailing.is_empty());
            assert_eq!(decoded.items.player[1].item.code, *code);
            let worn = confirm(&upload, &b, &success(), &b, &t).unwrap();
            assert_eq!(
                worn,
                vec![
                    ("uap".into(), "head".into()),
                    ("utp".into(), "tors".into()),
                    (std::str::from_utf8(code).unwrap().trim().into(), "rarm".into()),
                    ("uit".into(), "larm".into()),
                ]
            );
        }
        for (class, code, body, slot, component, name) in [
            (3, b"pa9 ", 5, 7, 0x5d, "larm"),
            (5, b"dra ", 1, 0, 0x56, "head"),
            (1, b"uit ", 5, 10, 0x60, "larm"),
        ] {
            let mut b = save(&t, class, &[item(code, body)]);
            b[141] = 0xff;
            b[136 + slot] = component;
            seal(&mut b);
            assert_eq!(
                read(&b, &t).unwrap(),
                vec![(std::str::from_utf8(code).unwrap().trim().to_owned(), name.to_owned())]
            );
        }
    }

    #[test]
    fn ignores_inventory_switch_sockets_corpse_mercenary_and_golem() {
        let t = fixture(8).unwrap();
        let alt = item(b"ob4 ", 11);
        let mut stored = item(b"ob4 ", 0);
        stored.mode = MODE_STORED;
        stored.page = 1;
        let mut active = item(b"oba ", 4);
        active.flags |= ItemFlags::SOCKETED;
        let ext = active.ext.as_mut().unwrap();
        ext.sockets = Some(1);
        ext.n_socketed = 1;
        let mut child = item(b"r01 ", 0);
        child.flags = ItemFlags::COMPACT_SAVE | ItemFlags::IDENTIFIED;
        child.mode = MODE_SOCKETED;
        child.ext = None;
        active.socketed.push(child);
        let mut b = save(&t, 1, &[alt, stored, active]);
        b.truncate(b.len() - 9);
        b[0xaf + 4] = 1;
        b.extend_from_slice(b"JM\x01\0");
        b.extend_from_slice(&[0; 12]);
        for prefix in [b"JM\x01\0".as_slice(), b"jfJM\x01\0", b"kf\x01"] {
            b.extend_from_slice(prefix);
            write_item(&mut b, &item(b"ob4 ", 4), &TablesData(&t.columns)).unwrap();
        }
        seal(&mut b);
        assert_eq!(read(&b, &t).unwrap(), vec![("oba".to_owned(), "rarm".to_owned())]);
    }

    #[test]
    fn rejects_conflicts_disabled_wrong_body_and_wrong_class() {
        let t = fixture(8).unwrap();
        for items in [
            vec![],
            vec![item(b"oba ", 11)],
            vec![item(b"uit ", 1)],
            vec![item(b"pa9 ", 5)],
            vec![item(b"oba ", 4), item(b"ob4 ", 4)],
        ] {
            assert!(read(&save(&t, 1, &items), &t).is_none());
        }
        for flag in [
            ItemFlags::BROKEN,
            ItemFlags::DELETED,
            ItemFlags::NO_EQUIP,
            ItemFlags::SWITCH_OUT,
        ] {
            let mut it = item(b"oba ", 4);
            it.flags |= flag;
            assert!(read(&save(&t, 1, &[it]), &t).is_none());
        }
        let mut invalid_socket = item(b"oba ", 4);
        invalid_socket.flags |= ItemFlags::SOCKETED;
        let ext = invalid_socket.ext.as_mut().unwrap();
        ext.sockets = Some(1);
        ext.n_socketed = 1;
        invalid_socket.socketed.push(item(b"uit ", 5));
        assert!(read(&save(&t, 1, &[invalid_socket]), &t).is_none());
        let mut broken = item(b"oba ", 4);
        broken.ext.as_mut().unwrap().cur_dur = Some(0);
        assert!(read(&save(&t, 1, &[broken]), &t).is_none());
    }

    #[test]
    fn refuses_incomplete_resealed_or_misdirected_returns() {
        let t = fixture(8).unwrap();
        let b = save(&t, 1, &[item(b"oba ", 4)]);
        for n in STATS_OFFSET..b.len() {
            let mut short = b[..n].to_vec();
            seal(&mut short);
            assert!(read(&short, &t).is_none(), "accepted prefix length {n}");
        }
        for offset in [
            0,
            4,
            16,
            25,
            42,
            43,
            335,
            343,
            633,
            713,
            STATS_OFFSET,
            STATS_OFFSET + 6,
            b.len() - 5,
            b.len() - 1,
        ] {
            let mut bad = b.clone();
            bad[offset] ^= 1;
            seal(&mut bad);
            assert!(read(&bad, &t).is_none(), "accepted corruption at {offset}");
        }
        let mut native = b.clone();
        native[4..8].copy_from_slice(&105u32.to_le_bytes());
        seal(&mut native);
        assert!(read(&native, &t).is_none());
        let mut bad_level = b.clone();
        bad_level[43] = 2;
        seal(&mut bad_level);
        assert!(read(&bad_level, &t).is_none());
        let mut extra = b.clone();
        extra.push(0);
        seal(&mut extra);
        assert!(read(&extra, &t).is_none());
        // A matching fixed header alone cannot establish the latest body.
        let mut body = b.clone();
        body[STATS_OFFSET + 8] ^= 1;
        assert!(confirm(&b, &b, &success(), &body, &t).is_none());
        for offset in [20, 36, 40, 44] {
            let mut wrong = b.clone();
            wrong[offset] ^= 4;
            seal(&mut wrong);
            assert!(confirm(&wrong, &b, &success(), &b, &t).is_none());
        }
        let mut changed = b.clone();
        changed[152] ^= 1;
        assert!(read(&changed, &t).is_none());
        seal(&mut changed);
        assert!(confirm(&b, &b, &success(), &changed, &t).is_none());
    }

    #[test]
    fn requires_verified_widths_final_write_and_nonempty_look() {
        assert!(ClassicTables::project(0, [b""; 5]).is_none());
        assert!(fixture(9).is_none());
        let t = fixture(8).unwrap();
        let mut b = save(&t, 1, &[item(b"oba ", 4)]);
        for report in [
            SinkReport {
                ended: false,
                ..success()
            },
            SinkReport {
                after_leave: 0,
                ..success()
            },
            SinkReport {
                written: 0,
                ..success()
            },
            SinkReport {
                errors: vec!["partial".into()],
                ..success()
            },
            SinkReport {
                join_failed: Some((None, "refused".into())),
                ..success()
            },
        ] {
            assert!(confirm(&b, &b, &report, &b, &t).is_none());
        }
        assert!(confirm(&b, &b, &success(), &[], &t).is_none());
        b[136..152].fill(0xff);
        seal(&mut b);
        assert!(confirm(&b, &b, &success(), &b, &t).is_none());
    }
}

#[cfg(all(test, feature = "world"))]
mod installed;
