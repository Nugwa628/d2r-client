//! Installed HD palettes for Bestiary actor materials.
use std::collections::BTreeSet;
use std::sync::{Arc, OnceLock};

use d2r_assets::texture::{Texture, read_texture};
use d2r_game::skills::Tsv;
use d2r_render::map_actor::ActorSet;
use d2r_render::map_cold::{MASK_FLOOR_AT, PS_BIN, TRANSFORM_FIELDS, TRANSFORMS_BYTES, VS_BIN, variant_body_program};
use d2r_render::map_standard::StandardProgram;
use serde_json::Value;

#[path = "bestiary_palette_swatch.rs"]
pub(crate) mod swatch;
use swatch::{SwatchJob, SwatchReader};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Encounter {
    Lilith,
    DiabloClone,
    UberDiablo,
    #[cfg(test)]
    MaterialVariant(i32),
    SourceVariant(u8),
}

impl Encounter {
    pub(super) fn from_monstats(id: &str) -> Option<Self> {
        match id {
            "uberandariel" => Some(Self::Lilith),
            "diabloclone" => Some(Self::DiabloClone),
            "uberdiablo" => Some(Self::UberDiablo),
            _ => None,
        }
    }

    fn id(self) -> &'static str {
        match self {
            Self::Lilith => "uberandariel",
            Self::DiabloClone => "diabloclone",
            Self::UberDiablo => "uberdiablo",
            #[cfg(test)]
            Self::MaterialVariant(_) => unreachable!("ordinary variants use TransLvl"),
            Self::SourceVariant(_) => unreachable!("material variants are resolved before loading"),
        }
    }
}

pub(super) struct Appearance {
    pub encounter: Encounter,
    pub table: String,
    pub entry: usize,
    pub masks: Vec<(String, Texture)>,
    pub program: Arc<StandardProgram>,
    pub choice_selectors: Vec<u8>,
    /// Distinct results of the elite roll with their aliases and raw faces; colors are sampled
    /// on first publication. None when the reachable results cannot be resolved.
    pub swatches: Option<Arc<SwatchJob>>,
    pub masked_groups: Vec<(usize, u32)>,
    pub unmasked_groups: Vec<(usize, u32)>,
    source_palette: Option<SourcePalette>,
    author_emissive: bool,
    channels: [u8; TRANSFORMS_BYTES],
}

struct SourcePalette {
    local_table: String,
    rows: Vec<(u8, [u8; TRANSFORMS_BYTES])>,
}

pub(super) fn variant_program(read: &dyn Fn(&str) -> Result<Vec<u8>, String>) -> Result<Arc<StandardProgram>, String> {
        static PROGRAM: OnceLock<Result<Arc<StandardProgram>, String>> = OnceLock::new();
        PROGRAM.get_or_init(|| variant_body_program(&read(VS_BIN)?, &read(PS_BIN)?)
            .map(|(program, _)| Arc::new(program))).clone()
}

/// The drawable groups, their authored masks and draw identities are copied unchanged from the
/// source meshes for every clip; a pose only moves vertices. Read them from the preview's own idle
/// clip (`idle`), which is an alias for some actors: Baal's stairs actor loads `neutral001`.
fn material_pose(actor: &ActorSet, idle: &str) -> Result<d2r_render::map_actor::ActorPose, String> {
    actor.pose(idle, 0.).map_err(|error| error.to_string())
}

impl Appearance {
    #[cfg(test)]
    pub(super) fn for_emissive_variant(
        trans_lvl: i32,
        entity: &[u8],
        actor: &ActorSet,
        idle: &str,
        read: &dyn Fn(&str) -> Result<Vec<u8>, String>,
    ) -> Result<Option<Self>, String> {
        if !actor.has_preview_emissive() {
            return Ok(None);
        }
        let Some((table, entry, _)) = d2r_render::map_cows::variant_identity(entity, read, trans_lvl)? else {
            return Ok(None);
        };
        let pose = material_pose(actor, idle)?;
        if pose.meshes.iter().flat_map(|mesh| &mesh.groups).any(|group| {
            group.maps.get("MaskTexture").is_none_or(String::is_empty)
        }) {
            return Ok(None);
        }
        Self::from_table(Encounter::MaterialVariant(trans_lvl), table, entry, &pose, actor, read).map(Some)
    }

