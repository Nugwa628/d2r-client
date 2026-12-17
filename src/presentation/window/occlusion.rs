//! presentation-client: what this frame's UI takes from the world pointer, before the world reads it. One record
//! feeds the hover title (`world_pointer::frame_target`), the ground item target (automap
//! `ground_pick::ground_frame`) and the world press (the NPC / stash pick, `world_drop`, `world_pickup`).
//!
//! Rules:
//! - `covered`: the rectangles the UI occupies this frame, placed from this frame's layouts before anything reads
//!   the pointer: the open panels (inventory, skill tree, advanced stats, Quest Log, stash, hireling, Party screen,
//!   waypoints, Horadric Cube, shop, the transaction box) and the hireling's party frame as drawn this frame (its
//!   portrait, its life bar and its name's drawn glyph bounds, `hireling::party_frame_rects`). A point inside one is
//!   UI, never world; the scene around the name text stays free.
//! - `over_widget`: a widget without a panel rectangle has the pointer: the hovered tile of the open skill choice,
//!   or the NPC menu box.
//! - `modal`: a modal holds the pointer (the window's `world_modal`: the drop gold dialog, the merchant's transaction
//!   box, the open NPC menu with its Talk rows or said subtitle). The press was already held by it (automap); the
//!   hover title and the ground target follow the same gate (AUTHORED: a title over a unit the press cannot reach
//!   would offer a click that does nothing). The NPC menu's box changes size between its rows and a subtitle; the
//!   gate does not depend on that size, so the frame a subtitle grows the box is held like every other.
//! - The ground item target wins the pointer over the hover title: with a label (or the item's own drawn box, won
//!   by the shared single pick) under the pointer the press picks the item up, so no unit title is drawn for it.
//! - Uncovered scene keeps the original drawn bounds: outside every rectangle, with no widget and no modal, the
//!   cursor reaches `frame_target` and `ground_frame` unchanged.

use d2r_ui::draw::Rect;

/// This frame's UI over the world (module note).
#[derive(Clone, Debug, Default)]
pub(super) struct Occlusion {
    pub covered: Vec<Rect>,
    pub over_widget: bool,
    /// the lower HUD art (`cursor_item::hud_covers`) or the open popped belt under the pointer
    pub over_hud: bool,
    pub modal: bool,
}

impl Occlusion {
    /// A drawn panel, the party frame or a widget has `cursor` (the world press's `over_panel`).
    pub fn over_panel(&self, cursor: [f32; 2]) -> bool {
        self.over_widget || self.covered.iter().any(|r| r.contains(cursor))
    }

    /// The world pointer of this frame (`world_pointer::window_cursor`): None outside the output, over the UI or
    /// under a modal.
    pub fn world_cursor(&self, cursor: [f32; 2], size: [f32; 2]) -> Option<[f32; 2]> {
        self.world_cursor_in(cursor, Rect::new(0., 0., size[0], size[1]))
    }

    /// World pointer constrained to `viewport` (e.g. a pillarboxed Classic viewport), rejecting UI and modal hits.
    pub fn world_cursor_in(&self, cursor: [f32; 2], viewport: Rect) -> Option<[f32; 2]> {
        let occluded = self.modal || self.over_panel(cursor) || self.over_hud;
        (viewport.contains(cursor) && !occluded).then_some(cursor)
    }
}

/// The hover title's pointer: the world pointer unless the frame's ground item target took it (module note).
pub(super) fn title_cursor(world: Option<[f32; 2]>, ground_target: bool) -> Option<[f32; 2]> {
    world.filter(|_| !ground_target)
}

