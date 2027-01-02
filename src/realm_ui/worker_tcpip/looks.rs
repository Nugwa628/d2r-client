//! Local save previews use the same eleven slots as the realm character statstring.
use std::io::Read;

use super::super::Look;
use super::offline_roster::create_scan::open_file;
use super::LocalCharacter;

type Equipment = ([u8; 11], [u8; 11]);

pub(super) fn look(save: &LocalCharacter) -> Look {
    if crate::ruleset::d2r() {
        return native_look(save);
    }
    recovered_look(save, preview(save))
}

// Preserve the same generation fence as the original return path. The
// caller restores the rows before resolving any look or consuming a receipt.
pub(super) struct ReturnScan<'a> {
    saves: Vec<LocalCharacter>,
    finished: Option<&'a super::OpenRun>,
    #[cfg(d2r_world_host)]
    headers: Vec<Option<Vec<u8>>>,
}

impl<'a> ReturnScan<'a> {
    pub(super) fn new(source: &super::Saves, finished: Option<&'a super::OpenRun>) -> Self {
        #[cfg(d2r_world_host)]
        if !crate::ruleset::d2r() && finished.is_some_and(|run| run.selected.native_edition.is_none()) {
            let dirs = match source {
                super::Saves::Nearby => None,
                super::Saves::In(dirs) => Some(dirs.as_slice()),
            };
            let (saves, headers) = super::offline_roster::classic_entry(dirs).into_iter().unzip();
            return Self {
                saves,
                finished,
                headers,
            };
        }
        Self {
            saves: source.read(),
            finished,
            #[cfg(d2r_world_host)]
            headers: Vec::new(),
        }
    }

    pub(super) fn saves(&self) -> &[LocalCharacter] {
        &self.saves
    }

    pub(super) fn resolve(self, previous: &[LocalCharacter]) -> (Vec<LocalCharacter>, Vec<Look>) {
        #[cfg(d2r_world_host)]
        if let Some(run) = self.finished
            && !self.headers.is_empty()
        {
            let selected = &run.selected;
            // Do not turn a missing, substituted or ambiguous selected save
            // into a peer. A matching row may legitimately have gained levels.
            let exact = self.saves.iter().position(|save| {
                super::same_character(selected, save) && selected.path.as_os_str() == save.path.as_os_str()
            });
            let Some(index) = exact.filter(|&i| self.headers[i].is_some()) else {
                let looks = super::local_looks(&self.saves);
                return (self.saves, looks);
            };
            // Look up peers by the original path so roster reordering is harmless.
            // Recompute inventory even if every visible field is unchanged.
            let by_path: std::collections::BTreeMap<_, _> =
                previous.iter().map(|old| (old.path.as_os_str(), old)).collect();
            let looks = self
                .saves
                .iter()
                .zip(self.headers)
                .enumerate()
                .map(|(i, (save, head))| {
                    if i == index {
                        // This branch is terminal even when the receipt is absent,
                        // rejected or spent. Never try the disk decoder afterwards.
                        let Some(head) = head else { return listed_look(save, None) };
                        return returned_look_for(save, &run.sink, Some(&head));
                    }
                    if let Some(head) = head
                        && unchanged_peer(by_path.get(save.path.as_os_str()).copied(), selected, save)
                    {
                        return entry_look(save, &head);
                    }
                    look(save)
                })
                .collect();
            return (self.saves, looks);
        }

        #[cfg(not(d2r_world_host))]
        let _ = previous;
        let looks = super::returned_looks(&self.saves, self.finished);
        (self.saves, looks)
    }
}

#[cfg(any(test, d2r_world_host))]
fn unchanged_peer(previous: Option<&LocalCharacter>, selected: &LocalCharacter, save: &LocalCharacter) -> bool {
    save.native_edition.is_none()
        && !save.path.as_os_str().is_empty()
        && save.path != selected.path
        && save.row.name.to_lowercase() != selected.row.name.to_lowercase()
        && previous == Some(save)
}

// Compare the entire listed header, including the checksum. Continue on
// that same handle for the body. Never use this for a failed Leave.
#[cfg(d2r_world_host)]
pub(super) fn entry_look(save: &LocalCharacter, listed: &[u8]) -> Look {
    let Some((mut file, _pins)) = super::offline_roster::snapshot_file(&save.path) else {
        return listed_look(save, None);
    };
    let Ok(meta) = file.metadata() else {
        return listed_look(save, None);
    };
    entry_from_reader(save, &mut file, meta.len(), listed, crate::open_game::snapshot_worn)
}

#[cfg(any(test, d2r_world_host))]
fn entry_from_reader(
    save: &LocalCharacter,
    mut file: impl Read,
    size: u64,
    listed: &[u8],
    decode: impl FnOnce(&[u8]) -> Option<Vec<(String, String)>>,
) -> Look {
    let mut head = [0; d2_save::save_header::HEADER_LEN];
    if file.read_exact(&mut head).is_err() || head.as_slice() != listed {
        return listed_look(save, None);
    }
    entry_image(save, file, size, &head, decode)
}

#[cfg(any(test, d2r_world_host))]
fn entry_image(
    save: &LocalCharacter,
    tail: impl Read,
    size: u64,
    header: &[u8],
    decode: impl FnOnce(&[u8]) -> Option<Vec<(String, String)>>,
) -> Look {
    use d2_save::save_header::HEADER_LEN;
    if save.native_edition.is_some() || header.len() != HEADER_LEN {
        return listed_look(save, None);
    }
    let mut row = recovered_look(save, read_preview(save, header, size, false));
    if !(765..u64::from(d2_gs::open_game::UPLOAD_LIMIT)).contains(&size) || !has_item_component(&row) {
        return row;
    }
    let mut bytes = Vec::with_capacity(size as usize);
    bytes.extend_from_slice(header);
    if tail.take(size + 1 - HEADER_LEN as u64).read_to_end(&mut bytes).is_ok() && bytes.len() as u64 == size {
        row.worn = decode(&bytes).unwrap_or_default();
    }
    row
}

fn has_item_component(row: &Look) -> bool {
    [0, 5, 6, 7, 10]
        .into_iter()
        .any(|i| !matches!(row.appearance[i], 0 | 0xff))
}

// Only the matching post-leave row may use the retired sink. Read the
// bounded rescan image once so a same-header replacement cannot combine
// the old worn items with a different preview.
pub(super) fn returned_look(save: &LocalCharacter, sink: &super::SaveSink) -> Look {
    returned_look_for(save, sink, None)
}

fn returned_look_for(save: &LocalCharacter, sink: &super::SaveSink, listed: Option<&[u8]>) -> Look {
    if save.path.as_os_str().is_empty() || !plain_save(&save.path) {
        return listed_look(save, None);
    }
    let Ok(file) = open_file(&save.path) else {
        return listed_look(save, None);
    };
    let Ok(meta) = file.metadata() else {
        return listed_look(save, None);
    };
    let confirm = |bytes: &[u8]| sink.confirmed_worn(&save.path, &save.row.name, save.row.class, bytes);
    match listed {
        Some(head) => listed_return_image(save, file, meta.len(), head, confirm),
        None if crate::ruleset::d2r() => native_look_from_reader(save, file, meta.len()),
        None => returned_image(save, file, meta.len(), false, confirm),
    }
}

// A final receipt can match the reopened file even when enumeration saw
// another image. Bind the preview and receipt to the entire listed header.
fn listed_return_image(
    save: &LocalCharacter,
    mut input: impl Read,
    size: u64,
    listed: &[u8],
    confirm: impl FnOnce(&[u8]) -> Vec<(String, String)>,
) -> Look {
    let mut head = [0; d2_save::save_header::HEADER_LEN];
    if save.native_edition.is_some() || input.read_exact(&mut head).is_err() || head.as_slice() != listed {
        return listed_look(save, None);
    }
    // Feed the verified prefix and the rest of this handle to the same
    // bounded reader. Even the oversized fallback reads the header just once.
    returned_image(save, head.as_slice().chain(input), size, false, confirm)
}