    /// `selector_fx`: an attached effect reads the raw selector, so equal body channels
    /// do not prove an equal result and no stops merge.
    pub(super) fn for_source_variant(
        selector: u8,
        selector_fx: bool,
        reader: SwatchReader,
        entity: &[u8],
        actor: &ActorSet,
        idle: &str,
        read: &dyn Fn(&str) -> Result<Vec<u8>, String>,
    ) -> Result<Option<Self>, String> {
        let variant_entry = if selector < 8 { selector } else { 2 };
        let Some((table, entry, _)) = d2r_render::map_cows::variant_identity(entity, read, i32::from(variant_entry) - 2)? else {
            return Ok(None);
        };
        let pose = material_pose(actor, idle)?;
        if !pose.meshes.iter().flat_map(|mesh| mesh.groups.iter()).any(|group| group.maps.get("MaskTexture").is_some_and(|path| !path.is_empty())) {
            return Ok(None);
        }
        let encounter = Encounter::SourceVariant(selector);
        let mut appearance = if selector < 8 {
            Self::from_table(encounter, table.clone(), entry, &pose, actor, read)?
        } else {
            let entry = usize::from(selector - 8);
            let channels = global_channels(read, entry)?;
            Self::from_channels(encounter, super::elite_appearance::RANDOM_TRANSFORMS.to_owned(), entry,
                channels, &pose, actor, read)?
        };
        let document: Value = serde_json::from_slice(&read(&table)?).map_err(|error| format!("{table}: {error}"))?;
        let mut rows: Vec<_> = (0u8..8).filter_map(|selector| {
            local_palette_entry(&document, usize::from(selector)).map(|channels| (selector, channels))
        }).collect();
        rows.extend((8..30).filter_map(|selector| {
            global_channels(read, usize::from(selector - 8)).ok().map(|channels| (selector, channels))
        }));
        match swatches(&rows, selector_fx, &pose, reader) {
            Ok(job) => {
                appearance.choice_selectors = job.groups().iter().map(|group| group.selector).collect();
                appearance.swatches = Some(Arc::new(job));
            }
            Err(error) => println!("906 Bestiary elite palette swatches {table}: {error}; no palette choices published"),
        }
        appearance.source_palette = Some(SourcePalette { local_table: table, rows });
        Ok(Some(appearance))
    }

    /// Map an encounter roll to the slider stop with the same source result.
    pub(super) fn distinct_choice(&self, selector: u8) -> Option<u8> {
        if let Some(group) = self.swatches.iter().flat_map(|job| job.groups()).find(|group| group.covers(selector)) {
            return Some(group.selector);
        }
        if self.choice_selectors.contains(&selector) { return Some(selector); }
        let rows = &self.source_palette.as_ref()?.rows;
        let (_, channels) = rows.iter().find(|row| row.0 == selector)?;
        self.choice_selectors.iter().copied().find(|choice| {
            rows.iter().any(|(id, candidate)| id == choice && candidate == channels)
        })
    }

    pub(super) fn select_cached(&mut self, selector: u8) -> bool {
        let Some(palette) = &self.source_palette else { return false; };
        let Some((_, channels)) = palette.rows.iter().find(|(id, _)| *id == selector) else { return false; };
        self.channels = *channels;
        self.encounter = Encounter::SourceVariant(selector);
        if selector < 8 {
            self.table.clone_from(&palette.local_table);
            self.entry = usize::from(selector);
        } else {
            self.table = super::elite_appearance::RANDOM_TRANSFORMS.to_owned();
            self.entry = usize::from(selector - 8);
        }
        true
    }

    pub(super) fn needs_variant_pipeline(&self) -> bool {
        self.source_palette.is_none() || self.author_emissive || !self.channels.chunks_exact(96).all(|row| {
            row[..12].iter().all(|&byte| byte == 0)
                && row[12..16] == 1f32.to_le_bytes()
                && row[16..].iter().all(|&byte| byte == 0)
        })
    }

