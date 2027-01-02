//! Ordinary connected object titles from installed rows and the frame that drew their supplier.

use std::collections::HashMap;
use std::sync::Arc;

use d2r_ui::draw::Rect;

use crate::monster_view::ViewPan;
use crate::presentation::WorldPicks;
use crate::stash_pick::{ObjectKey, ObjectRow};
use crate::world_pointer::PointerSnapshot;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObjectLabelMeta {
    text: Arc<str>,
    name_offset: i32,
}

const SEWER_CHEST_RECORD: u16 = 246;
const SEWER_CHEST_KEY: &str = "ratnest";
const ITEM_NAMES: &str = "data/local/lng/strings/item-names.json";
const OPERATE_WAYPOINT: i32 = 23;

/// Allow waypoints picked via classic selection
/// fallback (when no HD drawn box/root is present) to anchor their localized `"Waypoint"` hover label from the
/// projected classic waypoint root, and fall back to case-insensitive / `"Waypoint"` string lookup for `OperateFn == 23`.
/// `D2R_WAYPOINT_HOVER_FIX=0` disables.
pub(crate) fn waypoint_hover_fix_on() -> bool {
    std::env::var("D2R_WAYPOINT_HOVER_FIX").as_deref() != Ok("0")
}

const MONSTER_NAMES: &str = "data/local/lng/strings/monsters.json";

/// Fall back to installed `item-names.json` / `monsters.json` for selectable
/// containers/corpses whose `objects.txt` `Name` lives outside `objects.json` (e.g. Tristram `wirt's body`
/// rec=268 -> `"Wirt's body"`, `ratnest` rec=244 -> `"Rat's Nest"`, `jug` rec=142..143 -> `"Jug"`, `bed`
/// rec=247..248/289 -> `"Bed"`, `TrappedSoul` rec=380..384 -> `"Trapped Soul"`, `skeleton` rec=158/171 ->
/// `"Skeleton"`), excluding `Dummy`/`dummy` rows. Off: `D2R_OBJECT_ITEM_LABELS=0`.
pub fn item_label_fallback_on() -> bool {
    std::env::var("D2R_OBJECT_ITEM_LABELS").map_or(true, |v| v.trim() != "0")
}

type Labels = HashMap<String, Option<Arc<str>>>;

#[derive(Default)]
pub(crate) struct ObjectLabelCatalog {
    objects: Labels,
    sewer_chest: Option<Arc<str>>,
    item_fallback: Labels,
}

impl ObjectLabelCatalog {
    pub(crate) fn parse(bytes: &[u8], language: &str) -> Result<Self, String> {
        Ok(Self {
            objects: Self::read_labels(bytes, language, |_| true)?,
            sewer_chest: None,
            item_fallback: Labels::new(),
        })
    }

    pub(crate) fn add_fallback(&mut self, bytes: &[u8], language: &str) -> Result<(), String> {
        let extra = Self::read_labels(bytes, language, |k| !k.eq_ignore_ascii_case("dummy"))?;
        for (k, v) in extra {
            if !self.objects.contains_key(&k) {
                self.item_fallback.entry(k).or_insert(v);
            }
        }
        Ok(())
    }

    fn read_labels(bytes: &[u8], language: &str, keep: impl Fn(&str) -> bool) -> Result<Labels, String> {
        let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
        let table: serde_json::Value = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
        let rows = table
            .as_array()
            .ok_or("object strings table must be an array")?;
        let mut out = Labels::new();
        for row in rows {
            let Some(key) = row["Key"].as_str().filter(|s| !s.trim().is_empty() && keep(s)) else {
                continue;
            };
            let text = row[language]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .map(Arc::from);
            out
                .entry(key.to_owned())
                .and_modify(|v| *v = None)
                .or_insert(text);
        }
        Ok(out)
    }

    fn sewer_chest_text(&self, bytes: &[u8], language: &str) -> Result<Option<Arc<str>>, String> {
        // The installed object row uses a key in the shared string namespace.
        // Retain only its attested item-name entry. A collision has no unique title.
        let items = Self::read_labels(bytes, language, |k| k == SEWER_CHEST_KEY)?;
        Ok(match (self.objects.get(SEWER_CHEST_KEY), items.get(SEWER_CHEST_KEY)) {
            (Some(title), None) | (None, Some(title)) => title.clone(),
            _ => None,
        })
    }