fn returned_image(
    save: &LocalCharacter,
    input: impl Read,
    size: u64,
    native: bool,
    confirm: impl FnOnce(&[u8]) -> Vec<(String, String)>,
) -> Look {
    // The return inventory decoder accepts classic saves only. Keep the usual
    // fixed header read for native characters and oversized classic files.
    if native || size >= d2_gs::open_game::UPLOAD_LIMIT as u64 {
        return recovered_look(save, read_preview(save, input, size, native));
    }
    let mut bytes = Vec::with_capacity(size as usize);
    if input.take(size + 1).read_to_end(&mut bytes).is_err() || bytes.len() as u64 != size {
        return listed_look(save, None);
    }
    let mut row = recovered_look(save, read_preview(save, bytes.as_slice(), size, native));
    // Include the Necromancer trophy even when the ordinary hand slots are empty.
    if has_item_component(&row) {
        row.worn = confirm(&bytes);
    }
    row
}

// Both save formats pass through the same per-character recovery before
// the stage collects all heroes. Keep the listed row even on a bad item.
fn recovered_look(save: &LocalCharacter, data: Option<Equipment>) -> Look {
    #[cfg(feature = "world")]
    let data = data.filter(|(gfx, _)| {
        if let Err(error) = installed::validate(save.row.class, gfx) {
            eprintln!("offline roster: class {} preview ignored: {error}", save.row.class);
            return false;
        }
        true
    });
    listed_look(save, data)
}

fn listed_look(save: &LocalCharacter, equipment: Option<Equipment>) -> Look {
    let (appearance, colors) = equipment.unwrap_or(([0xff; 11], [0xff; 11]));
    Look {
        name: save.row.name.clone(),
        class: save.row.class,
        appearance,
        colors,
        worn: Vec::new(),
        native_terror: save.terror_difficulties(),
        // A save's difficulty and town are not a server-confirmed act.
        confirmed_act: None,
    }
}

fn preview(save: &LocalCharacter) -> Option<Equipment> {
    let native = crate::ruleset::d2r();
    if save.path.as_os_str().is_empty() || !plain_save(&save.path) {
        return None;
    }
    // LocalCharacter carries no save bytes. Reopen only for a bounded header
    // read, never to interpret inventory or choose a different character.
    let file = open_file(&save.path).ok()?;
    let size = file.metadata().ok()?.len();
    read_preview(save, file, size, native)
}

fn native_look(save: &LocalCharacter) -> Look {
    if save.path.as_os_str().is_empty() || !plain_save(&save.path) {
        return listed_look(save, None);
    }
    let Ok(file) = open_file(&save.path) else {
        return listed_look(save, None);
    };
    let Ok(meta) = file.metadata() else {
        return listed_look(save, None);
    };
    native_look_from_reader(save, file, meta.len())
}

// Native v105 saves created locally or checkpointed by the game server update the
// item section without rewriting header.component. Read the bounded save image once,
// validate its 403-byte header, and derive active equipment from the parsed item list
// when installed tables are available, falling back to the validated header otherwise.
fn native_look_from_reader(save: &LocalCharacter, input: impl Read, size: u64) -> Look {
    if size <= 833 || size >= u64::from(d2_gs::open_game::D2R_UPLOAD_LIMIT) {
        return listed_look(save, None);
    }
    #[cfg(not(feature = "world"))]
    {
        return recovered_look(save, read_preview(save, input, size, true));
    }
    #[cfg(feature = "world")]
    {
        let mut bytes = Vec::with_capacity(size as usize);
        if input.take(size + 1).read_to_end(&mut bytes).is_err() || bytes.len() as u64 != size {
            return listed_look(save, None);
        }
        let Some(header_eq) = read_preview(save, bytes.as_slice(), size, true) else {
            return listed_look(save, None);
        };
        if let Some((equipment, worn)) =
            installed::native_worn_equipment(save.row.class, save.native_edition, &bytes, header_eq)
        {
            let mut row = listed_look(save, Some(equipment));
            row.worn = worn;
            return row;
        }
        recovered_look(save, Some(header_eq))
    }
}

// The listed copy or one of its parents may have become a link since
// enumeration. Check parents first, including Windows directory junctions.
fn plain_save(path: &std::path::Path) -> bool {
    #[cfg(target_os = "macos")]
    let rewritten = crate::unix_fs_compat::macos_system_prefix(path);
    #[cfg(target_os = "macos")]
    let path = rewritten.as_path();
    if path
        .components()
        .any(|c| c == std::path::Component::ParentDir)
    {
        return false;
    }
    let parts: Vec<_> = path
        .ancestors()
        .filter(|p| !p.as_os_str().is_empty())
        .collect();
    for part in parts.into_iter().rev() {
        let Ok(meta) = std::fs::symlink_metadata(part) else {
            return false;
        };
        if (part == path && !meta.is_file()) || (part != path && !meta.is_dir()) {
            return false;
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
            if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                return false;
            }
        }
    }
    true
}

fn read_preview(
    save: &LocalCharacter,
    input: impl Read,
    size: u64,
    native: bool,
) -> Option<Equipment> {
    let profile = if native {
        crate::native_profile::data_profile()
    } else {
        d2_tables::DataProfile::Legacy114d
    };
    read_preview_for(save, input, size, native, profile)
}

fn read_preview_for(
    save: &LocalCharacter,
    mut input: impl Read,
    size: u64,
    native: bool,
    profile: d2_tables::DataProfile,
) -> Option<Equipment> {
    use d2_save::d2r::{LAST_CLASSIC_CLASS, game_version};
    use d2_save::layout::{d2r_head, head};

    let row = &save.row;
    let name = row.name.as_bytes();
    if !(1..=15).contains(&name.len())
        || row.name.chars().any(char::is_control)
        || !(1..=profile.max_character_level()).contains(&row.level)
    {
        return None;
    }

    let (components, transforms) = if native {
        // v105 has a 403-byte header, 430 bytes of fixed sections and a body.
        // Full-save validation belongs to roster discovery and the join.
        if size <= 833 || size >= u64::from(d2_gs::open_game::D2R_UPLOAD_LIMIT) {
            return None;
        }
        let mut bytes = [0; 403];
        input.read_exact(&mut bytes).ok()?;
        let h = d2r_head::Header::read(
            &mut d2r_head::Reader::new(&bytes),
            &d2r_head::Params::default(),
        )
        .ok()?;
        let d2r_head::HeaderLadder::LadderV104(ladder) = h.ladder else {
            return None;
        };
        let expansion = match ladder.game_version {
            game_version::CLASSIC if h.class <= 4 => false,
            game_version::EXPANSION if h.class <= LAST_CLASSIC_CLASS => true,
            game_version::WARLOCK if h.class <= 7 => true,
            _ => return None,
        };
        let hardcore = h.status & 0x04 != 0;
        if h.version != crate::ruleset::save_version_for(profile)
            || u64::from(h.size) != size
            || h.class != row.class
            || h.level != row.level
            || save.native_edition != Some(ladder.game_version)
            || save.native_birth != Some(h.create_time)
            || expansion != row.expansion
            || hardcore != row.hardcore
            || (hardcore && h.status & 0x08 != 0) != row.dead
            || (h.status & 0x40 != 0) != row.ladder
            || h.progression & 0x1f != save.progression
            || h.preview_name.strip_prefix(name)?.iter().any(|&b| b != 0)
        {
            return None;
        }
        (h.component, h.comp_color)
    } else {
        if size < 765 {
            return None;
        }
        let mut bytes = [0; d2_save::save_header::HEADER_LEN];
        input.read_exact(&mut bytes).ok()?;
        let h =
            head::Header::read(&mut head::Reader::new(&bytes), &head::Params::default()).ok()?;
        if h.version != d2_save::save_header::VERSION
            || u64::from(h.size) != size
            || h.class > LAST_CLASSIC_CLASS
            || h.class != row.class
            || h.level != row.level
            || h.name.split(|&b| b == 0).next()? != name
        {
            return None;
        }
        (h.component, h.comp_color)
    };

    // The stage consumes eleven statstring slots from each 16-byte vector.
    // The four typed preview items are separate records, not slot indices.
    let appearance = *components.first_chunk::<11>()?;
    let colors = *transforms.first_chunk::<11>()?;
    // Invalid armor tiers would fail the entire stage in decode_appearance.
    if [1usize, 2, 3, 4, 8, 9]
        .into_iter()
        .any(|i| !matches!(appearance[i], 0..=3 | 0xff))
    {
        return None;
    }
    Some((appearance, colors))
}