#[cfg(test)]
mod tests {
    //! AUTHORED fixture: drawn boxes, panel rectangles and one ground label through ordinary panel transitions. Each
    //! frame runs the window's order: occlusion, ground frame, title, press. The party frame's name step uses the
    //! installed panel's own draw (layout and fonts read locally; that step is skipped without the game archives).
    use super::*;
    use crate::ground_pick::{ground_frame, GroundKey};
    use crate::monster_view::ActorKey;
    use crate::presentation::npc_menu::talk_target;
    use crate::npc_pick::{TownNpc, TownNpcList};
    use crate::presentation::{TargetRank, TargetView, WorldPicks};
    use crate::stash_pick::ObjectKey;
    use crate::world_pointer::{frame_target, operate_target, PointerSnapshot, PointerUnit};
    use d2r_ui::ground_labels::{layout_with, GroundLabel};
    use d2r_ui::item_tooltip::Tint;
    use d2r_ui::monster_target::PickCandidate;
    use d2_gs::monsters::ServerUnitId;

    const SIZE: [f32; 2] = [1920., 1080.];

    #[derive(Debug, PartialEq)]
    enum Press {
        Npc(ActorKey),
        Stash(ObjectKey),
        Item(GroundKey),
        Nothing,
    }

    struct Scene {
        picks: WorldPicks,
        pointer: PointerSnapshot,
        town: TownNpcList,
        items: Vec<PickCandidate<GroundKey>>,
        labels: Vec<GroundLabel<GroundKey>>,
    }

    fn key(id: u32) -> ActorKey {
        ActorKey { id: ServerUnitId(id), spawn: 1 }
    }

    const AXE: GroundKey = GroundKey { id: 30, spawn: 1 };
    const STASH: ObjectKey = ObjectKey { guid: 9, generation: 1 };

    /// Gheed (200, a town NPC) at x 100..140, y 100..200; a Fallen (201) at x 900; a Rogue (202) behind the party
    /// frame at x 0..90; the stash at x 300; an axe dropped at Gheed's feet (box y 190..210, label above it).
    fn scene() -> Scene {
        let monster = |id, rect| PickCandidate { key: key(id), rect, depth: 1., selectable: true };
        let picks = WorldPicks {
            monsters: vec![monster(200, Rect::new(100., 100., 40., 100.)), monster(201, Rect::new(900., 100., 40., 80.)), monster(202, Rect::new(0., 0., 90., 90.))],
            objects: vec![PickCandidate { key: STASH, rect: Rect::new(300., 100., 40., 40.), depth: 1., selectable: true }],
        };
        let unit = |id, name: &str, interact| PointerUnit {
            key: key(id),
            depth: 1.,
            hoverable: true, corpse: false, allied_pet: false,
            owned_pet_assignment: None, pet: false,
            interact,
            title: Some(TargetView { name: name.into(), life: 1., rank: TargetRank::Normal, corpse: false, descriptor: None, immunity_masks: [0; 3] }),
        };
        let pointer = PointerSnapshot { player: None, units: vec![unit(200, "Gheed", true), unit(201, "Fallen", false), unit(202, "Rogue", false)], objects: Vec::new(), ..Default::default() };
        let menu = d2_gs::npc_menu::menu_of(147).unwrap();
        let town = TownNpcList { npcs: vec![TownNpc { key: key(200), guid: 200, class: 147, title: None, menu }] };
        let axe_box = Rect::new(110., 190., 20., 20.);
        Scene {
            picks,
            pointer,
            town,
            items: vec![PickCandidate { key: AXE, rect: axe_box, depth: 0.5, selectable: true }],
            labels: vec![GroundLabel { key: AXE, text: "Axe".into(), tint: Tint::Default, bounds: axe_box, depth: 0.5 }],
        }
    }