    pub(crate) fn load_namespaced(&mut self, files: &dyn d2r_assets::item_catalog::CatalogFiles, language: &str) {
        let mut paths = files.namespaced_strings();
        paths.sort_unstable_by_key(|p| p.replace('\\', "/").to_ascii_lowercase());
        paths.dedup();
        let mut overlay = HashMap::new();
        for rel in &paths {
            if let Ok(bytes) = files.read(rel) {
                d2r_assets::item_catalog::insert_namespaced_strings(&mut overlay, rel, &bytes, language);
            }
        }
        for (key, value) in overlay {
            if !key.eq_ignore_ascii_case("dummy") && !value.trim().is_empty() {
                let text: Arc<str> = Arc::from(value);
                if key == SEWER_CHEST_KEY {
                    self.sewer_chest = Some(Arc::clone(&text));
                }
                self.objects.insert(key, Some(text));
            }
        }
    }

    #[cfg(feature = "world")]
    pub(crate) fn from_active() -> Self {
        let Some(files) = d2r_assets::gamefiles::active() else {
            return Self::default();
        };
        let path = crate::portal_pick::OBJECT_STRINGS;
        let language = crate::wire::strings::LANGUAGE;
        let mut catalog = match files
            .read(path)
            .map_err(|e| e.to_string())
            .and_then(|bytes| Self::parse(&bytes, language))
        {
            Ok(catalog) => catalog,
            Err(error) => {
                eprintln!("object hover: {path} unavailable ({error})");
                return Self::default();
            }
        };
        match files.read(ITEM_NAMES).map_err(|e| e.to_string()) {
            Ok(bytes) => {
                match catalog.sewer_chest_text(&bytes, language) {
                    Ok(title) => catalog.sewer_chest = title,
                    Err(error) => eprintln!("object hover: {ITEM_NAMES} unavailable ({error})"),
                }
                if item_label_fallback_on() {
                    let _ = catalog.add_fallback(&bytes, language);
                }
            }
            Err(error) => eprintln!("object hover: {ITEM_NAMES} unavailable ({error})"),
        }
        if item_label_fallback_on()
            && let Ok(bytes) = files.read(MONSTER_NAMES)
        {
            let _ = catalog.add_fallback(&bytes, language);
        }
        catalog.load_namespaced(files, language);
        catalog
    }

    /// The English waypoint title joins the localized level and object names with a space.
    /// The installed strings provide `Waypoint` (objects.json id 22526) but no combined format.
    /// Word order in other locales is unresolved.
    pub(crate) fn titled(meta: ObjectLabelMeta, level_name: Option<String>) -> ObjectLabelMeta {
        match level_name {
            Some(level) if waypoint_level_title_on() => ObjectLabelMeta { text: Arc::from(format!("{level} {}", meta.text)), name_offset: meta.name_offset },
            _ => meta,
        }
    }

    pub(crate) fn container_title(&self, row: &ObjectRow, locked_chest: bool) -> Option<ObjectLabelMeta> {
        if locked_chest && let Some(Some(text)) = self.objects.get("lockedchest") {
            return Some(ObjectLabelMeta { text: Arc::clone(text), name_offset: row.name_offset });
        }
        self.resolve(row)
    }

    pub(crate) fn resolve(&self, row: &ObjectRow) -> Option<ObjectLabelMeta> {
        let text = if row.record == SEWER_CHEST_RECORD && row.name == SEWER_CHEST_KEY {
            self.sewer_chest.as_ref()?
        } else if let Some(exact) = self.objects.get(&row.name).and_then(|v| v.as_ref()) {
            exact
        } else if row.operate_fn == OPERATE_WAYPOINT && waypoint_hover_fix_on() {
            self.objects
                .iter()
                .find_map(|(k, v)| k.eq_ignore_ascii_case(&row.name).then(|| v.as_ref()).flatten())
                .or_else(|| self.objects.get("Waypoint").and_then(|v| v.as_ref()))
                .or_else(|| self.objects.get("waypoint").and_then(|v| v.as_ref()))?
        } else if item_label_fallback_on() && !row.name.eq_ignore_ascii_case("dummy") {
            self.item_fallback.get(&row.name)?.as_ref()?
        } else {
            return None;
        };
        Some(ObjectLabelMeta {
            text: Arc::clone(text),
            name_offset: row.name_offset,
        })
    }
}

/// `D2R_WAYPOINT_LEVEL_TITLE=0` shows the bare object name (`Waypoint`) as before.
fn waypoint_level_title_on() -> bool {
    std::env::var("D2R_WAYPOINT_LEVEL_TITLE").map_or(true, |v| v.trim() != "0")
}