// Only the 3D client depends on the stage decoder. Keep the realm's own
// statstrings outside this local-file recovery path.
#[cfg(feature = "world")]
mod installed {
    use std::sync::OnceLock;

    use d2r_assets::source::ExtractedFolder;
    use d2r_render::frontend_hero::gfx::{
        Appearance, HEAD, Items, LEFT_HAND, RIGHT_HAND, SHIELD, decode_appearance,
        spec_from_appearance, statstring_decode_fix_on,
    };
    use d2r_render::frontend_hero::resolve_heroes;
    use d2r_ui::frontend::stage3d::CLASSES;

    const SLOTS: [(usize, &str); 4] = [
        (HEAD, "helm"),
        (RIGHT_HAND, "weap"),
        (LEFT_HAND, "weap"),
        (SHIELD, "shld"),
    ];

    // The stage collects all heroes into a single Result. Reject an unusable
    // component here, while it can still affect just the save that supplied it.
    fn decode(items: &Items, class: &str, gfx: &[u8; 11]) -> Result<Appearance, String> {
        let decoded = decode_appearance(items, class, gfx)?;
        for (slot, kind) in SLOTS {
            let Some(code) = items.component_code(gfx[slot])? else {
                continue;
            };
            // The decoder accepts armor placeholders in item slots, e.g.
            // the right-hand "lit" token paired with a bow in the left hand.
            if matches!(code, "lit" | "med" | "hvy") && statstring_decode_fix_on() {
                continue;
            }
            if !items.types.is(&items.component_row(code)?.type_code, kind) {
                return Err(format!("item {code} does not belong in component {slot}"));
            }
        }
        Ok(decoded)
    }

    pub(super) fn validate(class: u8, gfx: &[u8; 11]) -> Result<(), String> {
        // Blank previews and tier-only armor need no item lookup. In legacy
        // decoder mode zero is an invalid component, including in armor slots.
        let class = *CLASSES.get(usize::from(class)).ok_or("unknown character class")?;
        if !statstring_decode_fix_on() && gfx[..10].contains(&0) {
            return Err("empty component in legacy decoder mode".into());
        }
        if SLOTS.iter().all(|&(i, _)| matches!(gfx[i], 0 | 0xff)) {
            return Ok(());
        }

        // GameFiles has one active install per process. Cache successful loads
        // only, so a failed read can recover when the roster is refreshed.
        let game = d2r_assets::gamefiles::active().ok_or("no installed game files")?;
        let mut source = ExtractedFolder::new(game.mirror()).map_err(|e| e.to_string())?;
        let items = loaded_items().ok_or("failed to load installed item tables")?;
        let decoded = decode(items, class, gfx)?;
        // A real weapon can still request an animation family this class
        // lacks. Check the stage's CPU resolver only for held items.
        if !decoded.held.is_empty() {
            resolve_heroes(&mut source, &[spec_from_appearance(class, &decoded)])?;
        }
        Ok(())
    }

    pub(super) fn native_save_tables(edition: u8) -> Option<&'static d2_tables::TxtSaveTables> {
        crate::open_game::native_tables_for_edition(edition).ok()
    }

    fn loaded_items() -> Option<&'static Items> {
        static ITEMS: OnceLock<Items> = OnceLock::new();
        if let Some(items) = ITEMS.get() {
            return Some(items);
        }
        let game = d2r_assets::gamefiles::active()?;
        let mut source = ExtractedFolder::new(game.mirror()).ok()?;
        let items = Items::load(&mut source).ok()?;
        Some(ITEMS.get_or_init(|| items))
    }

    pub(super) fn native_worn_equipment(
        class: u8,
        edition: Option<u8>,
        bytes: &[u8],
        header: super::Equipment,
    ) -> Option<(super::Equipment, Vec<(String, String)>)> {
        use d2_items::d2r_item_codec::item_from_d2r;
        use d2_items::item_codec::MODE_EQUIP;
        use d2_items::items::ItemFlags;
        use d2_save::d2r::{D2rSave, game_version};

        let tables = native_save_tables(edition.unwrap_or(game_version::WARLOCK))?;
        let items = loaded_items()?;
        let parsed = D2rSave::parse_native(bytes, tables).ok()?;
        let (rarm_loc, larm_loc) = if parsed.head.header.weapon_switch & 1 != 0 {
            (11u32, 12u32)
        } else {
            (4u32, 5u32)
        };
        let slots: [(u32, &str); 4] = [
            (1, "head"),
            (3, "tors"),
            (rarm_loc, "rarm"),
            (larm_loc, "larm"),
        ];
        let blocked = ItemFlags::DELETED
            | ItemFlags::BROKEN
            | ItemFlags::NO_EQUIP
            | ItemFlags::SWITCH_OUT
            | ItemFlags::COMPACT_SAVE
            | ItemFlags::EAR;
        let mut worn_slots: [Option<(String, String)>; 4] = [const { None }; 4];
        for record in &parsed.items.player.items {
            let Ok((item, _)) = item_from_d2r(&record.item, tables) else {
                continue;
            };
            if item.mode != MODE_EQUIP
                || item.page != 0
                || item.ground.is_some()
                || item.flags & blocked != 0
            {
                continue;
            }
            let Some(index) = slots.iter().position(|&(body, _)| item.body_loc == body) else {
                continue;
            };
            if let Some(ext) = item.ext.as_ref() {
                if ext.quantity == Some(0)
                    || matches!((ext.max_dur, ext.cur_dur), (Some(1..), Some(0)))
                {
                    continue;
                }
            }
            let code = item.code_str();
            if items.row(&code).is_err() {
                continue;
            }
            worn_slots[index].get_or_insert_with(|| (code, slots[index].1.to_owned()));
        }
        let worn: Vec<(String, String)> = worn_slots.into_iter().flatten().collect();
        let derived_gfx = items.worn_components(&worn).ok()?;
        let (header_gfx, header_colors) = header;
        let mut colors = header_colors;
        for i in 0..11 {
            if derived_gfx[i] == 0xff || derived_gfx[i] != header_gfx[i] {
                colors[i] = 0xff;
            }
        }
        if let Err(error) = validate(class, &derived_gfx) {
            eprintln!("offline roster: class {class} native worn preview ignored: {error}");
            return None;
        }
        Some(((derived_gfx, colors), worn))
    }

    #[test]
    fn component_lookups_reject_missing_assets_and_wrong_slots_but_keep_the_bow_marker() {
        let items = Items::from_texts(
            "Code\tEquiv1\tEquiv2\nbow\tweap\t\nhelm\tarmo\t\nshie\tshld\t\n",
            [
                "code\ttype\twclass\nsbw\tbow\tbow\n",
                "code\ttype\ncap\thelm\nbuc\tshie\nhlm\thelm\n",
                "code\ttype\n",
            ],
            "class\tbaseWClass\nAmazon\thth\n",
            br#"[{"sbw":{"asset":"bow"}},{"cap":{"asset":"cap"}},{"buc":{"asset":"buckler"}}]"#,
        )
        .unwrap();
        let index = |code: &str| items.component_index(code).unwrap();
        let mut gfx = [0xff; 11];
        gfx[HEAD] = index("cap");
        gfx[RIGHT_HAND] = 1;
        gfx[LEFT_HAND] = index("sbw");
        gfx[SHIELD] = 0;
        if !statstring_decode_fix_on() {
            assert!(decode(&items, "Amazon", &gfx).is_err());
            gfx[RIGHT_HAND] = 0xff;
            gfx[SHIELD] = 0xff;
        }
        assert_eq!(decode(&items, "Amazon", &gfx).unwrap().family, "bow");
        for (slot, byte) in [
            (HEAD, index("hlm")), // no HD mapping
            (HEAD, index("sbw")),
            (RIGHT_HAND, index("cap")),
            (LEFT_HAND, index("buc")),
            (SHIELD, index("sbw")),
            (LEFT_HAND, 0xfe), // unused in these tables
        ] {
            let mut bad = gfx;
            bad[slot] = byte;
            assert!(decode(&items, "Amazon", &bad).is_err(), "{bad:02x?}");
        }
    }

    #[test]
    fn component_lookups_resolve_alternategfx_without_code_and_misc_collisions() {
        let items = Items::from_texts(
            "Code\tEquiv1\tEquiv2\nswor\tweap\t\nhelm\tarmo\t\namul\tmisc\t\n",
            [
                "code\ttype\talternategfx\twclass\nw01\tswor\tg01\t1hs\nc01\tswor\tktr\t1hs\n",
                "code\ttype\talternategfx\nh01\thelm\thg1\n",
                "code\ttype\nktr\tamul\n",
            ],
            "class\tbaseWClass\nAmazon\thth\n",
            br#"[{"w01":{"asset":"sword/short_sword"}},{"c01":{"asset":"sword/katar"}},{"h01":{"asset":"helmet/cap"}}]"#,
        )
        .unwrap();
        assert!(items.row("g01").is_err());
        assert!(items.row("hg1").is_err());
        assert_eq!(items.row("ktr").unwrap().type_code, "amul");

        let mut gfx = [0xff; 11];
        gfx[HEAD] = items.component_index("h01").unwrap();
        gfx[RIGHT_HAND] = items.component_index("w01").unwrap();
        let decoded = decode(&items, "Amazon", &gfx).unwrap();
        assert_eq!(decoded.family, "1hs");
        assert_eq!(decoded.head.as_deref(), Some("data/hd/items/armor/helmet/cap.json"));
        assert_eq!(
            decoded.held,
            vec![(RIGHT_HAND as u32, "data/hd/items/weapon/sword/short_sword.json".to_owned())]
        );

        gfx[RIGHT_HAND] = items.component_index("c01").unwrap();
        let collided = decode(&items, "Amazon", &gfx).unwrap();
        assert_eq!(collided.family, "1hs");
        assert_eq!(
            collided.held,
            vec![(RIGHT_HAND as u32, "data/hd/items/weapon/sword/katar.json".to_owned())]
        );

        let mut wrong_slot = gfx;
        wrong_slot[HEAD] = items.component_index("c01").unwrap();
        assert!(decode(&items, "Amazon", &wrong_slot).is_err());
        let mut wrong_hand = gfx;
        wrong_hand[RIGHT_HAND] = items.component_index("h01").unwrap();
        assert!(decode(&items, "Amazon", &wrong_hand).is_err());
    }
}