    /// One window frame at `cursor` with Show Items held: (title name, what a left press does).
    fn frame(s: &Scene, occ: &Occlusion, cursor: [f32; 2]) -> (Option<String>, Press) {
        let world = occ.world_cursor(cursor, SIZE);
        let layout = |l: &[&GroundLabel<GroundKey>]| layout_with(l, |t| 10. * t.chars().count() as f32, 20., [0.; 4], SIZE);
        let ground = ground_frame(Some(&s.picks), &s.items, &s.labels, world, &occ.covered, true, layout).target;
        let title = frame_target(Some(&s.pointer), Some(&s.picks), title_cursor(world, ground.is_some()), &occ.covered, None).map(|t| t.name);
        // The window's press gate: not over a panel or widget, not on the HUD art, no modal.
        let free = !occ.over_panel(cursor) && !occ.over_hud && !occ.modal;
        let press = match (free, ground) {
            (false, _) => Press::Nothing,
            (true, Some(item)) => Press::Item(item),
            (true, None) => talk_target(&s.picks, &s.town, cursor)
                .map(Press::Npc)
                .or_else(|| operate_target(&s.picks, cursor).map(Press::Stash))
                .unwrap_or(Press::Nothing),
        };
        (title, press)
    }

    /// The hireling party frame as the installed panel draws it (`HireablesFrame::draw`, 1920 x 1080, installed
    /// layout and fonts; the name is the Act 2 hireling's of ui's installed test).
    fn installed_party_frame() -> d2r_ui::hireables_panel::DrawnEntry {
        use d2r_ui::assets::{Assets, GameReader};
        use d2r_ui::hireables_panel::{HireablesFrame, HireablesLayout};
        use d2r_ui::text::Fonts;
        use d2r_ui::ui::{Input, Ui, UiState};
        d2r_assets::gamefiles::require();
        let assets = Assets::load(Box::new(GameReader::new().expect("the installed game files"))).expect("installed UI assets");
        let layout = HireablesLayout::load(&assets).expect("installed hireables layout");
        let mut fonts = Fonts::new(&assets).expect("installed fonts");
        let (input, mut state) = (Input::default(), UiState::default());
        let mut ui = Ui::new(&assets, &mut fonts, &input, &mut state, SIZE[0] as u32, SIZE[1] as u32);
        let frame = HireablesFrame { present: true, draw_hp: true, life_percent: Some(100), icon: Some("act2hireableicon"), name: Some("Rasan") };
        frame.draw(&mut ui, &layout)
    }

    /// The name-only step: a unit drawn under the party frame's name (its box grown by 30 px, derived from the drawn
    /// name, not placed by hand); a pixel of the name is UI, scene beside the text keeps the title.
    fn name_only_step(name: Rect, frame_rects: &[Rect]) {
        let grown = Rect::new(name.x - 30., name.y - 30., name.w + 60., name.h + 60.);
        let s = Scene {
            picks: WorldPicks { monsters: vec![PickCandidate { key: key(203), rect: grown, depth: 1., selectable: true }], objects: Vec::new() },
            pointer: PointerSnapshot {
                player: None,
                units: vec![PointerUnit {
                    key: key(203),
                    depth: 1.,
                    hoverable: true, corpse: false, allied_pet: false,
                    owned_pet_assignment: None, pet: false,
                    interact: false,
                    title: Some(TargetView { name: "Fallen".into(), life: 1., rank: TargetRank::Normal, corpse: false, descriptor: None, immunity_masks: [0; 3] }),
                }],
                objects: Vec::new(),
                ..Default::default()
            },
            town: TownNpcList { npcs: Vec::new() },
            items: Vec::new(),
            labels: Vec::new(),
        };
        let free_of_frame = |p: [f32; 2]| !frame_rects.iter().any(|r| r.contains(p));
        let grid = |r: Rect, out: f32| {
            let (xs, ys) = ([r.x - out, r.x + r.w * 0.5, r.right() + out], [r.y - out, r.y + r.h * 0.5, r.bottom() + out]);
            xs.into_iter().flat_map(move |x| ys.into_iter().map(move |y| [x, y])).collect::<Vec<_>>()
        };
        // a pixel of the name only (inside its drawn box, outside the portrait and the bar)
        let on_name = (1..8)
            .flat_map(|i| (1..4).map(move |j| [name.x + name.w * i as f32 / 8., name.y + name.h * j as f32 / 4.]))
            .find(|p| frame_rects.iter().filter(|r| r.contains(*p)).count() == 1)
            .expect("a pixel only the name covers");
        // scene right beside the text, under the same unit
        let beside = grid(name, 10.).into_iter().find(|p| grown.contains(*p) && !name.contains(*p) && free_of_frame(*p)).expect("free scene beside the name");
        let drawn = Occlusion { covered: frame_rects.to_vec(), ..Occlusion::default() };
        let name_only = Occlusion { covered: vec![name], ..Occlusion::default() };
        assert_eq!(frame(&s, &drawn, on_name), (None, Press::Nothing), "the name's pixels are UI");
        assert_eq!(frame(&s, &name_only, on_name), (None, Press::Nothing), "the name alone covers them");
        assert_eq!(frame(&s, &drawn, beside).0, Some("Fallen".to_string()), "scene around the text stays free");
        assert_eq!(frame(&s, &Occlusion::default(), on_name).0, Some("Fallen".to_string()), "no frame drawn: the unit's own bounds");
    }