    pub(super) fn load(
        encounter: Encounter,
        entity: &[u8],
        actor: &ActorSet,
        idle: &str,
        read: &dyn Fn(&str) -> Result<Vec<u8>, String>,
    ) -> Result<Self, String> {
        let monstats = Tsv::parse(&read("data/global/excel/monstats.txt")?);
        let row = monstats.rows.iter().find(|row| monstats.get(row, "Id") == encounter.id())
            .ok_or_else(|| format!("missing monstats row {}", encounter.id()))?;
        let family = monstats.get(row, "MonStatsEx");
        let monstats2 = Tsv::parse(&read("data/global/excel/monstats2.txt")?);
        let row = monstats2.rows.iter().find(|row| monstats2.get(row, "Id") == family)
            .ok_or_else(|| format!("missing monstats2 row {family} for {}", encounter.id()))?;
        // Present the Pandemonium bosses and the World Event's Hell appearance.
        // The original selector uses MonStatsEx and the encounter difficulty's Utrans.
        let entry: usize = monstats2.get(row, "Utrans(H)").parse()
            .map_err(|error| format!("{family} Utrans(H): {error}"))?;
        if !(2..8).contains(&entry) {
            return Err(format!("{family} uses an unsupported boss palette selector {entry}"));
        }
        let entity: Value = serde_json::from_slice(entity).map_err(|error| error.to_string())?;
        let table = entity["entities"].as_array().into_iter().flatten()
            .flat_map(|entity| entity["components"].as_array().into_iter().flatten())
            .find(|component| component["type"] == "VariantDefinitionComponent")
            .and_then(|component| component["filename"].as_str())
            .ok_or("boss lacks an original variant table")?;
        let pose = material_pose(actor, idle)?;
        Self::from_table(encounter, table.to_owned(), entry, &pose, actor, read)
    }

    fn from_table(
        encounter: Encounter, table: String, entry: usize, pose: &d2r_render::map_actor::ActorPose,
        actor: &ActorSet, read: &dyn Fn(&str) -> Result<Vec<u8>, String>,
    ) -> Result<Self, String> {
        let channels = local_channels(read, &table, entry)?;
        Self::from_channels(encounter, table, entry, channels, pose, actor, read)
    }

    fn from_channels(
        encounter: Encounter, table: String, entry: usize, channels: [u8; TRANSFORMS_BYTES],
        pose: &d2r_render::map_actor::ActorPose, actor: &ActorSet,
        read: &dyn Fn(&str) -> Result<Vec<u8>, String>,
    ) -> Result<Self, String> {
        let mut paths = BTreeSet::new();
        let mut masked_groups = Vec::new();
        let mut unmasked_groups = Vec::new();
        for (mesh_index, mesh) in pose.meshes.iter().enumerate() {
            for group in mesh.groups.iter() {
                let draw = (mesh_index, group.first_index);
                if let Some(path) = group.maps.get("MaskTexture").filter(|path| !path.is_empty()) {
                    paths.insert(path);
                    masked_groups.push(draw);
                } else {
                    unmasked_groups.push(draw);
                }
            }
        }
        if masked_groups.is_empty() { return Err(format!("{table}: no original masked material groups")); }
        let masks = paths.into_iter().filter(|path| !actor.textures.metadata().iter().any(|texture| texture.path == **path))
            .map(|path| {
                let texture = read_texture(&read(path)?).map_err(|error| format!("{path}: {error}"))?;
                Ok::<_, String>((path.clone(), texture))
            }).collect::<Result<_, _>>()?;

        let program = variant_program(read)?;
        Ok(Self { encounter, table, entry, masks, program, choice_selectors: Vec::new(), swatches: None, masked_groups, unmasked_groups,
            source_palette: None, author_emissive: actor.has_preview_emissive(), channels })
    }

    pub(super) fn write_palette(&self, bank: &mut [u8]) {
        let root16 = &mut bank[16 * 1536..17 * 1536];
        root16[..TRANSFORMS_BYTES].copy_from_slice(&self.channels);
        // The original three-channel material composer uses the authored masks.
        // The full-coverage mask floor belongs to status effects, such as Frozen.
        root16[MASK_FLOOR_AT..MASK_FLOOR_AT + 4].copy_from_slice(&0f32.to_le_bytes());
    }
}

/// Group the reachable elite roll results and record the masked materials that color them.
/// Cheap: no texture reads until a random elite picker is published.
fn swatches(
    rows: &[(u8, [u8; TRANSFORMS_BYTES])], selector_fx: bool,
    pose: &d2r_render::map_actor::ActorPose, reader: SwatchReader,
) -> Result<SwatchJob, String> {
    use super::elite_appearance::{choices, raw_faces};
    let order: Vec<(u8, u8)> = choices().map(|selector| (selector, raw_faces(selector))).collect();
    let groups = swatch::group_choices(&order, rows, selector_fx)?;
    let mut pairs = BTreeSet::new();
    for group in pose.meshes.iter().flat_map(|mesh| mesh.groups.iter()) {
        let Some(mask) = group.maps.get("MaskTexture").filter(|path| !path.is_empty()) else { continue };
        let albedo = group.maps.get("AlbedoTexture").filter(|path| !path.is_empty())
            .ok_or_else(|| format!("masked material group with {mask} has no AlbedoTexture"))?;
        pairs.insert((albedo.clone(), mask.clone()));
    }
    Ok(SwatchJob::new(groups, selector_fx, pairs, reader))
}