#[cfg(test)]
mod tests {
    use super::super::*;
    use std::fs;

    #[cfg(d2r_world_host)]
    impl Saves {
        // Exercise the real game-ended dispatch with the installed test's
        // synthetic sink. No server, worker thread, or global offer is needed.
        pub(in crate::realm_ui) fn peer_return_for_test(
            &self,
            previous: &[LocalCharacter],
            selected: &LocalCharacter,
            sink: Arc<SaveSink>,
        ) -> Vec<super::Look> {
            assert!(sink.report().ended);
            let config = ServerConfig {
                exe: PathBuf::new(),
                data: "d2r".into(),
                data_dir: PathBuf::new(),
                ready_timeout: Duration::ZERO,
                realm_proof_tls: Default::default(),
            };
            let mut worker = Tcpip {
                warm: Warm::new(Spawner(config), Duration::ZERO),
                saves: self.clone(),
                listed: previous.to_vec(),
                returns: GameReturns::default(),
                game: Some(OpenRun {
                    sink,
                    selected: selected.clone(),
                    hosted: None,
                    edited: None,
                }),
            };
            let (tx, rx) = mpsc::channel();
            let game = worker.returns.reserve(ReturnTo::CharacterSelect).unwrap();
            let generation = worker.returns.handoff(game);
            worker.game_ended(generation, &tx);
            let Reply::GameReturned(returned) = rx.try_recv().unwrap() else {
                panic!("expected fenced roster")
            };
            let mut result = None;
            returned
                .accept((generation, ReturnTo::CharacterSelect))
                .unwrap()
                .commit(|looks, restored| {
                    assert_eq!(restored.unwrap(), rows(&worker.listed));
                    assert_eq!(looks.len(), worker.listed.len());
                    result = Some(looks);
                });
            worker.game_ended(generation, &tx);
            assert!(!rx.try_iter().any(|r| matches!(r, Reply::GameReturned(_))));
            result.unwrap()
        }
    }

    #[test]
    fn only_a_distinct_unchanged_classic_peer_can_supply_a_snapshot() {
        let hero = |name: &str| LocalCharacter {
            row: d2r_ui::frontend::CharacterRow {
                name: name.into(),
                class: 1,
                level: 10,
                ..Default::default()
            },
            path: PathBuf::from(format!("{name}.d2s")),
            progression: 0,
            native_edition: None,
            native_birth: None,
            baal: [false; 3],
        };
        let selected = hero("Chosen");
        let peer = hero("Peer");
        assert!(super::unchanged_peer(Some(&peer), &selected, &peer));
        assert!(!super::unchanged_peer(None, &selected, &peer));
        assert!(!super::unchanged_peer(Some(&selected), &selected, &selected));
        let mut changed = peer.clone();
        changed.row.level += 1;
        assert!(!super::unchanged_peer(Some(&peer), &selected, &changed));
        for kind in 0..4 {
            let mut bad = peer.clone();
            match kind {
                0 => bad.path = selected.path.clone(),
                1 => bad.row.name = "cHoSen".into(),
                2 => bad.path.clear(),
                _ => bad.native_edition = Some(3),
            }
            assert!(!super::unchanged_peer(Some(&bad), &selected, &bad));
        }
    }

    fn header(name: &str, class: u8) -> [u8; 765] {
        let mut h = [0; 765];
        h[..4].copy_from_slice(&0xaa55aa55u32.to_le_bytes());
        h[4..8].copy_from_slice(&96u32.to_le_bytes());
        h[8..12].copy_from_slice(&765u32.to_le_bytes());
        h[0x14..0x14 + name.len()].copy_from_slice(name.as_bytes());
        h[0x24] = 0x20;
        h[0x28] = class;
        h[0x2b] = 99;
        h[0x88..0xa8].fill(0xff);
        h
    }

    #[test]
    fn startup_reads_one_exact_image_only_for_a_recovered_item() {
        use d2_save::save_header::HEADER_LEN;
        let save = LocalCharacter {
            row: d2r_ui::frontend::CharacterRow {
                name: "Hero".into(),
                class: 2,
                level: 99,
                expansion: true,
                ..Default::default()
            },
            path: PathBuf::from("Hero.d2s"),
            progression: 0,
            native_edition: None,
            native_birth: None,
            baal: [false; 3],
        };
        let mut b = header("Hero", 2);
        let size = b.len() as u64;
        let no = |_: &[u8]| -> Option<Vec<(String, String)>> { panic!("unexpected inventory decode") };
        let probe = |b: &[u8], size| {
            let mut input = &b[HEADER_LEN..];
            let row = super::entry_image(&save, &mut input, size, &b[..HEADER_LEN], no);
            assert!(row.worn.is_empty());
            assert_eq!(input.len(), b.len() - HEADER_LEN);
        };
        probe(&b, size);
        b[0x88 + 10] = 0x60;
        b[0x89] = 4;
        probe(&b, size);
        b[0x89] = 2;
        let (head, body) = b.split_at(HEADER_LEN);
        let row = super::entry_image(&save, body, size, head, |bytes| {
            assert_eq!(bytes, b.as_slice());
            Some(vec![("nea".into(), "larm".into())])
        });
        assert_eq!(row.worn, [("nea".to_owned(), "larm".to_owned())]);
        assert_eq!(row.appearance[10], 0x60);
        let mut changed = b;
        changed[12] ^= 1;
        let mut replaced = changed.as_slice();
        let stale = super::entry_from_reader(&save, &mut replaced, size, head, no);
        assert!(stale.worn.is_empty());
        assert_eq!(stale.appearance, [0xff; 11]);
        assert_eq!(replaced, body);
        let mut extra = body.to_vec();
        extra.extend([0, 1]);
        let mut input = extra.as_slice();
        for row in [
            super::entry_image(&save, &mut input, size, head, no),
            super::entry_image(&save, &body[1..], size, head, no),
            super::entry_image(&save, body, size, head, |_| None),
        ] {
            assert!(row.worn.is_empty());
            assert_eq!(row.appearance[10], 0x60);
        }
        assert_eq!(input, &[1]);
        let limit = UPLOAD_LIMIT;
        b[8..12].copy_from_slice(&limit.to_le_bytes());
        probe(&b, u64::from(limit));
    }

