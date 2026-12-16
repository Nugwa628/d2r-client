//! Item parity steps of the gate route driver (`crate::move_script`, step `Item <op> [args]`): one item, stash,
//! Horadric Cube or belt case through the window's own actions, judged only from the server's answers, and the
//! character snapshot that a second session compares after leaving and rejoining the game. A test driver only.
//!
//! Every op sends one window action on its first tick and then repeats (the route's retry) until the server state
//! shows the expected result or [`OP_TIMEOUT_MS`] passes. Each op logs one line:
//! `items-parity <step>: <op> PASS|FAIL <detail>`.
//!
//! | op | window action | passes when |
//! |---|---|---|
//! | `Drop code` | `DropCarriedItem` of a bag item | the server puts it on the ground |
//! | `PickCursor` / `PickBag` | `PickUpGroundItem` of the last dropped item | it is on the cursor / in the bag or belt |
//! | `CursorEquip loc` | `PlaceCursorItem` onto body location `loc` | the item is worn there |
//! | `CursorBag` | `PlaceCursorItem` into a free bag cell | the cursor item is in the bag |
//! | `Unequip loc` | `MoveItem` of the worn item into a free bag cell | it is in the bag |
//! | `Equip code loc` | `MoveItem` of a bag item onto body location `loc` | it is worn there |
//! | `Swap` | `SelectWeaponSet` of the other set | the server confirms the other set |
//! | `BeltUse slot` | `UseBelt` | the belt item of that slot is gone or replaced |
//! | `BeltFill code` | `StoredToBelt` of a bag item | it is in the belt |
//! | `ToStash code` / `FromStash code` | `MoveStashItem` | it is in the stash / bag |
//! | `Deposit n` / `Withdraw n` | `StashDeposit` / `StashWithdraw` | carried and banked gold moved by `n` |
//! | `CubeOpen` | `UseItem` of the Cube | the server opened it |
//! | `ToCube code` / `FromCube code` | `MoveCubeItem` | it is in the Cube / bag |
//! | `Transmute code` | `CubeTransmute` | the Cube holds `code` and nothing else |
//! | `CubeClose` | `CloseCube` | the Cube is closed |
//! | `Quests` | `RequestQuestData` | the quest log status arrived |
//! | `Save` / `Compare` | none | the snapshot file is written / matches the saved one |

use std::collections::BTreeMap;

/// The longest an op waits for its server answer.
pub const OP_TIMEOUT_MS: u64 = 12_000;
/// `D2R_ITEM_PARITY_SNAPSHOT=<file>`: where `Save` writes and `Compare` reads the character snapshot.
pub const SNAPSHOT_ENV: &str = "D2R_ITEM_PARITY_SNAPSHOT";

/// An item code of up to four bytes, kept `Copy` for the route step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Code(pub [u8; 4]);

impl Code {
    pub fn parse(s: &str) -> Option<Self> {
        let b = s.as_bytes();
        if b.is_empty() || b.len() > 4 || !b.iter().all(u8::is_ascii_alphanumeric) {
            return None;
        }
        let mut c = [b' '; 4];
        c[..b.len()].copy_from_slice(b);
        Some(Self(c))
    }

    pub fn as_str(&self) -> &str {
        std::str::from_utf8(&self.0).unwrap_or("").trim_end()
    }