fn local_channels(read: &dyn Fn(&str) -> Result<Vec<u8>, String>, table: &str, entry: usize) -> Result<[u8; TRANSFORMS_BYTES], String> {
    let document: Value = serde_json::from_slice(&read(table)?).map_err(|error| format!("{table}: {error}"))?;
    local_palette_entry(&document, entry).ok_or_else(|| format!("{table}: invalid entry {entry}"))
}

fn local_palette_entry(document: &Value, entry: usize) -> Option<[u8; TRANSFORMS_BYTES]> {
    let transforms = document["entries"].get(entry)?.get("transforms")?.as_array()?;
    let [one, two, three] = transforms.as_slice() else { return None; };
    pack_channels([one, two, three])
}

fn pack_channels(rows: [&Value; 3]) -> Option<[u8; TRANSFORMS_BYTES]> {
    let mut channels = [0; TRANSFORMS_BYTES];
    let floats = rows.into_iter().flat_map(|row| TRANSFORM_FIELDS.iter().flat_map(move |field| {
        ["x", "y", "z", "w"].into_iter().map(move |axis| row[*field][axis].as_f64())
    }));
    for (bytes, value) in channels.chunks_exact_mut(4).zip(floats) {
        let value = value.map(|value| value as f32).filter(|value| value.is_finite())?;
        bytes.copy_from_slice(&value.to_le_bytes());
    }
    Some(channels)
}

fn global_channels(read: &dyn Fn(&str) -> Result<Vec<u8>, String>, entry: usize) -> Result<[u8; TRANSFORMS_BYTES], String> {
    static STOCK: OnceLock<Result<Vec<Option<[u8; TRANSFORMS_BYTES]>>, String>> = OnceLock::new();
    let path = super::elite_appearance::RANDOM_TRANSFORMS;
    let rows = STOCK.get_or_init(|| {
        let document: Value = serde_json::from_slice(&read(path)?).map_err(|error| format!("{path}: {error}"))?;
        let values = document["transforms"].as_array().ok_or_else(|| format!("{path}: no transforms list"))?;
        Ok(values.iter().map(|row| pack_channels([row; 3])).collect())
    }).as_ref().map_err(String::clone)?;
    rows.get(entry).copied().flatten().ok_or_else(|| format!("{path}: missing or invalid entry {entry}"))
}

#[cfg(test)]
mod tests {
    #[test]
    #[ignore = "loads the five original boss preview appearances"]
    fn bestiary_boss_appearance() {
        use super::Encounter;
        use super::super::load_monster_preview;
        use d2r_render::map_cold::{MASK_FLOOR_AT, TRANSFORMS_BYTES};

        let root = std::path::PathBuf::from(std::env::var_os("D2R_BESTIARY_CENSUS_REPO").expect("repository root"));
        let game = d2r_assets::gamefiles::require();
        let read = |path: &str| game.read(path).map_err(|error| error.to_string());
        let catalogue = d2r_ui::bestiary::load_catalogue(&read, None).unwrap();
        let mut diablo_channels = None;
        for (id, expected) in [
            ("andariel", None), ("uberandariel", Some(Encounter::Lilith)), ("diablo", None),
            ("diabloclone", Some(Encounter::DiabloClone)), ("uberdiablo", Some(Encounter::UberDiablo)),
        ] {
            let encounter = Encounter::from_monstats(id);
            assert_eq!(encounter, expected);
            let rig = &catalogue.tables.hd_dirs[id];
            let actor = load_monster_preview(&root, rig, None, None, encounter, false, &wgpu::Limits::default())
                .unwrap_or_else(|error| panic!("{id}: {error}"));
            assert!(actor.clouds.contains_key("neutral"), "{id}");
            assert_eq!(actor.appearance.as_ref().map(|look| look.encounter), expected);
            if let Some(appearance) = actor.appearance {
                assert_eq!(appearance.entry, 4, "{id}");
                let mut bank = vec![0xff; 28 * 1536];
                appearance.write_palette(&mut bank);
                let root16 = &bank[16 * 1536..17 * 1536];
                let packed = root16[..TRANSFORMS_BYTES].to_vec();
                assert_eq!(&root16[MASK_FLOOR_AT..MASK_FLOOR_AT + 4], &0f32.to_le_bytes());
                assert_eq!(&root16[TRANSFORMS_BYTES..MASK_FLOOR_AT], &[0xff; MASK_FLOOR_AT - TRANSFORMS_BYTES]);
                let pose = actor.set.pose("neutral", 0.).unwrap();
                let masks: std::collections::BTreeSet<_> = pose.meshes.iter()
                    .flat_map(|mesh| &mesh.groups)
                    .map(|group| &group.maps["MaskTexture"]).collect();
                assert!(masks.iter().any(|path| path.to_ascii_lowercase().contains("_ktint")),
                    "{id}: no installed colour mask in {masks:?}");
                assert!(masks.iter().all(|path|
                    actor.set.textures.metadata().iter().any(|texture| &texture.path == *path)
                        || appearance.masks.iter().any(|(texture, _)| texture == *path)), "{id}: missing mask upload source");
                if encounter == Some(Encounter::DiabloClone) {
                    diablo_channels = Some(packed);
                } else if encounter == Some(Encounter::UberDiablo) {
                    assert_eq!(Some(packed), diablo_channels);
                }
                println!("BOSS_APPEARANCE {id}, {rig}, variant {}, entry {}, masks {:?}, source skin meshes {}",
                    appearance.table, appearance.entry, masks, actor.set.skin.len());
            }
        }
        assert_ne!(Encounter::from_monstats("diabloclone"), Encounter::from_monstats("uberdiablo"));
    }