    #[test]
    fn selected_return_requires_the_listed_checksum_before_preview_or_receipt() {
        use d2_save::save_header::HEADER_LEN;
        let save = LocalCharacter {
            row: d2r_ui::frontend::CharacterRow {
                name: "Hero".into(), class: 2, level: 99, expansion: true, ..Default::default()
            },
            path: PathBuf::new(),
            progression: 0,
            native_edition: None,
            native_birth: None,
            baal: [false; 3],
        };
        let mut a = header("Hero", 2);
        a[0x88 + 10] = 0x60;
        a[0x98 + 10] = 0x4d;
        let mut b = a;
        b[12] ^= 1;
        let size = a.len() as u64;
        let mut input = a.as_slice();
        let stale = super::listed_return_image(&save, &mut input, size, &b[..HEADER_LEN], |_| {
            panic!("a different listed checksum reached the receipt")
        });
        assert_eq!(input, &a[HEADER_LEN..]);
        assert_eq!((stale.appearance, stale.colors), ([0xff; 11], [0xff; 11]));
        assert!(stale.worn.is_empty());
        let exact = super::listed_return_image(&save, a.as_slice(), size, &a[..HEADER_LEN], |image| {
            assert_eq!(image, a.as_slice());
            vec![("nea".into(), "larm".into())]
        });
        assert_eq!((exact.appearance[10], exact.colors[10]), (0x60, 0x4d));
        assert_eq!(exact.worn, [("nea".to_string(), "larm".to_string())]);
    }

    #[test]
    fn one_bounded_return_image_supplies_the_preview_and_exact_gear() {
        let save = LocalCharacter {
            row: d2r_ui::frontend::CharacterRow {
                name: "Hero".into(), class: 2, level: 99, expansion: true, ..Default::default()
            },
            path: PathBuf::new(),
            progression: 0,
            native_edition: None,
            native_birth: None,
            baal: [false; 3],
        };
        let mut bytes = header("Hero", 2);
        bytes[0x88 + 10] = 0x60;
        bytes[0x98 + 10] = 0x4d;
        bytes[764] = 7;
        let size = bytes.len() as u64;
        let confirm = |image: &[u8]| {
            assert_eq!(image.len(), bytes.len());
            if image == bytes.as_slice() { vec![("nea".to_owned(), "larm".to_owned())] } else { vec![] }
        };
        let row = super::returned_image(&save, bytes.as_slice(), size, false, confirm);
        assert_eq!((row.appearance[10], row.colors[10]), (0x60, 0x4d));
        assert_eq!(row.worn, [("nea".to_owned(), "larm".to_owned())]);
        let mut replaced = bytes;
        replaced[764] ^= 1;
        let other = super::returned_image(&save, replaced.as_slice(), size, false, confirm);
        assert_eq!((other.appearance, other.colors), (row.appearance, row.colors));
        assert!(other.worn.is_empty());
        let reject = |_: &[u8]| -> Vec<(String, String)> { panic!("unusable return reached evidence lookup") };
        for mismatch in [size - 1, size + 1] {
            assert!(super::returned_image(&save, bytes.as_slice(), mismatch, false, reject).worn.is_empty());
        }
        for (index, value) in [(0x88 + 10, 0xff), (0x88 + 1, 4), (0x28, 1)] {
            let mut bad = bytes;
            bad[index] = value;
            let ignored = super::returned_image(&save, bad.as_slice(), size, false, reject);
            assert!(ignored.worn.is_empty());
        }
        let mut large = vec![0; UPLOAD_LIMIT as usize];
        large[..bytes.len()].copy_from_slice(&bytes);
        let len = large.len();
        large[8..12].copy_from_slice(&(len as u32).to_le_bytes());
        let mut input = large.as_slice();
        let fallback = super::returned_image(&save, &mut input, len as u64, false, reject);
        assert!(fallback.worn.is_empty());
        assert_eq!(fallback.appearance, row.appearance);
        assert_eq!(input.len(), len - d2_save::save_header::HEADER_LEN);

        let (native, mut head) = native_fixture();
        head[0x78..0x83].fill(0xff);
        head[0x78 + 10] = 0x60;
        let mut image = vec![0; NATIVE_SIZE as usize];
        image[..head.len()].copy_from_slice(&head);
        let mut input = image.as_slice();
        let fallback = super::returned_image(&native, &mut input, NATIVE_SIZE, true, reject);
        assert!(fallback.worn.is_empty());
        assert_eq!(fallback.appearance[10], 0x60);
        assert_eq!(input.len(), image.len() - head.len());
    }

    // Use in-memory headers with a deliberately empty path. These tests do
    // not switch the process rules or create, discover or reopen any save.
    const NATIVE_SIZE: u64 = 834;
    const GEAR: [u8; 11] = [12, 1, 2, 3, 0xff, 14, 15, 16, 3, 2, 18];
    const COLORS: [u8; 11] = [0xff, 0, 1, 2, 3, 4, 5, 6, 7, 8, 0x27];

    fn native_fixture() -> (LocalCharacter, [u8; 403]) {
        let row = d2r_ui::frontend::CharacterRow {
            name: "1234567890123\u{e9}".into(),
            class: 7,
            level: 42,
            hardcore: true,
            dead: true,
            expansion: true,
            ladder: true,
            title: None,
        };
        let mut bytes = [0; 403];
        bytes[..4].copy_from_slice(&d2_save::save_header::MAGIC);
        bytes[4..8].copy_from_slice(&105u32.to_le_bytes());
        bytes[8..12].copy_from_slice(&(NATIVE_SIZE as u32).to_le_bytes());
        bytes[0x14..0x16].copy_from_slice(&[0x4c, 0xe5]);
        bytes[0x18..0x1c].copy_from_slice(&[7, 16, 30, row.level]);
        bytes[0x78..0x83].copy_from_slice(&GEAR);
        bytes[0x83..0x88].fill(0xa1);
        bytes[0x88..0x93].copy_from_slice(&COLORS);
        bytes[0x93..0x98].fill(0xb2);
        bytes[0xf8] = 3;
        bytes[0xfb..0x12b].fill(0xc3);
        bytes[0x12b..0x12b + row.name.len()].copy_from_slice(row.name.as_bytes());
        (
            LocalCharacter {
                row,
                path: PathBuf::new(),
                progression: 5,
                native_edition: Some(d2_save::d2r::game_version::WARLOCK),
                native_birth: Some(0),
                baal: [false; 3],
            },
            bytes,
        )
    }

    #[test]
    fn native_warlock_preserves_all_eleven_slots_and_exact_utf8_identity() {
        let (save, bytes) = native_fixture();
        let mut input = bytes.as_slice();
        let equipment = super::read_preview(&save, &mut input, NATIVE_SIZE, true);
        assert!(input.is_empty());
        assert_eq!(equipment, Some((GEAR, COLORS)));
        let look = super::listed_look(&save, equipment);
        assert_eq!(look.name, save.row.name);
        assert_eq!(look.class, 7);
        assert_eq!(
            d2r_ui::frontend::stage3d::CLASSES[look.class as usize],
            "Warlock"
        );
        assert_eq!((look.appearance, look.colors), (GEAR, COLORS));
        assert!(look.confirmed_act.is_none());
    }