    pub fn matches(&self, code: &str) -> bool {
        self.as_str() == code.trim_end()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ItemOp {
    Drop(Code),
    PickCursor,
    PickBag,
    PickGround(Code),
    BagToCursor(Code),
    SlotClick,
    SlotAccept,
    UseBag(Code),
    Identify(Code),
    CursorEquip(u8),
    CursorBag,
    Unequip(u8),
    Equip(Code, u8),
    Swap,
    BeltUse(u8),
    BeltFill(Code),
    ToStash(Code),
    FromStash(Code),
    Deposit(u32),
    Withdraw(u32),
    CubeOpen,
    ToCube(Code),
    FromCube(Code),
    Transmute(Code),
    CubeClose,
    Quests,
    Save,
    Compare,
}

impl ItemOp {
    /// `args`: the words after `Item`.
    pub fn parse(args: &[&str]) -> Result<Self, String> {
        let (op, rest) = args.split_first().ok_or("Item needs an op")?;
        let want = |k: usize| if rest.len() == k { Ok(()) } else { Err(format!("Item {op} takes {k} arguments")) };
        let code = |i: usize| rest.get(i).and_then(|s| Code::parse(s)).ok_or(format!("Item {op}: bad item code"));
        let num = |i: usize| rest.get(i).and_then(|s| s.parse::<u32>().ok()).ok_or(format!("Item {op}: bad number"));
        let loc = |i: usize| num(i).and_then(|n| u8::try_from(n).ok().filter(|l| (1..=12).contains(l)).ok_or(format!("Item {op}: body location 1..12")));
        Ok(match *op {
            "Drop" => { want(1)?; Self::Drop(code(0)?) }
            "PickCursor" => { want(0)?; Self::PickCursor }
            "PickBag" => { want(0)?; Self::PickBag }
            "PickGround" => { want(1)?; Self::PickGround(code(0)?) }
            "BagToCursor" => { want(1)?; Self::BagToCursor(code(0)?) }
            "SlotClick" => { want(0)?; Self::SlotClick }
            "SlotAccept" => { want(0)?; Self::SlotAccept }
            "UseBag" => { want(1)?; Self::UseBag(code(0)?) }
            "Identify" => { want(1)?; Self::Identify(code(0)?) }
            "CursorEquip" => { want(1)?; Self::CursorEquip(loc(0)?) }
            "CursorBag" => { want(0)?; Self::CursorBag }
            "Unequip" => { want(1)?; Self::Unequip(loc(0)?) }
            "Equip" => { want(2)?; Self::Equip(code(0)?, loc(1)?) }
            "Swap" => { want(0)?; Self::Swap }
            "BeltUse" => { want(1)?; Self::BeltUse(u8::try_from(num(0)?).map_err(|_| "Item BeltUse: slot".to_string())?) }
            "BeltFill" => { want(1)?; Self::BeltFill(code(0)?) }
            "ToStash" => { want(1)?; Self::ToStash(code(0)?) }
            "FromStash" => { want(1)?; Self::FromStash(code(0)?) }
            "Deposit" => { want(1)?; Self::Deposit(num(0)?) }
            "Withdraw" => { want(1)?; Self::Withdraw(num(0)?) }
            "CubeOpen" => { want(0)?; Self::CubeOpen }
            "ToCube" => { want(1)?; Self::ToCube(code(0)?) }
            "FromCube" => { want(1)?; Self::FromCube(code(0)?) }
            "Transmute" => { want(1)?; Self::Transmute(code(0)?) }
            "CubeClose" => { want(0)?; Self::CubeClose }
            "Quests" => { want(0)?; Self::Quests }
            "Save" => { want(0)?; Self::Save }
            "Compare" => { want(0)?; Self::Compare }
            other => return Err(format!("unknown Item op {other}")),
        })
    }
}

/// What a running op waits for (kept between its ticks in `MoveScript::item_parity`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Expect {
    /// The item `id` reaches this place class.
    At { id: u32, place: PlaceClass },
    /// The item `id` is worn at body location `loc`.
    Worn { id: u32, loc: u8 },
    /// The confirmed weapon set is the second (`true`) or the first.
    Set(bool),
    /// The belt slot no longer holds the item `id`.
    BeltGone { slot: u8, id: u32 },
    /// Carried gold (stat 14) and banked gold (stat 15) reach these values.
    Gold { carried: u32, banked: u32 },
    CubeOpen,
    CubeClosed,
    /// The Cube holds one item of this code and nothing else.
    CubeOutput(Code),
    /// The quest log status changes from this revision.
    Quests(u32),
    /// The identify targeting cursor is armed on item `id`.
    Targeting(u32),
    /// The bag item `id` is confirmed identified.
    Identified(u32),
    /// The Horadric Orifice item slot holds an item (`placed == true`) or closed after submit (`placed == false`).
    SlotState { placed: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlaceClass {
    Ground,
    Cursor,
    Bag,
    BagOrBelt,
    Belt,
    Stash,
    Cube,
}

/// The running op: its step name, when it was sent and what it waits for.
#[derive(Clone, Debug, Default)]
pub struct Pending {
    pub running: Option<(&'static str, u64, Expect)>,
    /// The last item a `Drop` op put on the ground (for `PickCursor` / `PickBag`).
    pub dropped: Option<u32>,
}

/// One snapshot of the character as this session's server messages describe it: items (code and place class with
/// cell or slot; ids differ between sessions), base attributes, skills, quest record and log status, waypoint history.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    pub lines: Vec<String>,
}

/// Attributes that change by themselves between sessions (current life, mana and stamina).
pub const VOLATILE_ATTRIBUTES: [u16; 3] = [6, 8, 10];

impl Snapshot {
    pub fn build(
        items: impl IntoIterator<Item = String>,
        attributes: &BTreeMap<u16, u32>,
        skills: impl IntoIterator<Item = (u16, u8)>,
        quest_record: Option<&[u8]>,
        quest_log: Option<String>,
        waypoints: Option<String>,
    ) -> Self {
        let mut lines: Vec<String> = items.into_iter().map(|i| format!("item {i}")).collect();
        lines.sort();
        for (id, v) in attributes {
            if !VOLATILE_ATTRIBUTES.contains(id) {
                lines.push(format!("attr {id} {v}"));
            }
        }
        let mut skills: Vec<_> = skills.into_iter().filter(|s| s.1 > 0).collect();
        skills.sort();
        lines.extend(skills.into_iter().map(|(id, hard)| format!("skill {id} {hard}")));
        if let Some(q) = quest_record {
            lines.push(format!("quests {}", q.iter().map(|b| format!("{b:02x}")).collect::<String>()));
        }
        if let Some(q) = quest_log {
            lines.push(format!("questlog {q}"));
        }
        if let Some(w) = waypoints {
            lines.push(format!("waypoints {w}"));
        }
        Self { lines }
    }

    pub fn to_text(&self) -> String {
        self.lines.iter().map(|l| format!("{l}\n")).collect()
    }

    pub fn from_text(text: &str) -> Self {
        Self { lines: text.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_string).collect() }
    }

    /// The differences of `now` against this saved snapshot (`-` saved only, `+` now only). A section missing from
    /// either side (no quest record or waypoint menu yet) is reported as missing, not as equal.
    pub fn diff(&self, now: &Snapshot) -> Vec<String> {
        fn count(s: &Snapshot) -> BTreeMap<&str, i32> {
            let mut m = BTreeMap::new();
            for l in &s.lines {
                *m.entry(l.as_str()).or_default() += 1;
            }
            m
        }
        let (a, b) = (count(self), count(now));
        let mut out = Vec::new();
        for (l, n) in &a {
            for _ in 0..n.saturating_sub(*b.get(l).unwrap_or(&0)) {
                out.push(format!("- {l}"));
            }
        }
        for (l, n) in &b {
            for _ in 0..n.saturating_sub(*a.get(l).unwrap_or(&0)) {
                out.push(format!("+ {l}"));
            }
        }
        for section in ["quests ", "questlog ", "waypoints "] {
            let has = |s: &Snapshot| s.lines.iter().any(|l| l.starts_with(section));
            if !has(self) || !has(now) {
                out.push(format!("? {}missing (saved {}, now {})", section, has(self), has(now)));
            }
        }
        out
    }
}

/// The first free top-left cell of a `w` x `h` item in a `grid` whose occupied cells are `taken` (cell, size).
pub fn free_cell(grid: [u8; 2], taken: impl IntoIterator<Item = ([u8; 2], [u8; 2])>, size: [u8; 2]) -> Option<(u8, u8)> {
    let (gw, gh) = (usize::from(grid[0]), usize::from(grid[1]));
    let (w, h) = (usize::from(size[0].max(1)), usize::from(size[1].max(1)));
    let mut occ = vec![false; gw * gh];
    for (at, sz) in taken {
        for dy in 0..usize::from(sz[1].max(1)) {
            for dx in 0..usize::from(sz[0].max(1)) {
                let (x, y) = (usize::from(at[0]) + dx, usize::from(at[1]) + dy);
                if x < gw && y < gh {
                    occ[y * gw + x] = true;
                }
            }
        }
    }
    if w > gw || h > gh {
        return None;
    }
    // Column-major from the top left, as the original's auto-placement searches.
    (0..=gw - w).find_map(|x| (0..=gh - h).find(|&y| (0..h).all(|dy| (0..w).all(|dx| !occ[(y + dy) * gw + x + dx]))).map(|y| (x as u8, y as u8)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn item_ops_parse_with_their_arguments() {
        assert_eq!(ItemOp::parse(&["Drop", "crs"]), Ok(ItemOp::Drop(Code::parse("crs").unwrap())));
        assert_eq!(ItemOp::parse(&["PickGround", "cjw"]), Ok(ItemOp::PickGround(Code::parse("cjw").unwrap())));
        assert_eq!(ItemOp::parse(&["UseBag", "ibk"]), Ok(ItemOp::UseBag(Code::parse("ibk").unwrap())));
        assert_eq!(ItemOp::parse(&["Identify", "cjw"]), Ok(ItemOp::Identify(Code::parse("cjw").unwrap())));
        assert_eq!(ItemOp::parse(&["Equip", "skp", "1"]), Ok(ItemOp::Equip(Code::parse("skp").unwrap(), 1)));
        assert_eq!(ItemOp::parse(&["Deposit", "10000"]), Ok(ItemOp::Deposit(10000)));
        assert_eq!(ItemOp::parse(&["BeltUse", "0"]), Ok(ItemOp::BeltUse(0)));
        assert!(ItemOp::parse(&["Equip", "skp", "13"]).is_err());
        assert!(ItemOp::parse(&["Drop"]).is_err());
        assert!(ItemOp::parse(&["Drop", "toolong"]).is_err());
        assert!(ItemOp::parse(&["Nope"]).is_err());
        assert_eq!(Code::parse("gcv").unwrap().as_str(), "gcv");
        assert!(Code::parse("gcv").unwrap().matches("gcv "));
    }

    #[test]
    fn snapshot_round_trips_and_ignores_current_vitals() {
        let mut attrs = BTreeMap::new();
        attrs.insert(6u16, 100u32 << 8);
        attrs.insert(14, 40000);
        attrs.insert(15, 105000);
        let a = Snapshot::build(["crs bag 0 0".to_string(), "hp1 belt 1".into()], &attrs, [(36, 20), (37, 0)], Some(&[1, 2]), Some("log".into()), Some("1,2".into()));
        assert_eq!(Snapshot::from_text(&a.to_text()), a);
        attrs.insert(6, 50 << 8);
        let b = Snapshot::build(["hp1 belt 1".to_string(), "crs bag 0 0".into()], &attrs, [(36, 20)], Some(&[1, 2]), Some("log".into()), Some("1,2".into()));
        assert!(a.diff(&b).is_empty(), "{:?}", a.diff(&b));
    }

    #[test]
    fn snapshot_diff_names_moved_items_gold_and_missing_sections() {
        let mut attrs = BTreeMap::new();
        attrs.insert(14u16, 40000u32);
        let a = Snapshot::build(["rin stash 0 0".to_string()], &attrs, [], Some(&[1]), None, Some("1".into()));
        attrs.insert(14, 39000);
        let b = Snapshot::build(["rin bag 0 0".to_string()], &attrs, [], Some(&[1]), None, Some("1".into()));
        let d = a.diff(&b);
        assert!(d.contains(&"- item rin stash 0 0".to_string()), "{d:?}");
        assert!(d.contains(&"+ item rin bag 0 0".to_string()), "{d:?}");
        assert!(d.contains(&"- attr 14 40000".to_string()), "{d:?}");
        assert!(d.contains(&"+ attr 14 39000".to_string()), "{d:?}");
        assert!(d.iter().any(|l| l.starts_with("? questlog missing")), "{d:?}");
    }

    #[test]
    fn free_cell_searches_columns_first_and_respects_the_grid() {
        assert_eq!(free_cell([10, 4], [], [2, 3]), Some((0, 0)));
        assert_eq!(free_cell([10, 4], [([0, 0], [2, 3])], [1, 1]), Some((0, 3)));
        assert_eq!(free_cell([10, 4], [([0, 0], [2, 3])], [2, 2]), Some((2, 0)));
        assert_eq!(free_cell([3, 4], [([0, 0], [3, 4])], [1, 1]), None);
        assert_eq!(free_cell([3, 4], [], [4, 1]), None);
    }
}