    #[test]
    #[ignore = "loads the original Baal rigs with their authored difficulty palettes"]
    fn bestiary_baal_source_palettes() {
        use super::{Encounter, material_pose};
        use super::super::load_monster_preview_for;

        let root = std::path::PathBuf::from(std::env::var_os("D2R_BESTIARY_CENSUS_REPO").expect("repository root"));
        let game = d2r_assets::gamefiles::require();
        let read = |path: &str| game.read(path).map_err(|error| error.to_string());
        let catalogue = d2r_ui::bestiary::load_catalogue(&read, None).unwrap();
        let tables = &catalogue.tables;
        // The stairs actor idles on an aliased clip (neutral -> neutral001) and loads no `neutral`.
        for (id, idle) in [("baalcrabstairs", "neutral001"), ("baalthrone", "neutral"), ("baalcrab", "neutral")] {
            let rig = &tables.hd_dirs[id];
            let row2 = tables.monstats2.find("Id", id);
            let authored: Vec<u8> = ["Utrans", "Utrans(N)", "Utrans(H)"].iter()
                .map(|column| tables.monstats2.get(row2.expect(id), column).parse().unwrap()).collect();
            assert_eq!(authored, [2, 3, 4], "{id}: installed Utrans/Utrans(N)/Utrans(H)");
            let mut palettes = Vec::new();
            for selector in authored {
                let actor = load_monster_preview_for(&root, rig, Some(id), None, None, Some(Encounter::SourceVariant(selector)), false, &wgpu::Limits::default())
                    .unwrap_or_else(|error| panic!("{id} {selector}: {error}"));
                let alias = actor.clip_aliases.get("neutral").map_or("neutral", String::as_str);
                assert_eq!(alias, idle, "{id}");
                assert!(actor.clouds.contains_key(idle), "{id}: preview poses {:?}", actor.clouds.keys().collect::<Vec<_>>());
                let appearance = actor.appearance.as_ref().unwrap_or_else(|| panic!("{id} {selector}: no authored palette"));
                assert_eq!(appearance.encounter, Encounter::SourceVariant(selector));
                assert_eq!(appearance.entry, usize::from(selector), "{id}");
                // Same model groups as the preview's idle pose: every masked group takes the palette.
                let pose = material_pose(&actor.set, idle).unwrap();
                let (mut masked, mut unmasked) = (Vec::new(), Vec::new());
                for (index, mesh) in pose.meshes.iter().enumerate() {
                    for group in &mesh.groups {
                        if group.maps.get("MaskTexture").is_some_and(|path| !path.is_empty()) { masked.push((index, group.first_index)); }
                        else { unmasked.push((index, group.first_index)); }
                    }
                }
                assert_eq!(appearance.masked_groups, masked, "{id}");
                assert_eq!(appearance.unmasked_groups, unmasked, "{id}");
                assert!(appearance.needs_variant_pipeline(), "{id} {selector}: identity palette");
                println!("BAAL_SOURCE_PALETTE {id} rig={rig} idle={idle} selector={selector} table={} entry={} masked={} unmasked={} choices={:?} clips={:?}",
                    appearance.table, appearance.entry, masked.len(), unmasked.len(), appearance.choice_selectors, actor.clouds.keys().collect::<Vec<_>>());
                palettes.push(appearance.channels);
            }
            assert!(palettes[0] != palettes[1] && palettes[1] != palettes[2] && palettes[0] != palettes[2], "{id}: 2/3/4 are not distinct");
        }
    }
}