    #[test]
    fn native_replacement_or_bad_gear_keeps_only_the_listed_hero() {
        let (save, bytes) = native_fixture();
        for (at, value) in [
            (0, 0),
            (4, 104),
            (8, 0),
            (0x14, 0x0c),
            (0x14, 0x44),
            (0x14, 0x48),
            (0x15, 6),
            (0x18, 6),
            (0x1b, 43),
            (0x1c, 1),
            (0x79, 4),
            (0xf8, 2),
            (0x12b, b'2'),
            (0x12b + 14, 0xa8),
            (0x12b + 15, b'X'),
            (0x12b + 95, 1),
        ] {
            let mut other = bytes;
            other[at] = value;
            let equipment = super::read_preview(&save, other.as_slice(), NATIVE_SIZE, true);
            assert!(
                equipment.is_none(),
                "accepted change at {at:#x} to {value:#x}"
            );
            let look = super::listed_look(&save, equipment);
            assert_eq!((&look.name, look.class), (&save.row.name, 7));
            assert_eq!((look.appearance, look.colors), ([0xff; 11], [0xff; 11]));
        }
        assert!(super::read_preview(&save, &bytes[..402], NATIVE_SIZE, true).is_none());
        for size in [833u32, 1_048_576] {
            let mut other = bytes;
            other[8..12].copy_from_slice(&size.to_le_bytes());
            assert!(super::read_preview(&save, other.as_slice(), size.into(), true).is_none());
        }
    }

    #[test]
    fn native_preview_rejects_replaced_and_ambiguous_births() {
        let refused = |save: &LocalCharacter, head: &[u8]| {
            assert!(super::read_preview(save, head, NATIVE_SIZE, true).is_none());
            let look = super::returned_image(save, head, NATIVE_SIZE, true, |_| {
                panic!("native preview reached the classic receipt")
            });
            assert_eq!((&look.name, look.class), (&save.row.name, save.row.class));
            assert_eq!((look.appearance, look.colors), ([0xff; 11], [0xff; 11]));
            assert!(look.worn.is_empty());
        };

        for birth in [0_u32, 0x65ab_cdef] {
            let (mut save, mut head) = native_fixture();
            save.native_birth = Some(birth);
            head[0x1c..0x20].copy_from_slice(&birth.to_le_bytes());

            // A replacement can disappear before the next scan. Keep the
            // listed hero and discard its transient replacement's tint.
            let mut other = head;
            other[0x1f] ^= 1;
            other[0x88] = 0x4d;
            refused(&save, &other);
            assert_eq!(
                super::read_preview(&save, head.as_slice(), NATIVE_SIZE, true),
                Some((GEAR, COLORS))
            );

            // Duplicate native winners have no birth, even if the file says zero.
            save.native_birth = None;
            refused(&save, &head);
        }
    }

    #[cfg(any(windows, all(target_os = "linux", target_arch = "x86_64"), target_os = "macos"))]
    #[test]
    fn native_return_recovers_only_after_a_fresh_unambiguous_listing() {
        offline_roster::create_scan::Roots::with_test_snapshot(true, |root, _, reopen| {
            let prior = root.read().unwrap();
            let path = &prior[0].path;
            let mut image = fs::read(path).unwrap();
            let mut gear = [0xff; 11];
            gear[1] = 2;
            image[0x78..0x83].copy_from_slice(&gear);
            image[0x88..0x93].copy_from_slice(&COLORS);
            let mut stale = prior[0].clone();
            for birth in [0x81ab_cdef_u32, 0] {
                image[0x1c..0x20].copy_from_slice(&birth.to_le_bytes());
                let sum = d2_save::save_header::checksum(&image);
                image[12..16].copy_from_slice(&sum.to_le_bytes());
                fs::write(path, &image).unwrap();
                let fresh = reopen().read().unwrap();
                let current = &fresh[0];
                assert_eq!(current.native_birth, Some(birth));
                assert_eq!(current.row, stale.row);

                // A normal last-played update after listing is not a new character.
                image[0x20] ^= 1;
                let sum = d2_save::save_header::checksum(&image);
                image[12..16].copy_from_slice(&sum.to_le_bytes());
                let preview = |save: &LocalCharacter| {
                    let mut input = image.as_slice();
                    let look = super::returned_image(save, &mut input, image.len() as u64, true, |_| {
                        panic!("native return reached a classic receipt")
                    });
                    assert_eq!(input.len(), image.len() - 403);
                    assert_eq!((&look.name, look.class), (&current.row.name, current.row.class));
                    assert!(look.worn.is_empty());
                    (look.appearance, look.colors)
                };
                // Removing a duplicate cannot give the old display winner authority.
                let mut ambiguous = current.clone();
                ambiguous.native_birth = None;
                for old in [&stale, &ambiguous] {
                    assert_eq!(preview(old), ([0xff; 11], [0xff; 11]));
                    assert!(check_roster_admission(std::slice::from_ref(old), current).is_err());
                }
                check_roster_admission(&fresh, current).unwrap();
                assert_eq!(preview(current), (gear, COLORS));
                stale = current.clone();
            }
        });
    }

    #[test]
    fn native_edition_and_process_mode_both_gate_preview_equipment() {
        let (mut save, mut bytes) = native_fixture();
        for (edition, class, expansion, allowed) in [
            (1, 4, false, true),
            (1, 5, false, false),
            (1, 4, true, false),
            (2, 6, true, true),
            (2, 7, true, false),
            (3, 7, true, true),
            (3, 8, true, false),
            (4, 0, true, false),
        ] {
            save.row.class = class;
            save.row.expansion = expansion;
            save.native_edition = Some(edition);
            bytes[0x18] = class;
            bytes[0xf8] = edition;
            assert_eq!(
                super::read_preview(&save, bytes.as_slice(), NATIVE_SIZE, true).is_some(),
                allowed
            );
            assert!(super::read_preview(&save, bytes.as_slice(), NATIVE_SIZE, false).is_none());
        }
        // Both expansion editions can admit this class. Only the listed one can supply its preview.
        save.row.class = 1;
        save.native_edition = Some(d2_save::d2r::game_version::EXPANSION);
        bytes[0x18] = 1;
        bytes[0xf8] = d2_save::d2r::game_version::WARLOCK;
        assert!(super::read_preview(&save, bytes.as_slice(), NATIVE_SIZE, true).is_none());
        save.row.level = 99;
        let mut classic = header(&save.row.name, 1);
        classic[8..12].copy_from_slice(&(NATIVE_SIZE as u32).to_le_bytes());
        assert!(super::read_preview(&save, classic.as_slice(), NATIVE_SIZE, true).is_none());
        assert!(super::read_preview(&save, classic.as_slice(), NATIVE_SIZE, false).is_some());
        save.row.class = 7;
        classic[0x28] = 7;
        assert!(super::read_preview(&save, classic.as_slice(), NATIVE_SIZE, false).is_none());
    }

    fn warlock_look(name: &str, gear: [u8; 11], header_ok: bool) -> super::Look {
        let (mut save, mut bytes) = native_fixture();
        save.row.name = name.to_owned();
        bytes[0x12b..0x12b + 96].fill(0);
        bytes[0x12b..0x12b + name.len()].copy_from_slice(name.as_bytes());
        bytes[0x78..0x83].copy_from_slice(&gear);
        let data = super::read_preview(&save, bytes.as_slice(), NATIVE_SIZE, true);
        assert_eq!(data, header_ok.then_some((gear, COLORS)), "header for {name}");
        super::recovered_look(&save, data)
    }

    #[test]
    fn native_bad_armor_between_two_warlocks_only_clears_its_own_row() {
        let mut armor = [0xff; 11];
        armor[1] = 2;
        let mut other = armor;
        other[1] = 3;
        let mut bad = armor;
        bad[9] = 4;
        let rows = [
            warlock_look("First", armor, true),
            warlock_look("Broken", bad, false),
            warlock_look("Apr\u{e8}s", other, true),
        ];
        for (row, name) in rows.iter().zip(["First", "Broken", "Apr\u{e8}s"]) {
            assert_eq!((row.name.as_str(), row.class), (name, 7));
            assert!(row.confirmed_act.is_none());
            let expected = match name {
                "First" => (armor, COLORS),
                "Broken" => ([0xff; 11], [0xff; 11]),
                _ => (other, COLORS),
            };
            assert_eq!((row.appearance, row.colors), expected);
        }
    }