/// Duplicate raw rows are ambiguous even when they agree.
fn one<const N: usize>(rows: &[(u64, [f32; N])], key: u64) -> Option<[f32; N]> {
    let mut found = rows.iter().filter(|(candidate, _)| *candidate == key);
    let (_, values) = found.next()?;
    (found.next().is_none() && values.iter().all(|v| v.is_finite())).then_some(*values)
}

/// `key` is the current, already occlusion-checked live cursor winner. Raw rows and picks
/// come from the same presented frame. Substituted pick areas cannot furnish a label anchor.
pub(crate) fn rendered_label(
    key: ObjectKey,
    pointer: &PointerSnapshot,
    picks: &WorldPicks,
    boxes: &[(u64, [f32; 4])],
    roots: &[(u64, [f32; 2])],
    extent: [f32; 2],
) -> Option<(String, [f32; 2])> {
    rendered_label_why(key, pointer, picks, boxes, roots, extent).ok()
}

/// [`rendered_label`] with the failed check named (the drharro scripted hover logs it).
pub(crate) fn rendered_label_why(
    key: ObjectKey,
    pointer: &PointerSnapshot,
    picks: &WorldPicks,
    boxes: &[(u64, [f32; 4])],
    roots: &[(u64, [f32; 2])],
    extent: [f32; 2],
) -> Result<(String, [f32; 2]), &'static str> {
    rendered_label_why_in_view(key, pointer, picks, boxes, roots, extent, None)
}

/// [`rendered_label_why`] with an optional camera focus override (`pick_focus`) so waypoints picked via
/// `classic_select` fallback (e.g. Act V Frigid Highlands when HD bounds/roots are absent) still anchor their label.
pub fn rendered_label_why_in_view(
    key: ObjectKey,
    pointer: &PointerSnapshot,
    picks: &WorldPicks,
    boxes: &[(u64, [f32; 4])],
    roots: &[(u64, [f32; 2])],
    extent: [f32; 2],
    focus: Option<[f32; 2]>,
) -> Result<(String, [f32; 2]), &'static str> {
    if !extent.into_iter().all(|edge| edge.is_finite() && edge > 0.) {
        return Err("extent");
    }
    if pointer.objects.iter().filter(|object| object.key == key).count() != 1 {
        return Err("pointer object not unique");
    }
    let label = pointer.object_labels.get(&key).ok_or("no label row")?;
    let supplier = key.supplier_key().ok_or("no supplier key")?;
    let mut candidates = picks.objects.iter().filter(|candidate| candidate.key == key);
    let picked = candidates.next().ok_or("no pick")?;
    if candidates.next().is_some() {
        return Err("duplicate picks");
    }
    if !picked.selectable {
        return Err("pick not selectable");
    }
    let mut view = pointer.view(extent, ViewPan::Closed).ok_or("no view")?;
    if let Some(f) = focus {
        view.focus = f;
    }
    let scale = view.scale();
    if let Some([x, y, w, h]) = one(boxes, supplier) {
        if w <= 0. || h <= 0. {
            return Err("empty drawn box");
        }
        if picked.rect != Rect::new(x, y, w, h) && !classic_widened(pointer, key, picked.rect, Rect::new(x, y, w, h)) {
            return Err("pick area is not the drawn box");
        }
        let [rx, ry] = match one(roots, supplier) {
            Some(root) => root,
            None if waypoint_hover_fix_on() => {
                let classic = pointer.classic_select.iter().find(|c| c.key == key).ok_or("root missing or duplicated")?;
                view.project(classic.subtile, 0.0).ok_or("root missing or duplicated")?
            }
            None => return Err("root missing or duplicated"),
        };
        let bottom = ry + label.name_offset as f32 * scale;
        return if bottom.is_finite() { Ok((label.text.to_string(), [rx, bottom])) } else { Err("anchor not finite") };
    }
    if waypoint_hover_fix_on()
        && let Some(classic) = pointer.classic_select.iter().find(|c| c.key == key)
        && let Some(classic_rect) = classic.screen_rect(&view)
    {
        const EPS: f32 = 0.5;
        let matches_classic = (picked.rect.x - classic_rect.x).abs() <= EPS
            && (picked.rect.y - classic_rect.y).abs() <= EPS
            && (picked.rect.w - classic_rect.w).abs() <= EPS
            && (picked.rect.h - classic_rect.h).abs() <= EPS;
        if matches_classic {
            let [rx, ry] = view.project(classic.subtile, 0.0).ok_or("root missing or duplicated")?;
            let bottom = ry + label.name_offset as f32 * scale;
            return if bottom.is_finite() { Ok((label.text.to_string(), [rx, bottom])) } else { Err("anchor not finite") };
        }
    }
    Err("drawn box missing or duplicated")
}