    fn label_point(s: &Scene) -> [f32; 2] {
        let layout = |l: &[&GroundLabel<GroundKey>]| layout_with(l, |t| 10. * t.chars().count() as f32, 20., [0.; 4], SIZE);
        let shown: Vec<_> = s.labels.iter().collect();
        let r = layout(&shown)[0].rect;
        [r.x + 2., r.y + 2.]
    }

    #[test]
    fn ordinary_panel_transitions_keep_ui_pixels_from_the_world_and_free_scene_on_its_drawn_bounds() {
        let s = scene();
        let (on_gheed, on_fallen, on_stash, on_rogue_free, on_portrait) = ([120., 120.], [920., 120.], [320., 120.], [80., 80.], [30., 30.]);
        let on_label = label_point(&s);
        assert!(s.picks.monsters[0].rect.contains(on_label) && !s.items[0].rect.contains(on_label), "the label lies over Gheed");
        let name = |n: &str| Some(n.to_string());
        let closed = Occlusion::default();
        let closed_frame = |at| frame(&s, &closed, at);

        // Nothing open: the drawn bounds decide; the label takes Gheed's pixels from the title and the press.
        assert_eq!(closed_frame(on_gheed), (name("Gheed"), Press::Npc(key(200))));
        assert_eq!(closed_frame([139., 120.]).0, name("Gheed"));
        assert_eq!(closed_frame([141., 120.]), (None, Press::Nothing), "just outside the drawn box");
        assert_eq!(closed_frame(on_stash), (None, Press::Stash(STASH)), "objects have no title (UNRESOLVED)");
        assert_eq!(closed_frame(on_fallen), (name("Fallen"), Press::Nothing), "not a town NPC: its owners' press");
        assert_eq!(closed_frame(on_label), (None, Press::Item(AXE)));
        assert_eq!(closed_frame(on_portrait), (name("Rogue"), Press::Nothing));

        // The Party screen, then the Horadric Cube, in the left place: its pixels are UI; free scene keeps hovering.
        let left = Rect::new(0., 0., 400., 600.);
        for panel in ["party", "cube"] {
            let occ = Occlusion { covered: vec![left], ..Occlusion::default() };
            for at in [on_gheed, on_stash, on_label, on_portrait] {
                assert_eq!(frame(&s, &occ, at), (None, Press::Nothing), "{panel} {at:?}");
            }
            assert_eq!(frame(&s, &occ, on_fallen).0, name("Fallen"), "{panel}: uncovered scene");
        }

        // The hireling's party frame drawn this frame (portrait 10..70, bar under it): only its own pixels.
        let party_frame = Occlusion { covered: vec![Rect::new(10., 10., 60., 60.), Rect::new(10., 72., 60., 6.)], ..Occlusion::default() };
        assert_eq!(frame(&s, &party_frame, on_portrait), (None, Press::Nothing));
        assert_eq!(frame(&s, &party_frame, [30., 75.]), (None, Press::Nothing), "the life bar");
        assert_eq!(frame(&s, &party_frame, on_rogue_free).0, name("Rogue"), "beside the frame");
        assert_eq!(frame(&s, &party_frame, on_gheed), (name("Gheed"), Press::Npc(key(200))));
        // Its name: the installed draw's glyph bounds (`DrawnEntry::name`), through the window's own rect list.
        let drawn = installed_party_frame();
        let rects = crate::presentation::hireling::party_frame_rects(&drawn);
        name_only_step(drawn.name.expect("the installed frame draws the name"), &rects);

        // The NPC menu opens (its rows' box), then Talk says a line (a larger subtitle box): modal in every frame,
        // also at a point the larger box covers for the first time.
        let menu_box = Rect::new(860., 440., 200., 100.);
        let subtitle_box = Rect::new(660., 340., 600., 200.);
        for (stage, b) in [("menu rows", menu_box), ("Talk subtitle", subtitle_box)] {
            let occ = Occlusion { modal: true, ..Occlusion::default() };
            let inside_new = [b.x + 5., b.y + 5.];
            for at in [on_gheed, on_fallen, on_stash, on_label, inside_new] {
                assert_eq!(frame(&s, &occ, at), (None, Press::Nothing), "{stage} {at:?}");
            }
        }

        // The drop gold dialog and the merchant's transaction box: modal over everything.
        let modal = Occlusion { modal: true, ..Occlusion::default() };
        for at in [on_gheed, on_fallen, on_stash, on_label] {
            assert_eq!(frame(&s, &modal, at), (None, Press::Nothing), "{at:?}");
        }

        // The open skill choice's hovered tile over Gheed: a widget pixel.
        let tile = Occlusion { over_widget: true, ..Occlusion::default() };
        assert_eq!(frame(&s, &tile, on_gheed), (None, Press::Nothing));
        // The lower HUD art.
        let hud = Occlusion { over_hud: true, ..Occlusion::default() };
        assert_eq!(frame(&s, &hud, on_gheed), (None, Press::Nothing));

        // Everything closed again: exactly the first frame's answers.
        for at in [on_gheed, on_fallen, on_stash, on_label, on_portrait, [141., 120.]] {
            assert_eq!(frame(&s, &closed, at), closed_frame(at), "{at:?}");
        }
        assert_eq!(frame(&s, &closed, [1930., 120.]).0, None, "outside the output");
    }