    #[cfg(d2r_world_host)]
    #[test]
    #[ignore = "requires installed item tables and character-select models (D2R_GAME_FILES)"]
    fn installed_native_wrong_slot_only_clears_the_affected_warlock() {
        use d2r_assets::source::ExtractedFolder;
        use d2r_render::frontend_hero::gfx::{HEAD, Items, RIGHT_HAND};

        let root = d2r_assets::gamefiles::require().mirror();
        let items = Items::load(&mut ExtractedFolder::new(root).unwrap()).unwrap();
        let mut helmet = [0xff; 11];
        helmet[HEAD] = items.component_index("cap").unwrap();
        let mut bad = [0xff; 11];
        bad[RIGHT_HAND] = helmet[HEAD];
        // The header and armor tiers are valid. Only the installed decoder
        // can reject this hand item. A good row must still work afterwards.
        let rows = [
            warlock_look("Before", helmet, true),
            warlock_look("BadHand", bad, true),
            warlock_look("After", helmet, true),
        ];
        for (row, name) in rows.iter().zip(["Before", "BadHand", "After"]) {
            assert_eq!((row.name.as_str(), row.class), (name, 7));
            let expected = if name == "BadHand" { ([0xff; 11], [0xff; 11]) } else { (helmet, COLORS) };
            assert_eq!((row.appearance, row.colors), expected);
        }
    }