/// Waypoint picks can include the classic platform beyond the drawn bounds. Accept the wider
/// area only if it contains the drawn box and the same key has a published classic box
/// (`stash_pick::object_candidates_with`). The label stays anchored to the drawn root.
/// `D2R_WAYPOINT_TITLE=0` requires an exact match.
fn classic_widened(pointer: &PointerSnapshot, key: ObjectKey, pick: Rect, drawn: Rect) -> bool {
    if std::env::var("D2R_WAYPOINT_TITLE").is_ok_and(|v| v.trim() == "0") || !pointer.classic_select.iter().any(|c| c.key == key) {
        return false;
    }
    // The union stores its size as x1 - x0, so x + w can miss the drawn edge by a rounding step while the camera
    // scrolls. A hundredth of a pixel absorbs the rounding error.
    const EPS: f32 = 0.01;
    pick.x <= drawn.x + EPS && pick.y <= drawn.y + EPS && pick.x + pick.w + EPS >= drawn.x + drawn.w && pick.y + pick.h + EPS >= drawn.y + drawn.h
}

/// drharro test driver: log each change of the scripted hover label's outcome.
pub fn note_scripted(key: ObjectKey, failed: Option<&'static str>) {
    static LAST: std::sync::Mutex<Option<(ObjectKey, Option<&'static str>)>> = std::sync::Mutex::new(None);
    let Ok(mut last) = LAST.lock() else { return };
    if *last != Some((key, failed)) {
        eprintln!("object hover: scripted {key:?}: {}", failed.map_or("label drawn".to_string(), |f| format!("no label ({f})")));
        *last = Some((key, failed));
    }
}

#[cfg(test)]
#[path = "object_labels/tests.rs"]
mod tests;

#[cfg(test)]
mod namespaced_tests {
    use std::collections::HashMap;

    use d2r_assets::item_catalog::CatalogFiles;

    use super::ObjectLabelCatalog;
    use crate::stash_pick::ObjectRow;

    struct MemFiles {
        files: HashMap<&'static str, &'static str>,
        namespaced: Vec<String>,
    }

    impl CatalogFiles for MemFiles {
        fn read(&self, rel: &str) -> Result<Vec<u8>, String> {
            self.files.get(rel).map(|s| s.as_bytes().to_vec()).ok_or_else(|| format!("{rel}: missing"))
        }
        fn contains(&self, rel: &str) -> bool {
            self.files.contains_key(rel)
        }
        fn namespaced_strings(&self) -> Vec<String> {
            self.namespaced.clone()
        }
    }

    fn row(name: &str) -> ObjectRow {
        ObjectRow {
            record: 100,
            class: "Obj".into(),
            name: name.into(),
            token: "xx".into(),
            selectable: [true; 8],
            size: [1, 1],
            name_offset: -40,
            operate_fn: 0,
            operate_ms: None,
        }
    }

    #[test]
    fn namespaced_strings_override_object_labels_and_skip_dummy() {
        let ns_path = "data/local/lng/strings/samplepack/objects.json";
        let files = MemFiles {
            files: HashMap::from([(
                ns_path,
                r#"[{"Key":"d2r:Chest","enUS":"Relic Chest"},{"Key":"AltarKey","enUS":"Sun Altar"},{"Key":"Dummy","enUS":"Should Ignore"}]"#,
            )]),
            namespaced: vec![ns_path.to_owned()],
        };
        let mut catalog = ObjectLabelCatalog::parse(br#"[{"Key":"Chest","enUS":"Chest"}]"#, "enUS").unwrap();
        catalog.load_namespaced(&files, "enUS");
        assert_eq!(catalog.resolve(&row("Chest")).map(|m| m.text.to_string()).as_deref(), Some("Relic Chest"));
        assert_eq!(catalog.resolve(&row("samplepack:AltarKey")).map(|m| m.text.to_string()).as_deref(), Some("Sun Altar"));
        assert_eq!(catalog.resolve(&row("Dummy")), None);
    }
}