    #[test]
    fn world_cursor_in_rejects_classic_pillarbox_bars_and_accepts_interior() {
        let viewport = Rect::new(240., 0., 1440., 1080.);
        let open = Occlusion::default();

        assert_eq!(open.world_cursor_in([100., 540.], viewport), None, "left pillarbox rejected");
        assert_eq!(open.world_cursor_in([239.9, 540.], viewport), None, "just left of viewport rejected");
        assert_eq!(open.world_cursor_in([1800., 540.], viewport), None, "right pillarbox rejected");
        assert_eq!(open.world_cursor_in([1680., 540.], viewport), None, "exclusive right edge rejected");
        assert_eq!(open.world_cursor_in([1600., 540.], viewport), Some([1600., 540.]), "right-edge interior accepted");
        assert_eq!(open.world_cursor_in([240., 0.], viewport), Some([240., 0.]), "top-left viewport corner accepted");

        let panel = Occlusion { covered: vec![Rect::new(1550., 500., 100., 100.)], ..Occlusion::default() };
        assert_eq!(panel.world_cursor_in([1600., 540.], viewport), None, "panel inside viewport occludes");
        assert_eq!(Occlusion { over_widget: true, ..Occlusion::default() }.world_cursor_in([1600., 540.], viewport), None);
        assert_eq!(Occlusion { over_hud: true, ..Occlusion::default() }.world_cursor_in([1600., 540.], viewport), None);
        assert_eq!(Occlusion { modal: true, ..Occlusion::default() }.world_cursor_in([1600., 540.], viewport), None);
    }
}