    #[cfg(d2r_world_host)]
    #[test]
    #[ignore = "requires installed item tables and character-select models (D2R_GAME_FILES)"]
    fn installed_bad_local_items_leave_the_other_hero_dressed_and_the_stage_openable() {
        use d2r_assets::source::ExtractedFolder;
        use d2r_render::frontend_hero::gfx::Items;
        use d2r_render::world_host::frontend::specs::{
            LiveColored, stage_specs_lobby_colored,
        };
        use d2r_ui::frontend::stage3d::CLASSES;

        let root = d2r_assets::gamefiles::require().mirror();
        let items = Items::load(&mut ExtractedFolder::new(root).unwrap()).unwrap();
        let gear = items
            .worn_components(&[
                ("uap".into(), "head".into()),
                ("xtp".into(), "tors".into()),
                ("fla".into(), "rarm".into()),
                ("uit".into(), "larm".into()),
            ])
            .unwrap();
        assert!([0usize, 5, 7].iter().all(|&i| gear[i] != 0xff));
        let mut colors = [0xff; 11];
        colors[1] = 0x13;

        let dir = std::env::temp_dir().join(format!("tcpip-mixed-items-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        for (name, slot, byte) in [
            ("BadHand", 5usize, gear[0]),
            ("BadHelm", 0, gear[5]),
            ("Good", 5, gear[5]),
        ] {
            let mut h = header(name, 3);
            h[0x88..0x93].copy_from_slice(&gear);
            h[0x88 + slot] = byte;
            h[0x98..0xa3].copy_from_slice(&colors);
            fs::write(dir.join(format!("{name}.d2s")), h).unwrap();
        }
        let saves = offline_roster::saves_in([dir.clone()]);
        let looks = local_looks(&saves);
        fs::remove_dir_all(dir).unwrap();
        assert_eq!(looks.len(), 3);
        for (look, name) in looks.iter().zip(["BadHand", "BadHelm", "Good"]) {
            assert_eq!((look.name.as_str(), look.class), (name, 3));
            let expected = if name == "Good" {
                (gear, colors)
            } else {
                ([0xff; 11], [0xff; 11])
            };
            assert_eq!((look.appearance, look.colors), expected);
        }
        let live: Vec<LiveColored> = looks
            .iter()
            .map(|l| {
                (
                    l.name.clone(),
                    CLASSES[l.class as usize].into(),
                    l.appearance,
                    l.colors,
                    Vec::new(),
                    0,
                )
            })
            .collect();
        let (stages, shots) = stage_specs_lobby_colored(root, true, false, false, Some(&live)).unwrap();
        for name in ["badhand", "badhelm", "good"] {
            let (_, scene, slot) = shots.iter().find(|s| s.0 == format!("select-{name}")).unwrap();
            let hero = &stages[*scene].heroes[slot.unwrap()].hero;
            assert!(hero.class.name.eq_ignore_ascii_case(CLASSES[3]));
            let held = hero.items.iter().filter(|item| item.slot != 0).count();
            assert_eq!(held, if name == "good" { 2 } else { 0 });
            assert_eq!(hero.colors, if name == "good" { colors } else { [0xff; 11] });
        }
    }

    #[test]
    fn same_name_requires_the_listed_class_and_a_valid_header() {
        let dir = std::env::temp_dir().join(format!("tcpip-identity-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("Scout.d2s");
        let mut h = header("Scout", 1);
        h[0x89] = 2;
        h[0x99] = 0x13;
        fs::write(&path, h).unwrap();
        let mut saves = offline_roster::saves_in([dir.clone()]);
        let mut other = saves[0].clone();
        other.row.class = 3;
        saves.push(other);
        let looks = local_looks(&saves);
        assert_eq!(looks.len(), 2);
        assert_eq!(
            (looks[0].class, looks[0].appearance[1], looks[0].colors[1]),
            (1, 2, 0x13)
        );
        assert_eq!(
            (looks[1].class, looks[1].appearance, looks[1].colors),
            (3, [0xff; 11], [0xff; 11])
        );

        for (offset, bad) in [(0x14usize, b'X'), (0x89, 4), (0, 0), (4, 95), (8, 0)] {
            let mut changed = h;
            changed[offset] = bad;
            fs::write(&path, changed).unwrap();
            assert!(super::preview(&saves[0]).is_none());
        }
        fs::write(&path, &h[..160]).unwrap();
        assert!(super::preview(&saves[0]).is_none());
        fs::remove_file(&path).unwrap();
        assert_eq!(local_looks(&saves)[0].appearance, [0xff; 11]);
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn seven_class_roster_and_game_return_share_fresh_rows_and_looks() {
        let dir = std::env::temp_dir().join(format!("tcpip-looks-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        for class in 0..7 {
            let name = format!("Hero{}", char::from(b'A' + class));
            fs::write(dir.join(format!("{name}.d2s")), header(&name, class)).unwrap();
        }

        // Exercise the real mailbox paths without starting a worker or server.
        let config = ServerConfig {
            exe: PathBuf::new(),
            data: "d2r".into(),
            data_dir: PathBuf::new(),
            ready_timeout: Duration::ZERO,
            realm_proof_tls: Default::default(),
        };
        let mut worker = Tcpip {
            warm: Warm::new(Spawner(config), Duration::ZERO),
            saves: Saves::In(vec![dir.clone()]),
            listed: Vec::new(),
            returns: GameReturns::default(),
            game: None,
        };
        let (tx, rx) = mpsc::channel();
        worker.characters(&tx);
        let Reply::Looks(looks) = rx.try_recv().unwrap() else {
            panic!("expected looks first")
        };
        let Reply::Characters(rows) = rx.try_recv().unwrap() else {
            panic!("expected rows")
        };
        assert_eq!((looks.len(), rows.len()), (7, 7));
        for (i, (look, (row, _))) in looks.iter().zip(&rows).enumerate() {
            assert_eq!((&look.name, look.class), (&row.name, row.class));
            assert_eq!(look.class as usize, i);
            assert!(look.confirmed_act.is_none());
            assert_eq!((look.appearance, look.colors), ([0xff; 11], [0xff; 11]));
        }

        let game = worker.returns.reserve(ReturnTo::CharacterSelect).unwrap();
        let generation = worker.returns.handoff(game);
        fs::remove_file(dir.join("HeroA.d2s")).unwrap();
        let mut h = header("HeroB", 3);
        h[0x25] = 10;
        h[0x89] = 3;
        h[0x93..0x98].fill(0x55);
        h[0x99] = 0x13;
        h[0xa2] = 0x27;
        fs::write(dir.join("HeroB.d2s"), h).unwrap();
        worker.game_ended(generation, &tx);
        let Reply::GameReturned(returned) = rx.try_recv().unwrap() else {
            panic!("expected roster return")
        };
        let accepted = returned.accept((generation, ReturnTo::CharacterSelect)).unwrap();
        accepted.commit(|looks, rows| {
            let rows = rows.unwrap();
            assert_eq!((looks.len(), rows.len()), (6, 6));
            let (row, difficulty) = &rows[0];
            assert_eq!((row.name.as_str(), row.class, *difficulty), ("HeroB", 3, 2));
            let look = &looks[0];
            assert_eq!((&look.name, look.class), (&row.name, row.class));
            assert_eq!(look.appearance, h[0x88..0x93]);
            assert_eq!(look.colors, h[0x98..0xa3]);
        });
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(d2r_world_host)]
    #[test]
    #[ignore = "requires installed item tables and character-select models (D2R_GAME_FILES)"]
    fn installed_native_warlock_extracts_equipped_weapon_and_unarmed_state_from_items() {
        use d2_items::d2r_item_codec::{D2rItemData, d2r_from_item};
        use d2_items::item_codec::{Extended, F_IDENTIFIED, F_JUSTSAVED, Item, MODE_EQUIP, NormalData, Quality};
        use d2_save::d2r::{D2rSave, game_version};
        use d2_save::layout::d2r_head::{HeaderLadder, LadderV104, QuestRecord, SkillKey, SkillSelection, WaypointRecord};
        use d2_save::layout::d2r_item_lists::{DemonSection, Record};
        use d2r_assets::source::ExtractedFolder;
        use d2r_render::frontend_hero::gfx::{Items, RIGHT_HAND};

        let root = d2r_assets::gamefiles::require().mirror();
        let items = Items::load(&mut ExtractedFolder::new(root).unwrap()).unwrap();
        let tables = super::installed::native_save_tables(d2_save::d2r::game_version::WARLOCK)
            .expect("installed native save tables");

        let make_save = |name: &str, weapon_switch: u32, header_rh: u8, equipped: Option<([u8; 4], u32)>| -> (LocalCharacter, Vec<u8>) {
            let created = 0x6700_3001;
            let mut save = D2rSave::default();
            let h = &mut save.head.header;
            h.version = crate::ruleset::D2R_SAVE_VERSION;
            h.weapon_switch = weapon_switch;
            h.class = 7;
            h.stats = 16;
            h.skills = 30;
            h.level = 1;
            h.create_time = created;
            h.last_time = created;
            h.skill_keys = vec![SkillKey { skill: u16::MAX, key: 0 }; 16];
            h.selected_skills = vec![SkillSelection::default(); 4];
            h.component = vec![0xff; 16];
            h.component[RIGHT_HAND] = header_rh;
            h.comp_color = vec![0xff; 16];
            h.town = vec![0x80, 0, 0];
            h.ladder = HeaderLadder::LadderV104(LadderV104 {
                save_times: vec![0; 6],
                experiences: vec![0; 6],
                game_version: game_version::WARLOCK,
                ..Default::default()
            });
            h.preview_name = vec![0; 96];
            h.preview_name[..name.len()].copy_from_slice(name.as_bytes());
            h.preview_items.resize(4, Default::default());
            save.head.quests.version = 6;
            save.head.quests.size = 298;
            save.head.quests.records = vec![QuestRecord { words: vec![0; 48] }; 3];
            save.head.waypoints.unk_02 = 1;
            save.head.waypoints.size = 80;
            save.head.waypoints.records = vec![
                WaypointRecord {
                    history: vec![0x102, 0x0001, 0, 0, 0, 0, 0, 0],
                    ..Default::default()
                };
                3
            ];
            save.head.intro.size = 52;
            save.head.intro.quest_intro = vec![vec![0; 8]; 3];
            save.head.intro.npc_intro = vec![vec![0; 8]; 3];
            save.stats.stats = vec![
                d2_save::layout::char_stats::CharStat { id: 12, param: Some(0), value: Some(1) },
                d2_save::layout::char_stats::CharStat { id: 511, ..Default::default() },
            ];
            save.skills.ranks = vec![0; 30];
            save.items.tail.get_or_insert_default().demon = Some(DemonSection {
                section_version: 1,
                ..Default::default()
            });
            if let Some((code, body_loc)) = equipped {
                let model = Item {
                    flags: F_IDENTIFIED | F_JUSTSAVED,
                    format: 101,
                    mode: MODE_EQUIP,
                    ground: None,
                    body_loc,
                    x: body_loc,
                    y: 0,
                    page: 0,
                    code,
                    ear: None,
                    gold: None,
                    quest_diff: None,
                    name: None,
                    realm: None,
                    socketed: Vec::new(),
                    ext: Some(Extended {
                        n_socketed: 0,
                        seed: 0x1122_3344,
                        ilvl: 1,
                        quality: Quality::Normal(NormalData::default()),
                        gfx: None,
                        auto_affix: None,
                        runeword: None,
                        defense: None,
                        max_dur: Some(24),
                        cur_dur: Some(24),
                        gold: None,
                        quantity: None,
                        sockets: None,
                        set_mask: None,
                        lists: vec![Vec::new()],
                    }),
                };
                let d2r_item = d2r_from_item(&model, &D2rItemData::default(), 0, crate::ruleset::D2R_SAVE_VERSION, tables).unwrap();
                save.items.player.items.push(Record { item: d2r_item, socketed: Vec::new() });
            }
            save.items.player.count = save.items.player.items.len() as u16;
            let bytes = save.encode_native(tables).unwrap();
            let local = LocalCharacter {
                row: d2r_ui::frontend::CharacterRow {
                    name: name.into(),
                    class: 7,
                    level: 1,
                    expansion: true,
                    ..Default::default()
                },
                path: PathBuf::new(),
                progression: 0,
                native_edition: Some(game_version::WARLOCK),
                native_birth: Some(created),
                baal: [false; 3],
            };
            (local, bytes)
        };

        // Equipped falchion in JM with blank 0xff header.component -> extracted into RIGHT_HAND.
        let (armed, armed_bytes) = make_save("ArmedWl", 0, 0xff, Some((*b"flc ", 4)));
        let armed_look = super::native_look_from_reader(&armed, armed_bytes.as_slice(), armed_bytes.len() as u64);
        assert_eq!(armed_look.appearance[RIGHT_HAND], items.component_index("flc").unwrap());
        assert_eq!(armed_look.worn, vec![("flc".to_owned(), "rarm".to_owned())]);

        // Equipped dagger on active swap set II (body_loc = 11, weapon_switch = 1).
        let (swap, swap_bytes) = make_save("SwapWl", 1, 0xff, Some((*b"dgr ", 11)));
        let swap_look = super::native_look_from_reader(&swap, swap_bytes.as_slice(), swap_bytes.len() as u64);
        assert_eq!(swap_look.appearance[RIGHT_HAND], items.component_index("dgr").unwrap());
        assert_eq!(swap_look.worn, vec![("dgr".to_owned(), "rarm".to_owned())]);

        // Unarmed save with stale header.component[RIGHT_HAND] -> cleared to unarmed 0xff.
        let (unarmed, unarmed_bytes) = make_save("BareWl", 0, items.component_index("flc").unwrap(), None);
        let unarmed_look = super::native_look_from_reader(&unarmed, unarmed_bytes.as_slice(), unarmed_bytes.len() as u64);
        assert_eq!(unarmed_look.appearance[RIGHT_HAND], 0xff);
        assert!(unarmed_look.worn.is_empty());
    }

    #[test]
    fn native_preview_level_ceiling_follows_data_profile() {
        use d2_tables::DataProfile;

        let check = |profile: DataProfile, level: u8| {
            let (mut save, mut bytes) = native_fixture();
            bytes[4..8].copy_from_slice(&crate::ruleset::save_version_for(profile).to_le_bytes());
            save.row.level = level;
            bytes[0x1b] = level;
            super::read_preview_for(&save, bytes.as_slice(), NATIVE_SIZE, true, profile)
        };

        for level in [1, 99, 120, 127] {
            assert_eq!(check(DataProfile::D2r34Extended, level), Some((GEAR, COLORS)));
        }
        for level in [0, 128] {
            assert!(check(DataProfile::D2r34Extended, level).is_none());
        }

        assert_eq!(check(DataProfile::D2r34Vanilla, 99), Some((GEAR, COLORS)));
        for level in [0, 100] {
            assert!(check(DataProfile::D2r34Vanilla, level).is_none());
        }
    }
}

#[cfg(all(test, windows, feature = "world"))]
#[path = "return_sequence.rs"]
mod return_sequence;
