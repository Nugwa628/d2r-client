use super::*;
use crate::wire::{Facts, state_overlays::{OverlayRef, OverlayRows}, unit_overlays::{self, UnitOverlays}};
use d2_gs::d2gs::{Position, WorldEvent};
use d2_gs::monsters::{Life128, MonsterAssign, MonsterClassId, MonsterPacket, UnitRef};

mod ground_reuse;

fn hero() -> ClientWorld {
    let mut world = ClientWorld::new("Owner");
    world.apply(&WorldEvent::PlayerAssigned { id: 8, class: 1, name: b"Owner".to_vec(), position: Position { x: 10, y: 20 } });
    world
}

#[test]
fn unit_overlay_original_queue_fans_out_sound_and_binds_the_exact_row() {
    let world = hero();
    let facts = Facts { world: &world, now_ms: 0 };
    let mut queue = UnitOverlays::default();
    let mut table = String::from("overlay\tCharacter\t1ofN\n");
    for id in 0..=152_u16 {
        if let Some(asset) = OVERLAY_ASSETS.iter().find(|row| row.id == id) {
            let folder = asset.definition.rsplit_once('/').unwrap().0.rsplit_once('/').unwrap().1;
            table.push_str(&format!("{}\t{folder}\t1\n", asset.name));
        } else {
            table.push_str(&format!("unused{id}\tcommon\t1\n"));
        }
    }
    let rows = OverlayRows::parse(table.as_bytes()).unwrap();
    let packet = |unit: u8, id: u32, overlay: u16| [&[0x11, unit][..], &id.to_le_bytes(), &overlay.to_le_bytes()].concat();
    for (unit, id, overlay) in [(0, 8, 151), (0, 9, 152), (0, 9, 88)] {
        assert!(queue.on_frame(&packet(unit, id, overlay), &facts, |id| id == 9, Some(rows.len())));
    }
    assert!(!queue.on_frame(&packet(0, 8, u16::MAX), &facts, |_| false, Some(rows.len())));
    assert!(!queue.on_frame(&packet(0, 10, 151), &facts, |_| false, Some(rows.len())));
    let mut missing = Vec::new();
    let cues = unit_overlays::resolve(std::mem::take(&mut queue.pending), &rows, &mut missing);
    assert!(missing.is_empty());
    let visuals: Vec<_> = cues.iter().map(|cue| bind_overlay(cue, &world, |id| (id == 9).then_some(12)).unwrap()).collect();
    assert!(matches!(visuals[0].owner, OverlayRecipient::Local { id: 8, .. }));
    assert_eq!(visuals[1].owner, OverlayRecipient::OtherPlayer { id: 9, generation: 12 });
    assert_eq!(visuals[2].asset, *OVERLAY_ASSETS.iter().find(|a| a.id == 88).expect("energyshieldhit1 in OVERLAY_ASSETS"));
    assert!(visuals[2].asset.definition.ends_with("energyshieldhit_1.json"));
    assert_eq!(cues.iter().map(|c| c.sound).collect::<Vec<_>>(), [Some("impact_steal_life"), Some("impact_steal_mana"), None]);

    let mut forged = cues[2].clone();
    forged.overlay.path = "data/hd/overlays/sorceress/energyshieldhit_0.json".into();
    assert_eq!(bind_overlay(&forged, &world, |_| Some(12)), Err(OverlayRefusal::RowMismatch));
    forged.overlay = OverlayRef { id: 999, name: "unverified_row".into(), path: "data/hd/overlays/common/unverified_row.json".into() };
    assert_eq!(bind_overlay(&forged, &world, |_| Some(12)), Err(OverlayRefusal::UnverifiedRow));
    assert_eq!(bind_overlay(&cues[1], &world, |_| None), Err(OverlayRefusal::MissingRecipient));

    // Combat proc hit overlays (54..=56 doubledamage1..3, 168 vampiresteal) & hireling cast overlays (47, 153) bind cleanly.
    for (id, name, path) in [
        (47, "cast_innersight", "data/hd/overlays/amazon/cast_innersight.json"),
        (54, "doubledamage1", "data/hd/overlays/common/doubledamage_1.json"),
        (55, "doubledamage2", "data/hd/overlays/common/doubledamage_2.json"),
        (56, "doubledamage3", "data/hd/overlays/common/doubledamage_3.json"),
        (153, "enchant", "data/hd/overlays/sorceress/enchant.json"),
        (168, "vampiresteal", "data/hd/overlays/common/vampiresteal.json"),
    ] {
        let cue = UnitOverlayCue {
            unit: (0, 8),
            overlay: OverlayRef { id, name: name.into(), path: path.into() },
            sound: (id == 168).then_some("impact_steal_life"),
        };
        let bound = bind_overlay(&cue, &world, |_| None).unwrap_or_else(|e| panic!("overlay {id} {name} refused: {e:?}"));
        assert_eq!(bound.asset.id, id);
    }
}

#[test]
fn unit_overlay_registry_generation_is_captured_before_removal() {
    let mut world = hero();
    let id = ServerUnitId(8);
    let assigned = WorldEvent::Monster(MonsterPacket::Assign(MonsterAssign {
        id, class: MonsterClassId(2), position: Position { x: 40, y: 50 }, life: Life128(128), bits: vec![1],
    }));
    world.apply(&assigned);
    let old = overlay_recipient((1, 8), &world, |_| None).unwrap();
    assert_eq!(old, OverlayRecipient::Monster { id: 8, spawn: 1 });
    assert!(matches!(overlay_recipient((0, 8), &world, |_| None), Some(OverlayRecipient::Local { id: 8, .. })));
    assert!(overlay_recipient((2, 8), &world, |_| Some(1)).is_none());
    world.apply(&WorldEvent::Monster(MonsterPacket::Removed { unit: UnitRef { unit_type: 1, id } }));
    assert!(overlay_recipient((1, 8), &world, |_| None).is_none());
    world.apply(&assigned);
    assert_eq!(overlay_recipient((1, 8), &world, |_| None), Some(OverlayRecipient::Monster { id: 8, spawn: 2 }));
}

#[derive(Default)]
struct Host {
    anchors: Vec<(OverlayRecipient, i32)>,
    owners: BTreeMap<u32, (OverlayRecipient, u16, i32)>,
    starts: Vec<(OverlayRecipient, u16)>,
    cuts: Vec<u32>,
    gated: bool,
    fail_start: bool,
    serial: u32,
    /// aura-turn 1212: (row, aura state) of every start, in start order.
    auras: Vec<(u16, Option<u16>)>,
}

impl OverlayHost for Host {
    type Anchor = i32;
    type Instance = u32;

    fn overlay_ready(&self, _: OverlayRecipient, _: OverlayAsset) -> bool { !self.gated }
    fn overlay_anchor(&self, owner: OverlayRecipient) -> Option<i32> {
        self.anchors.iter().find_map(|&(seen, anchor)| (seen == owner).then_some(anchor))
    }
    fn overlay_playing(&self, instance: u32) -> bool { self.owners.contains_key(&instance) }
    fn start_overlay(&mut self, owner: OverlayRecipient, asset: OverlayAsset, anchor: &i32) -> Option<u32> {
        if self.fail_start { return None }
        self.serial += 1;
        self.starts.push((owner, asset.id));
        assert!(!self.owners.values().any(|&(u, id, _)| u.wire() == owner.wire() && id == asset.id));
        self.owners.insert(self.serial, (owner, asset.id, *anchor));
        Some(self.serial)
    }
    fn start_aura_overlay(&mut self, owner: OverlayRecipient, asset: OverlayAsset, anchor: &i32, aura: Option<u16>) -> Option<u32> {
        self.auras.push((asset.id, aura));
        self.start_overlay(owner, asset, anchor)
    }
    fn follow_overlay(&mut self, handle: u32, anchor: &i32) { self.owners.get_mut(&handle).unwrap().2 = *anchor; }
    fn cut_overlay(&mut self, handle: u32) {
        assert!(self.owners.remove(&handle).is_some());
        self.cuts.push(handle);
    }
}

fn once(owner: OverlayRecipient, index: usize) -> OverlayCommand {
    OverlayCommand::Once(OverlayAttachment { owner, asset: OVERLAY_ASSETS[index], aura: None })
}

#[test]
fn unit_overlay_duplicate_restarts_one_slot_in_event_order_and_follows_owner() {
    let player = OverlayRecipient::OtherPlayer { id: 8, generation: 1 };
    let monster = OverlayRecipient::Monster { id: 8, spawn: 1 };
    let second = OVERLAY_ASSETS.iter().position(|a| a.id == 81).expect("overlay 81 in OVERLAY_ASSETS");
    let mut host = Host { anchors: vec![(player, 10), (monster, 30)], ..Host::default() };
    let mut slots = OverlaySlots::default();
    slots.overlay_frame([once(player, 0), once(monster, 0), once(player, 0), once(player, second)], &mut host);
    assert_eq!(host.starts, [(monster, 42), (player, 42), (player, 81)]);
    assert!(host.cuts.is_empty());

    host.anchors[0].1 = 11;
    slots.overlay_frame([once(player, 0)], &mut host);
    assert_eq!(host.cuts, [2]);
    assert_eq!(host.owners[&4], (player, 42, 11));
    assert_eq!(host.owners[&3], (player, 81, 11));
    assert_eq!(host.owners[&1], (monster, 42, 30));
}

#[test]
fn unit_overlay_removal_reset_and_reuse_cancel_the_exact_owner() {
    let old = OverlayRecipient::Monster { id: 8, spawn: 1 };
    let new = OverlayRecipient::Monster { id: 8, spawn: 2 };
    let mut host = Host { anchors: vec![(old, 10)], ..Host::default() };
    let mut slots = OverlaySlots::default();
    slots.overlay_frame([once(old, 0)], &mut host);
    host.anchors = vec![(new, 11)];
    slots.overlay_frame([once(old, 1), once(new, 0), OverlayCommand::Retire(old)], &mut host);
    assert_eq!(host.starts, [(old, 42), (new, 42)]);
    assert_eq!(host.cuts, [1]);
    slots.overlay_frame([OverlayCommand::Retire(old)], &mut host);
    assert_eq!(host.owners[&2], (new, 42, 11));
    slots.overlay_frame([once(new, 1), OverlayCommand::Reset], &mut host);
    assert_eq!(host.cuts, [1, 2]);
    assert!(host.owners.is_empty());
}

#[test]
fn unit_overlay_absent_pose_missing_binding_and_failed_start_have_no_late_effect() {
    let owner = OverlayRecipient::OtherPlayer { id: 8, generation: 1 };
    let mut host = Host::default();
    let mut slots = OverlaySlots::default();
    slots.overlay_frame([once(owner, 0)], &mut host);
    host.anchors.push((owner, 5));
    slots.overlay_frame([], &mut host);
    assert!(host.starts.is_empty());
    host.gated = true;
    slots.overlay_frame([once(owner, 0)], &mut host);
    assert!(host.starts.is_empty());
    host.gated = false;
    slots.overlay_frame([once(owner, 0)], &mut host);
    assert_eq!(host.starts, [(owner, 42)]);
    host.fail_start = true;
    slots.overlay_frame([once(owner, 0)], &mut host);
    assert_eq!(host.cuts, [1]);
    assert!(host.owners.is_empty());
    host.fail_start = false;
    slots.overlay_frame([], &mut host);
    assert_eq!(host.starts.len(), 1);

    slots.overlay_frame([once(owner, 0)], &mut host);
    host.anchors.clear();
    slots.overlay_frame([], &mut host);
    assert_eq!(host.cuts, [1, 2]);
    host.anchors.push((owner, 5));
    slots.overlay_frame([once(owner, 0)], &mut host);
    host.owners.remove(&3); // Authored clock finished naturally in the real host.
    slots.overlay_frame([OverlayCommand::Retire(owner)], &mut host);
    assert_eq!(host.cuts, [1, 2]);
}

/// item 8: a held shrine overlay restarts at its end until its state ends (`Cut`), the owner leaves
/// (`Retire`) or the scene resets; a repeated hold restarts it; the state cues map to these commands.
#[test]
fn shrine_state_overlay_is_held_until_its_state_ends() {
    use crate::wire::state_overlays::{OverlayRef, StateOverlayCue as Cue};
    let player = OverlayRecipient::OtherPlayer { id: 8, generation: 1 };
    let skill = OverlayAttachment {
        owner: player,
        asset: *HOLDS.iter().find(|a| a.name == "shrine_skill").expect("shrine_skill in HOLDS"),
        aura: None,
    };
    assert_eq!(skill.asset.name, "shrine_skill");
    let mut host = Host { anchors: vec![(player, 10)], ..Host::default() };
    let mut slots = OverlaySlots::default();
    slots.overlay_frame([OverlayCommand::Hold(skill)], &mut host);
    assert_eq!(host.starts, [(player, 65)]);
    // The program ends by itself: the next frame starts it again.
    host.owners.clear();
    slots.overlay_frame([], &mut host);
    assert_eq!(host.starts.len(), 2, "restarted at its end");
    // A repeated hold restarts the running one.
    slots.overlay_frame([OverlayCommand::Hold(skill)], &mut host);
    assert_eq!((host.starts.len(), host.cuts.len()), (3, 1));
    // An owner not staged this frame keeps the hold; it starts once staged again.
    host.anchors.clear();
    slots.overlay_frame([], &mut host);
    assert_eq!((host.starts.len(), host.cuts.len()), (3, 2));
    host.anchors.push((player, 10));
    slots.overlay_frame([], &mut host);
    assert_eq!(host.starts.len(), 4);
    // The state ends: cut, and no restart.
    slots.overlay_frame([OverlayCommand::Cut(player, 65)], &mut host);
    assert_eq!(host.cuts.len(), 3);
    slots.overlay_frame([], &mut host);
    assert_eq!(host.starts.len(), 4);
    // Retire and reset drop holds too.
    slots.overlay_frame([OverlayCommand::Hold(skill), OverlayCommand::Retire(player)], &mut host);
    slots.overlay_frame([], &mut host);
    assert_eq!(host.starts.len(), 4);
    slots.overlay_frame([OverlayCommand::Hold(skill)], &mut host);
    slots.overlay_frame([OverlayCommand::Reset], &mut host);
    host.owners.clear();
    slots.overlay_frame([], &mut host);
    assert_eq!(host.starts.len(), 5);

    // State cues: only the shrine rows become commands.
    let world = hero();
    let r = |id: u16, name: &str| OverlayRef { id, name: name.into(), path: format!("data/hd/overlays/common/{name}.json") };
    let set = Cue::Set { unit: (0, 8), state: 134, cast: None, holds: vec![r(65, "shrine_skill"), r(57, "shrine_shimmer00")], linked: false };
    let commands = state_commands(&set, &world, |_| None);
    assert!(matches!(commands.as_slice(), [OverlayCommand::Hold(a)] if a.asset.id == 65 && matches!(a.owner, OverlayRecipient::Local { id: 8, .. })), "{commands:?}");
    let off = Cue::Off { unit: (0, 8), state: 134, removal: None, ends: vec![r(65, "shrine_skill"), r(57, "shrine_shimmer00")] };
    assert!(matches!(state_commands(&off, &world, |_| None).as_slice(), [OverlayCommand::Cut(OverlayRecipient::Local { id: 8, .. }, 65)]));
    let other = Cue::Set { unit: (0, 8), state: 1, cast: None, holds: vec![r(2, "hit2")], linked: false };
    assert!(state_commands(&other, &world, |_| None).is_empty());
    let forged = Cue::Set { unit: (0, 8), state: 134, cast: None, holds: vec![OverlayRef { id: 65, name: "shrine_skill".into(), path: "data/hd/overlays/paladin/shrine_skill.json".into() }], linked: false };
    assert!(state_commands(&forged, &world, |_| None).is_empty());
    assert_eq!(state_commands(&Cue::ClearAll, &world, |_| None), [OverlayCommand::Reset]);
}

/// item 8: the holds in force survive into a world opened later (re-queued on its new seat).
#[test]
fn held_set_keeps_the_holds_in_force() {
    let player = OverlayRecipient::OtherPlayer { id: 8, generation: 1 };
    let other = OverlayRecipient::OtherPlayer { id: 9, generation: 1 };
    let find = |name: &str| *HOLDS.iter().find(|a| a.name == name).unwrap_or_else(|| panic!("{name} in HOLDS"));
    let (skill_asset, stamina_asset) = (find("shrine_skill"), find("shrine_stamina"));
    let (skill, stamina) = (OverlayAttachment { owner: player, asset: skill_asset, aura: None }, OverlayAttachment { owner: player, asset: stamina_asset, aura: None });
    let mut set = HeldSet::default();
    for c in [OverlayCommand::Hold(skill), OverlayCommand::Hold(stamina), OverlayCommand::Hold(skill), OverlayCommand::Hold(OverlayAttachment { owner: other, asset: HOLDS[0], aura: None })] {
        set.apply(&c);
    }
    assert_eq!(set.commands().len(), 3, "a repeated hold is kept once");
    set.apply(&OverlayCommand::Cut(player, skill_asset.id));
    assert_eq!(set.commands().len(), 2);
    set.apply(&OverlayCommand::Retire(other));
    assert_eq!(set.commands(), [OverlayCommand::Hold(stamina)]);
    // A new world's empty slots start it again from the re-queued command.
    let mut host = Host { anchors: vec![(player, 10)], ..Host::default() };
    OverlaySlots::default().overlay_frame(set.commands(), &mut host);
    assert_eq!(host.starts, [(player, stamina_asset.id)]);
    set.apply(&OverlayCommand::Reset);
    assert!(set.commands().is_empty());
}

/// `valkyriestart` (*ID 165) and `dopllezon_appear` (*ID 171) arrive on the same
/// packet burst as the summon's `0xAC` before its staged pose exists; retry briefly until staged, play once, and clear
/// on Retire/Reset while keeping ordinary `Once` overlays immediate-discard.
#[test]
fn summon_spawn_overlays_retry_until_staged() {
    let valk = OverlayRecipient::Monster { id: 40, spawn: 1 };
    let decoy = OverlayRecipient::Monster { id: 41, spawn: 1 };
    let valk_start = asset_attachment(valk, 165).expect("valkyriestart in OVERLAY_ASSETS");
    let decoy_appear = asset_attachment(decoy, 171).expect("dopllezon_appear in OVERLAY_ASSETS");
    let mut host = Host::default();
    let mut slots = OverlaySlots::default();
    // Frame 1: neither summon is staged yet; both queue for retry.
    slots.overlay_frame([OverlayCommand::Once(valk_start), OverlayCommand::Once(decoy_appear)], &mut host);
    assert!(host.starts.is_empty());
    // Frame 2: Valkyrie stages -> starts immediately; Decoy still waits.
    host.anchors.push((valk, 100));
    slots.overlay_frame([], &mut host);
    assert_eq!(host.starts, [(valk, 165)]);
    // Frame 3: Valkyrie does not replay after finishing; Decoy stages -> starts once.
    host.owners.clear();
    host.anchors.push((decoy, 200));
    slots.overlay_frame([], &mut host);
    assert_eq!(host.starts, [(valk, 165), (decoy, 171)]);
    // Frame 4: neither replays.
    host.owners.clear();
    slots.overlay_frame([], &mut host);
    assert_eq!(host.starts.len(), 2);
    // Retire cancels a waiting spawn overlay.
    let valk2 = OverlayRecipient::Monster { id: 42, spawn: 1 };
    let valk2_start = asset_attachment(valk2, 165).unwrap();
    slots.overlay_frame([OverlayCommand::Once(valk2_start)], &mut host);
    slots.overlay_frame([OverlayCommand::Retire(valk2)], &mut host);
    host.anchors.push((valk2, 300));
    slots.overlay_frame([], &mut host);
    assert_eq!(host.starts.len(), 2);
}

#[test]
fn hireling_aura_and_armor_holds_guard_local_double_draw() {
    use crate::wire::state_overlays::{OverlayRef, StateOverlayCue as Cue};
    let mut world = ClientWorld::new("Pal");
    world.apply(&WorldEvent::PlayerAssigned { id: 8, class: 3, name: b"Pal".to_vec(), position: Position { x: 10, y: 20 } });
    world.hud.right_skill = Some(98); // Paladin running Might himself
    world.apply(&WorldEvent::Monster(MonsterPacket::Assign(MonsterAssign {
        id: ServerUnitId(50),
        class: MonsterClassId(338),
        position: Position { x: 12, y: 20 },
        life: Life128(128),
        bits: vec![1],
    })));
    let other_gen = |id: u32| (id == 9).then_some(1);
    let might = OverlayRef { id: 12, name: "aura_might_back".into(), path: "data/hd/overlays/paladin/aura_might_back.json".into() };
    let freeze = OverlayRef { id: 105, name: "holyfreeze".into(), path: "data/hd/overlays/paladin/holyfreeze.json".into() };
    let fanaticism = OverlayRef { id: 116, name: "fanaticismfront".into(), path: "data/hd/overlays/paladin/fanaticismfront.json".into() };
    let conviction = OverlayRef { id: 120, name: "convictionfront".into(), path: "data/hd/overlays/paladin/convictionfront.json".into() };
    let meditation = OverlayRef { id: 114, name: "meditationfront".into(), path: "data/hd/overlays/paladin/meditationfront.json".into() };
    // Non-Meditation Paladin/Runeword/Unique auras are solely owned by `confirmed_auras` on Local & Monster
    // (avoiding double-draw & preserving 2s aura-turn cycling), while `OtherPlayer` renders via `HOLDS`.
    let merc_might = Cue::Set { unit: (1, 50), state: 33, cast: None, holds: vec![might.clone()], linked: false };
    assert!(state_commands(&merc_might, &world, other_gen).is_empty());
    let local_might = Cue::Set { unit: (0, 8), state: 33, cast: None, holds: vec![might.clone()], linked: false };
    assert!(state_commands(&local_might, &world, other_gen).is_empty());
    let local_freeze = Cue::Set { unit: (0, 8), state: 43, cast: None, holds: vec![freeze], linked: false };
    assert!(state_commands(&local_freeze, &world, other_gen).is_empty());
    let other_fanat = Cue::Set { unit: (0, 9), state: 49, cast: None, holds: vec![fanaticism], linked: false };
    assert!(matches!(
        state_commands(&other_fanat, &world, other_gen).as_slice(),
        [OverlayCommand::Hold(a)] if a.asset.id == 116 && matches!(a.owner, OverlayRecipient::OtherPlayer { id: 9, .. })
    ));
    let other_conv = Cue::Set { unit: (0, 9), state: 28, cast: None, holds: vec![conviction], linked: false };
    assert!(matches!(
        state_commands(&other_conv, &world, other_gen).as_slice(),
        [OverlayCommand::Hold(a)] if a.asset.id == 120 && matches!(a.owner, OverlayRecipient::OtherPlayer { id: 9, .. })
    ));

    // Meditation (114): suppressed on Local (owned by `meditation`), holds on OtherPlayer and non-hireling summons!
    let local_med = Cue::Set { unit: (0, 8), state: 48, cast: None, holds: vec![meditation.clone()], linked: false };
    assert!(state_commands(&local_med, &world, other_gen).is_empty());
    let summon_med = Cue::Set { unit: (1, 50), state: 48, cast: None, holds: vec![meditation.clone()], linked: false };
    assert!(matches!(
        state_commands(&summon_med, &world, other_gen).as_slice(),
        [OverlayCommand::Hold(a)] if a.asset.id == 114 && matches!(a.owner, OverlayRecipient::Monster { id: 50, .. })
    ));
    let other_med = Cue::Set { unit: (0, 9), state: 48, cast: None, holds: vec![meditation], linked: false };
    assert!(matches!(
        state_commands(&other_med, &world, other_gen).as_slice(),
        [OverlayCommand::Hold(a)] if a.asset.id == 114 && matches!(a.owner, OverlayRecipient::OtherPlayer { id: 9, .. })
    ));

    // Sorceress armors/buffs (38/39/40/86/97 + cast 98): suppressed on local Sorceress (class 1), allowed on
    // non-Sorceress heroes (Fortitude Chilling Armor, Memory Energy Shield, item charges) & on mercs.
    let frozen = OverlayRef { id: 38, name: "frozenarmor".into(), path: "data/hd/overlays/sorceress/frozenarmor.json".into() };
    let energy_shield = OverlayRef { id: 86, name: "energyshield".into(), path: "data/hd/overlays/sorceress/energyshield.json".into() };
    let ts_cast = OverlayRef { id: 98, name: "thunderstormcast".into(), path: "data/hd/overlays/sorceress/thunderstormcast.json".into() };
    let ts_hold = OverlayRef { id: 97, name: "thunderstormback".into(), path: "data/hd/overlays/sorceress/thunderstormback.json".into() };
    let pal_frozen = Cue::Set { unit: (0, 8), state: 10, cast: None, holds: vec![frozen], linked: false };
    assert_eq!(state_commands(&pal_frozen, &world, other_gen).len(), 1);
    let pal_es = Cue::Set { unit: (0, 8), state: 30, cast: None, holds: vec![energy_shield], linked: false };
    assert_eq!(state_commands(&pal_es, &world, other_gen).len(), 1);
    let pal_ts = Cue::Set { unit: (0, 8), state: 38, cast: Some(ts_cast), holds: vec![ts_hold], linked: false };
    assert_eq!(state_commands(&pal_ts, &world, other_gen).len(), 2);
    let sorc = hero(); // class 1
    assert!(state_commands(&pal_frozen, &sorc, other_gen).is_empty());
    assert!(state_commands(&pal_es, &sorc, other_gen).is_empty());
    assert!(state_commands(&pal_ts, &sorc, other_gen).is_empty());

    // Fire Golem Holy Fire (15) is owned by `confirmed_auras` on Monster/Local, holds on OtherPlayer.
    let holyfire = OverlayRef { id: 15, name: "aura_holyfire_front".into(), path: "data/hd/overlays/paladin/aura_holyfire_front.json".into() };
    let golem_hf = Cue::Set { unit: (1, 50), state: 35, cast: None, holds: vec![holyfire.clone()], linked: true };
    assert!(state_commands(&golem_hf, &world, other_gen).is_empty());
    let other_hf = Cue::Set { unit: (0, 9), state: 35, cast: None, holds: vec![holyfire], linked: true };
    assert!(matches!(state_commands(&other_hf, &world, other_gen).as_slice(), [OverlayCommand::Hold(a)] if a.asset.id == 15));

    let oak = OverlayRef { id: 205, name: "oak_sage".into(), path: "data/hd/overlays/common/oak_sage.json".into() };
    let oak_local = Cue::Set { unit: (0, 8), state: 149, cast: None, holds: vec![oak], linked: true };
    assert!(matches!(state_commands(&oak_local, &world, other_gen).as_slice(), [OverlayCommand::Hold(a)] if a.asset.id == 205));

    let fade = OverlayRef { id: 272, name: "fade".into(), path: "data/hd/overlays/assassin/fade.json".into() };
    let shadow_fade = Cue::Set { unit: (1, 50), state: 159, cast: None, holds: vec![fade.clone()], linked: false };
    assert!(matches!(state_commands(&shadow_fade, &world, other_gen).as_slice(), [OverlayCommand::Hold(a)] if a.asset.id == 272));
    // Treachery Fade on local Paladin renders; local Assassin (class 6) is guarded against double-draw.
    let pal_fade = Cue::Set { unit: (0, 8), state: 159, cast: None, holds: vec![fade], linked: false };
    assert_eq!(state_commands(&pal_fade, &world, other_gen).len(), 1);
    let mut asn = ClientWorld::new("Asn");
    asn.apply(&WorldEvent::PlayerAssigned { id: 8, class: 6, name: b"Asn".to_vec(), position: Position { x: 10, y: 20 } });
    assert!(state_commands(&pal_fade, &asn, other_gen).is_empty());
}

/// P6 missile stun in connected play: a stunning hit (War Cry, Shock Wave, Stun, Maul...) reaches the client as
/// states.txt `stunned` (21) on the surviving victim (0xA8); a lethal hit sends no state. The installed row holds
/// `overlay1 = stun` with no `castoverlay` or `removerlay`, and its blank `monstaydeath` drops it at death. The stars
/// hold on the victim and follow it, restart if they end while the state is held, restart on a refresh, end at the
/// state's 0xA9, at the victim's death and at its removal; `noOvly` and the overlays-off switch give no cue.
/// Installed tables (`D2R_GAME_FILES`).
#[test]
fn stunned_state_holds_stun_overlay_on_the_victim_until_expiry_death_or_removal() {
    use crate::wire::state_cues::{Known, StateCues, StateRows};
    use d2_gs::monsters::mode;
    use d2_gs::unit_states::StateMessage;
    d2r_assets::gamefiles::require();
    let states = StateRows::installed().expect("installed states.txt");
    let overlays = OverlayRows::installed().expect("installed overlay.txt");
    let stunned = states.row(21).expect("states.txt stunned");
    assert_eq!(stunned.name, "stunned");
    assert_eq!(stunned.overlay.holds, ["stun"]);
    assert!(stunned.overlay.cast.is_none() && stunned.overlay.removal.is_none(), "{:?}", stunned.overlay);
    assert!(!stunned.overlay.aura && !stunned.overlay.no_overlays && !stunned.mon_stay_death);
    let stun = *HOLDS.iter().find(|a| a.id == 148).expect("stun in HOLDS");
    assert_eq!((stun.name, stun.definition), ("stun", "data/hd/overlays/common/stun.json"));

    let assign = |world: &mut ClientWorld, id: u32| {
        world.apply(&WorldEvent::Monster(MonsterPacket::Assign(MonsterAssign {
            id: ServerUnitId(id),
            class: MonsterClassId(10),
            position: Position { x: 14, y: 20 },
            life: Life128(128),
            bits: vec![1],
        })));
    };
    let commands = |cues: &mut StateCues, world: &ClientWorld| -> Vec<OverlayCommand> {
        std::mem::take(&mut cues.overlays)
            .iter()
            .flat_map(|cue| state_commands(&overlays.resolve(cue, &mut std::collections::BTreeSet::new()), world, |_| None))
            .collect()
    };
    let mut world = hero();
    assign(&mut world, 50);
    let victim = overlay_recipient((1, 50), &world, |_| None).expect("assigned monster");
    let set = StateMessage::Set { unit_type: 1, unit_id: 50, state: 21, stats: Vec::new() };
    let off = StateMessage::Off { unit_type: 1, unit_id: 50, state: 21 };
    let hold = OverlayCommand::Hold(OverlayAttachment { owner: victim, asset: stun, aura: None });

    let mut cues = StateCues::default();
    let mut host = Host { anchors: vec![(victim, 7)], ..Host::default() };
    let mut slots = OverlaySlots::default();
    // Onset: one held stun on the victim.
    cues.apply(&set, Known::Alive, Some(&states), false);
    let onset = commands(&mut cues, &world);
    assert_eq!(onset, [hold]);
    slots.overlay_frame(onset, &mut host);
    assert_eq!(host.starts, [(victim, 148)]);
    // It follows the victim.
    host.anchors[0].1 = 8;
    slots.overlay_frame([], &mut host);
    assert_eq!(host.owners[&1], (victim, 148, 8));
    // The particle program ends while the state is held: it starts again.
    host.owners.remove(&1);
    slots.overlay_frame([], &mut host);
    assert_eq!(host.starts.len(), 2);
    assert!(host.owners.contains_key(&2));
    // Refresh (the state set again): the held stun restarts in its slot, one instance.
    cues.apply(&set, Known::Alive, Some(&states), false);
    let refresh = commands(&mut cues, &world);
    assert_eq!(refresh, [hold]);
    slots.overlay_frame(refresh, &mut host);
    assert_eq!((host.starts.len(), host.cuts.as_slice(), host.owners.len()), (3, &[2][..], 1));
    // Expiry (0xA9): the stun is cut and stays off.
    cues.apply(&off, Known::Alive, Some(&states), false);
    let expiry = commands(&mut cues, &world);
    assert_eq!(expiry, [OverlayCommand::Cut(victim, 148)]);
    slots.overlay_frame(expiry, &mut host);
    slots.overlay_frame([], &mut host);
    assert_eq!((host.starts.len(), host.cuts.as_slice()), (3, &[2, 3][..]));
    assert!(host.owners.is_empty());

    // Stunned again, then killed: the death drops the state and cuts the stun silently.
    cues.apply(&set, Known::Alive, Some(&states), false);
    slots.overlay_frame(commands(&mut cues, &world), &mut host);
    assert_eq!(host.owners.len(), 1);
    world.monsters.apply(&MonsterPacket::Action {
        id: ServerUnitId(50),
        action: mode::DEATH,
        position: Position { x: 14, y: 20 },
        mode_data: 0,
        hit_class: 0,
    });
    let (changed, _) = cues.on_monster_death(50, &Facts { world: &world, now_ms: 0 }, Some(&states));
    assert!(changed);
    assert!(cues.units.get(&(1, 50)).is_none_or(|set| !set.contains(&21)));
    let death = commands(&mut cues, &world);
    assert_eq!(death, [OverlayCommand::Cut(victim, 148)]);
    slots.overlay_frame(death, &mut host);
    slots.overlay_frame([], &mut host);
    assert!(host.owners.is_empty());
    assert_eq!(host.starts.len(), 4);

    // A lethal hit sends no state: the death of an unstunned victim gives no cue.
    assign(&mut world, 51);
    world.monsters.apply(&MonsterPacket::Action {
        id: ServerUnitId(51),
        action: mode::DEATH,
        position: Position { x: 14, y: 20 },
        mode_data: 0,
        hit_class: 0,
    });
    let (changed, _) = cues.on_monster_death(51, &Facts { world: &world, now_ms: 0 }, Some(&states));
    assert!(!changed && cues.overlays.is_empty());

    // A stunned victim leaves (0x0A): its stun goes with it.
    assign(&mut world, 52);
    let other = overlay_recipient((1, 52), &world, |_| None).expect("assigned monster");
    host.anchors.push((other, 9));
    cues.apply(&StateMessage::Set { unit_type: 1, unit_id: 52, state: 21, stats: Vec::new() }, Known::Alive, Some(&states), false);
    slots.overlay_frame(commands(&mut cues, &world), &mut host);
    assert_eq!(host.starts.last(), Some(&(other, 148)));
    assert!(cues.on_removed(1, 52));
    let removal = commands(&mut cues, &world);
    assert_eq!(removal, [OverlayCommand::Retire(other)]);
    slots.overlay_frame(removal, &mut host);
    slots.overlay_frame([], &mut host);
    assert!(host.owners.is_empty());

    // A monstats2 `noOvly` victim: the state is kept, no overlay cue.
    let mut no_ovly = StateCues::default();
    no_ovly.apply_with(&set, Known::Alive, true, Some(&states), false);
    assert!(no_ovly.overlays.is_empty() && no_ovly.units[&(1, 50)].contains(&21));
    // The rule is off: no cue either.
    let mut off_rule = StateCues::default();
    off_rule.overlays_off = true;
    off_rule.apply(&set, Known::Alive, Some(&states), false);
    assert!(off_rule.overlays.is_empty());
}

#[test]
fn monster_cc_curse_stun_convert_and_warcry_dedupe() {
    use crate::wire::state_overlays::{OverlayRef, StateOverlayCue as Cue};
    let mut world = ClientWorld::new("Pal");
    world.apply(&WorldEvent::PlayerAssigned { id: 8, class: 3, name: b"Pal".to_vec(), position: Position { x: 10, y: 20 } });
    world.apply(&WorldEvent::Monster(MonsterPacket::Assign(MonsterAssign {
        id: ServerUnitId(50),
        class: MonsterClassId(10),
        position: Position { x: 14, y: 20 },
        life: Life128(128),
        bits: vec![1],
    })));
    let oref = |id: u16, name: &str, path: &str| OverlayRef { id, name: name.into(), path: path.into() };
    // Monster overhead CC & debuffs that MUST hold on Monster: stun (148), conversion (124), cloaked (213),
    // innersight (48), Amplify Damage (128 + cast 69), Lower Resist (137), burning (224), bloodlust (203),
    // psychic_hammer_curse (191), fetish_aura (83), fingermagecurse (127).
    let must_hold = [
        (21u16, oref(148, "stun", "data/hd/overlays/common/stun.json")),
        (53, oref(124, "conversionaura", "data/hd/overlays/monster/conversionaura.json")),
        (156, oref(213, "cloaked", "data/hd/overlays/common/cloaked.json")),
        (17, oref(48, "innersight", "data/hd/overlays/amazon/innersight.json")),
        (9, oref(128, "curseamplifydamage", "data/hd/overlays/common/curseamplifydamage.json")),
        (61, oref(137, "curselowerresist", "data/hd/overlays/common/curselowerresist.json")),
        (84, oref(127, "fingermagecurse", "data/hd/overlays/monster/fingermagecurse.json")),
        (115, oref(224, "burning", "data/hd/overlays/common/burning.json")),
        (116, oref(203, "bloodlust_state", "data/hd/overlays/common/bloodlust_state.json")),
        (69, oref(83, "fetish_aura", "data/hd/overlays/common/fetish_aura.json")),
        (154, oref(191, "psychic_hammer_curse", "data/hd/overlays/common/psychic_hammer_curse.json")),
    ];
    for (state, ovl) in must_hold {
        let cue = Cue::Set { unit: (1, 50), state, cast: None, holds: vec![ovl.clone()], linked: false };
        assert!(
            matches!(state_commands(&cue, &world, |_| None).as_slice(), [OverlayCommand::Hold(a)] if a.asset.id == ovl.id),
            "monster state {state} overlay {} ({}) must hold",
            ovl.name,
            ovl.id
        );
    }
    // Cursed Unique Boss / Oblivion Knight Amplify Damage (state 9 -> cast 69 + hold 128) on Local player renders both!
    let amp_local = Cue::Set {
        unit: (0, 8),
        state: 9,
        cast: Some(oref(69, "curse_hit", "data/hd/overlays/common/curse_hit.json")),
        holds: vec![oref(128, "curseamplifydamage", "data/hd/overlays/common/curseamplifydamage.json")],
        linked: false,
    };
    assert_eq!(state_commands(&amp_local, &world, |_| None).len(), 2);
    // Monster Taunt (27 -> 77), Terror/Howl/Grim Ward (56 -> cast 69 + hold 132), and Battle Cry (89 -> 149)
    // are already owned by `warcry_recipients` (`MONSTER_STATES`) on Monster -> zero double-draw!
    let mon_taunt = Cue::Set { unit: (1, 50), state: 27, cast: None, holds: vec![oref(77, "taunt", "data/hd/overlays/common/taunt.json")], linked: false };
    let mon_terror = Cue::Set {
        unit: (1, 50),
        state: 56,
        cast: Some(oref(69, "curse_hit", "data/hd/overlays/common/curse_hit.json")),
        holds: vec![oref(132, "curseterror", "data/hd/overlays/common/curseterror.json")],
        linked: false,
    };
    let mon_bcry = Cue::Set { unit: (1, 50), state: 89, cast: None, holds: vec![oref(149, "battlecry", "data/hd/overlays/common/battlecry.json")], linked: false };
    assert!(state_commands(&mon_taunt, &world, |_| None).is_empty());
    assert!(state_commands(&mon_terror, &world, |_| None).is_empty());
    assert!(state_commands(&mon_bcry, &world, |_| None).is_empty());
    // Teleportation boss arrival flash (`45 teleport`) and Town Heal (`26 healing`) bind cleanly via `asset_attachment`.
    let mon = OverlayRecipient::Monster { id: 50, spawn: 1 };
    assert!(asset_attachment(mon, d2r_render::world_frame::unit_overlay::TELEPORT_OVERLAY_ID).is_some());
    assert!(asset_attachment(mon, 26).is_some());
    // Remaining states.txt 1..185 monster/summon holds: monfrenzy (103 -> 183), pregnant (110 -> 256), fenris_rage (138 -> 273).
    for (state, ovl) in [
        (103u16, oref(183, "monfrenzy", "data/hd/overlays/monster/monfrenzy.json")),
        (110, oref(256, "impregnated", "data/hd/overlays/common/impregnated.json")),
        (138, oref(273, "direwolfcharged", "data/hd/overlays/common/direwolfcharged.json")),
    ] {
        let cue = Cue::Set { unit: (1, 50), state, cast: None, holds: vec![ovl.clone()], linked: false };
        assert!(
            matches!(state_commands(&cue, &world, |_| None).as_slice(), [OverlayCommand::Hold(a)] if a.asset.id == ovl.id),
            "monster state {state} overlay {} ({}) must hold",
            ovl.name,
            ovl.id
        );
    }
    // Delirium (state 177): `castoverlay = teleport` (45) on Set AND `removerlay = teleport` (45) on Off both emit Once(45)!
    let tele = oref(45, "teleport", "data/hd/overlays/sorceress/teleport.json");
    let delir_on = Cue::Set { unit: (0, 8), state: 177, cast: Some(tele.clone()), holds: vec![], linked: false };
    assert!(matches!(state_commands(&delir_on, &world, |_| None).as_slice(), [OverlayCommand::Once(a)] if a.asset.id == 45));
    let delir_off = Cue::Off { unit: (0, 8), state: 177, removal: Some(tele), ends: vec![] };
    assert!(matches!(state_commands(&delir_off, &world, |_| None).as_slice(), [OverlayCommand::Once(a)] if a.asset.id == 45));
}

/// P6 Poison Nova victim onset in connected play: a poison hit (Poison Nova, Poison Dagger, Poison Explosion) reaches
/// the client as states.txt `poison` (2) on the victim (0xA8). The installed row has `castoverlay = poisonhit`, no
/// `overlay1`/`overlay2`, no `removerlay` and no `notondead`. By the classic rule (`state_overlays` notes) every set,
/// a refresh included, plays `poisonhit` once on the victim and a refresh restarts it; the state's 0xA9 leaves the
/// running cast alone; a monstats2 `noOvly` victim gets nothing; the unit's removal ends the cast. Installed tables
/// (`D2R_GAME_FILES`).
#[test]
fn poison_state_onset_plays_poisonhit_once_on_the_victim() {
    use crate::wire::state_cues::{Known, StateCues, StateRows};
    use d2_gs::unit_states::StateMessage;
    d2r_assets::gamefiles::require();
    let states = StateRows::installed().expect("installed states.txt");
    let overlays = OverlayRows::installed().expect("installed overlay.txt");
    let poison = states.row(2).expect("states.txt poison");
    assert_eq!(poison.overlay.cast.as_deref(), Some("poisonhit"));
    assert!(poison.overlay.holds.is_empty() && poison.overlay.removal.is_none() && !poison.not_on_dead);

    let mut world = hero();
    world.apply(&WorldEvent::Monster(MonsterPacket::Assign(MonsterAssign {
        id: ServerUnitId(50),
        class: MonsterClassId(10),
        position: Position { x: 14, y: 20 },
        life: Life128(128),
        bits: vec![1],
    })));
    let victim = overlay_recipient((1, 50), &world, |_| None).expect("assigned monster");
    let set = StateMessage::Set { unit_type: 1, unit_id: 50, state: 2, stats: Vec::new() };
    let off = StateMessage::Off { unit_type: 1, unit_id: 50, state: 2 };
    let commands = |cues: &mut StateCues| -> Vec<OverlayCommand> {
        std::mem::take(&mut cues.overlays)
            .iter()
            .flat_map(|cue| state_commands(&overlays.resolve(cue, &mut std::collections::BTreeSet::new()), &world, |_| None))
            .collect()
    };
    let poisonhit = *OVERLAY_ASSETS.iter().find(|a| a.id == 274).expect("poisonhit in OVERLAY_ASSETS");
    assert_eq!(poisonhit.definition, "data/hd/overlays/common/poisonhit.json");

    let mut cues = StateCues::default();
    let mut host = Host { anchors: vec![(victim, 7)], ..Host::default() };
    let mut slots = OverlaySlots::default();
    // Onset: one cast on the victim.
    cues.apply(&set, Known::Alive, Some(&states), false);
    let onset = commands(&mut cues);
    assert_eq!(onset, [OverlayCommand::Once(OverlayAttachment { owner: victim, asset: poisonhit, aura: None })]);
    slots.overlay_frame(onset, &mut host);
    assert_eq!(host.starts, [(victim, 274)]);
    // It follows the victim while it plays.
    host.anchors[0].1 = 8;
    slots.overlay_frame([], &mut host);
    assert_eq!(host.owners[&1], (victim, 274, 8));
    // Refresh (the state set again while held): the cast restarts in the same slot.
    cues.apply(&set, Known::Alive, Some(&states), false);
    let refresh = commands(&mut cues);
    assert_eq!(refresh.len(), 1);
    slots.overlay_frame(refresh, &mut host);
    assert_eq!((host.starts.len(), host.cuts.as_slice()), (2, &[1][..]));
    // Expiry (0xA9): no removal overlay and nothing cut; the running cast plays out.
    cues.apply(&off, Known::Alive, Some(&states), false);
    assert!(commands(&mut cues).is_empty());
    slots.overlay_frame([], &mut host);
    assert!(host.owners.contains_key(&2));
    // The victim leaves (0x0A): the cast ends with it.
    slots.overlay_frame([OverlayCommand::Retire(victim)], &mut host);
    assert_eq!(host.cuts, [1, 2]);
    assert!(host.owners.is_empty());
    // A monstats2 `noOvly` victim: the state is kept, no overlay cue.
    let mut no_ovly = StateCues::default();
    no_ovly.apply_with(&set, Known::Alive, true, Some(&states), false);
    assert!(no_ovly.overlays.is_empty());
    // The rule is off: no cue either.
    let mut off_rule = StateCues::default();
    off_rule.overlays_off = true;
    off_rule.apply(&set, Known::Alive, Some(&states), false);
    assert!(off_rule.overlays.is_empty());
}

/// state-overlays 1211: the loops of a state with a cast overlay start when the cast's classic length has passed
/// (classic type 4 carrying overlay1/2), an Off / retire / reset before that drops them, a linked (aura) loop already
/// on the unit is kept on a refresh, an unlinked one restarts. Installed tables: Amplify Damage (9) on a monster,
/// Convicted (29, aura) on a monster, and every 1.14d state with a cast and a drawn loop.
#[test]
fn state_loops_follow_the_cast_and_linked_loops_stay_on_refresh() {
    use crate::wire::state_cues::{Known, StateCues, StateRows};
    use crate::wire::state_overlays::StateOverlayCue as Cue;
    use d2_gs::unit_states::StateMessage;
    use super::state_holds::{StateHolds, cast_duration_ms};
    d2r_assets::gamefiles::require();
    let states = StateRows::installed().expect("installed states.txt");
    let overlays = OverlayRows::installed().expect("installed overlay.txt");
    let mut world = hero();
    world.apply(&WorldEvent::Monster(MonsterPacket::Assign(MonsterAssign {
        id: ServerUnitId(50),
        class: MonsterClassId(10),
        position: Position { x: 14, y: 20 },
        life: Life128(128),
        bits: vec![1],
    })));
    let victim = overlay_recipient((1, 50), &world, |_| None).expect("assigned monster");
    let resolved = |cues: &mut StateCues| -> Vec<Cue> {
        std::mem::take(&mut cues.overlays).iter().map(|c| overlays.resolve(c, &mut std::collections::BTreeSet::new())).collect()
    };
    // One pass: cue -> state_commands -> admit at `now`, as play.rs does.
    let admit = |holds: &mut StateHolds, cues: &mut StateCues, now: u64| -> Vec<OverlayCommand> {
        resolved(cues)
            .iter()
            .flat_map(|cue| {
                let commands = state_commands(cue, &world, |_| None);
                let cast_ms = match cue { Cue::Set { cast: Some(c), .. } => cast_duration_ms(c), _ => None };
                holds.admit(now, cue, commands, cast_ms)
            })
            .collect()
    };

    // The installed clock of curse_hit: overlay.txt 10 frames at AnimRate 16 -> about 0.4 s.
    let curse_hit = overlays.pick("curse_hit", 50).expect("curse_hit row");
    let hit_ms = cast_duration_ms(&curse_hit).expect("curse_hit clock");
    eprintln!("state-overlays 1211: curse_hit (row {}) classic length {hit_ms} ms", curse_hit.id);
    assert!((380..=460).contains(&hit_ms), "curse_hit {hit_ms} ms");

    // Amplify Damage (9): cast curse_hit (69) now, curseamplifydamage (128) after the cast.
    let amp = StateMessage::Set { unit_type: 1, unit_id: 50, state: 9, stats: Vec::new() };
    let amp_off = StateMessage::Off { unit_type: 1, unit_id: 50, state: 9 };
    let row = |id: u16| *OVERLAY_ASSETS.iter().chain(HOLDS.iter()).find(|a| a.id == id).expect("listed row");
    let mut cues = StateCues::default();
    let mut holds = StateHolds::default();
    cues.apply(&amp, Known::Alive, Some(&states), false);
    let onset = admit(&mut holds, &mut cues, 1_000);
    assert_eq!(onset, [OverlayCommand::Once(OverlayAttachment { owner: victim, asset: row(69), aura: None })], "only the cast at the onset");
    assert_eq!(holds.waiting(), 1);
    assert!(holds.due(1_000 + hit_ms - 1).is_empty(), "the curse waits for the cast");
    let loop_ = OverlayCommand::Hold(OverlayAttachment { owner: victim, asset: row(128), aura: None });
    assert_eq!(holds.due(1_000 + hit_ms), [loop_]);
    assert!(holds.due(10_000).is_empty());
    // The draw slots: the cast starts at once, the curse after the cast.
    let mut host = Host { anchors: vec![(victim, 7)], ..Host::default() };
    let mut slots = OverlaySlots::default();
    slots.overlay_frame(onset, &mut host);
    assert_eq!(host.starts, [(victim, 69)]);
    slots.overlay_frame([loop_], &mut host);
    assert_eq!(host.starts, [(victim, 69), (victim, 128)]);
    // Unlinked refresh: cast again, the running curse restarts after the new cast (classic replace).
    cues.apply(&amp, Known::Alive, Some(&states), false);
    assert_eq!(admit(&mut holds, &mut cues, 5_000).len(), 1);
    assert_eq!(holds.due(5_000 + hit_ms), [loop_]);
    // Cursed and removed within the cast: the curse never starts, the cut goes through.
    cues.apply(&amp_off, Known::Alive, Some(&states), false);
    admit(&mut holds, &mut cues, 6_000);
    cues.apply(&amp, Known::Alive, Some(&states), false);
    admit(&mut holds, &mut cues, 7_000);
    cues.apply(&amp_off, Known::Alive, Some(&states), false);
    let off = admit(&mut holds, &mut cues, 7_100);
    assert!(off.contains(&OverlayCommand::Cut(victim, 128)), "{off:?}");
    assert_eq!((holds.waiting(), holds.due(60_000).len()), (0, 0), "dropped by the Off");
    // Retire (0x0A) and reset (act load) drop waiting loops too.
    for end in [OverlayCommand::Retire(victim), OverlayCommand::Reset] {
        cues.apply(&amp, Known::Alive, Some(&states), false);
        admit(&mut holds, &mut cues, 8_000);
        assert_eq!(holds.waiting(), 1);
        assert_eq!(holds.admit(8_010, &Cue::ClearAll, vec![end], None), [end]);
        assert_eq!(holds.waiting(), 0, "{end:?}");
        cues.apply(&amp_off, Known::Alive, Some(&states), false);
        admit(&mut holds, &mut cues, 8_020);
    }

    // Convicted (29, an `aura` state, no cast): the loop at once; a refresh keeps it; after the Off it starts again.
    let conv = StateMessage::Set { unit_type: 1, unit_id: 50, state: 29, stats: Vec::new() };
    let conv_off = StateMessage::Off { unit_type: 1, unit_id: 50, state: 29 };
    let mut cues = StateCues::default();
    let mut holds = StateHolds::default();
    cues.apply(&conv, Known::Alive, Some(&states), false);
    let first = admit(&mut holds, &mut cues, 0);
    assert_eq!(first, [OverlayCommand::Hold(OverlayAttachment { owner: victim, asset: row(120), aura: Some(29) })], "aura-turn 1212: a linked loop carries its state");
    cues.apply(&conv, Known::Alive, Some(&states), false);
    assert!(admit(&mut holds, &mut cues, 100).is_empty(), "a linked loop on the unit stays on a refresh");
    cues.apply(&conv_off, Known::Alive, Some(&states), false);
    assert_eq!(admit(&mut holds, &mut cues, 200), [OverlayCommand::Cut(victim, 120)]);
    cues.apply(&conv, Known::Alive, Some(&states), false);
    assert_eq!(admit(&mut holds, &mut cues, 300), first);

    // Sweep: every 1.14d state (0..=182) whose cue has a cast and a loop drawn on a monster: no loop at the onset,
    // each loop exactly at its cast's classic length.
    let mut swept = Vec::new();
    for state in 0..=182u16 {
        let Some(r) = states.row(state) else { continue };
        if r.overlay.cast.is_none() || r.overlay.holds.is_empty() {
            continue;
        }
        let mut cues = StateCues::default();
        let mut holds = StateHolds::default();
        cues.apply(&StateMessage::Set { unit_type: 1, unit_id: 50, state, stats: Vec::new() }, Known::Alive, Some(&states), false);
        let cue_list = resolved(&mut cues);
        let Some(Cue::Set { cast: Some(cast), .. }) = cue_list.first() else { continue };
        if crate::wire::state_overlays::own_state_function(state, None) {
            // Bone Armor (`setfunc 6`): not the generic order, so no delay (UNRESOLVED).
            assert_eq!(super::state_holds::cue_cast_ms(&cue_list[0]), None, "state {state}");
            continue;
        }
        let drawn = state_commands(&cue_list[0], &world, |_| None).iter().filter(|c| matches!(c, OverlayCommand::Hold(_))).count();
        if drawn == 0 {
            continue;
        }
        let ms = cast_duration_ms(cast).unwrap_or_else(|| panic!("state {state}: no clock for cast {}", cast.name));
        let onset = holds.admit(0, &cue_list[0], state_commands(&cue_list[0], &world, |_| None), Some(ms));
        assert!(onset.iter().all(|c| !matches!(c, OverlayCommand::Hold(_))), "state {state}: {onset:?}");
        assert!(holds.due(ms - 1).is_empty(), "state {state}");
        assert_eq!(holds.due(ms).len(), drawn, "state {state}");
        swept.push(format!("{state} {} cast {} {ms} ms, {drawn} loop(s)", r.name, cast.name));
    }
    eprintln!("state-overlays 1211 sweep:\n  {}", swept.join("\n  "));
    assert!(swept.len() >= 10, "{swept:#?}");
}

/// aura-turn 1212: the holds of a linked (states.txt `aura`) state carry their state to the draw slots and the host on
/// every unit the generic route draws (other players, the Druid spirits, Quickness); unlinked holds carry none; the
/// fed turn set names every aura state with overlays, whoever draws it.
#[test]
fn linked_holds_carry_their_aura_state_and_every_aura_state_is_fed() {
    use super::aura_turn::{turn_pairs, turn_states};
    use crate::wire::state_cues::{Known, StateCues, StateRows};
    use d2_gs::unit_states::StateMessage;
    d2r_assets::gamefiles::require();
    let states = StateRows::installed().expect("installed states.txt");
    let overlays = OverlayRows::installed().expect("installed overlay.txt");

    // The installed turn set (1.14d ids): every Paladin aura state, the warcries, the Druid spirits and Quickness.
    let turn = turn_states(states);
    eprintln!("aura-turn 1212: linked states with overlays {turn:?}");
    for state in [3, 4, 5, 8, 26, 28, 29, 32, 33, 34, 35, 36, 37, 40, 41, 42, 43, 44, 45, 46, 47, 48, 49, 50, 51, 147, 148, 149, 157] {
        assert!(turn.contains(&state), "state {state} takes the aura turn");
    }
    for state in [1, 2, 9, 14, 17, 94, 95, 128, 161, 162, 163, 174] {
        assert!(!turn.contains(&state), "state {state} is not a linked state with overlays");
    }

    // The fed pairs: players and monsters only, linked states only.
    let unit_states = vec![((0u8, 9u32), vec![9u16, 33, 149]), ((1, 50), vec![2, 26]), ((2, 4), vec![33])];
    assert_eq!(turn_pairs(&unit_states, &turn), [((0, 9), 33), ((0, 9), 149), ((1, 50), 26)]);

    // Another player (9) under Might, the three Druid spirits, Quickness and Conviction: each drawn hold names its
    // state; Amplify Damage (9) is no aura state.
    let mut world = hero();
    world.apply(&WorldEvent::Monster(MonsterPacket::Assign(MonsterAssign {
        id: ServerUnitId(50),
        class: MonsterClassId(10),
        position: Position { x: 14, y: 20 },
        life: Life128(128),
        bits: vec![1],
    })));
    let other_gen = |id: u32| (id == 9).then_some(1);
    let other = OverlayRecipient::OtherPlayer { id: 9, generation: 1 };
    let mut drawn = Vec::new();
    let mut slots = OverlaySlots::default();
    let mut host = Host { anchors: vec![(other, 10)], ..Host::default() };
    for (state, linked) in [(33u16, true), (147, true), (148, true), (149, true), (157, true), (28, true), (9, false)] {
        let mut cues = StateCues::default();
        cues.apply(&StateMessage::Set { unit_type: 0, unit_id: 9, state, stats: Vec::new() }, Known::Alive, Some(states), false);
        let cue_list: Vec<_> = std::mem::take(&mut cues.overlays).iter().map(|c| overlays.resolve(c, &mut std::collections::BTreeSet::new())).collect();
        let holds: Vec<OverlayAttachment> = cue_list
            .iter()
            .flat_map(|cue| state_commands(cue, &world, other_gen))
            .filter_map(|c| match c { OverlayCommand::Hold(a) => Some(a), _ => None })
            .collect();
        assert!(!holds.is_empty(), "state {state}: a drawn hold on the other player");
        for hold in &holds {
            assert_eq!(hold.owner, other);
            assert_eq!(hold.aura, linked.then_some(state), "state {state} row {}", hold.asset.name);
        }
        drawn.push(format!("{state}: {:?}", holds.iter().map(|h| h.asset.name).collect::<Vec<_>>()));
        slots.overlay_frame(holds.iter().copied().map(OverlayCommand::Hold), &mut host);
    }
    eprintln!("aura-turn 1212 other-player holds: {drawn:?}");
    // The slots start each hold with its state (the host tags the engine motion with it).
    assert!(host.auras.contains(&(205, Some(149))), "oak_sage with 149: {:?}", host.auras);
    assert!(host.auras.iter().any(|&(_, aura)| aura == Some(33)), "{:?}", host.auras);
    assert!(host.auras.iter().any(|&(_, aura)| aura == Some(157)), "{:?}", host.auras);
    assert!(host.auras.iter().any(|&(_, aura)| aura.is_none()), "the curse loop is untagged: {:?}", host.auras);
    // A held overlay that ended restarts with its tag.
    let oak = host.owners.iter().find(|&(_, &(_, id, _))| id == 205).map(|(&serial, _)| serial).expect("oak_sage running");
    host.owners.remove(&oak);
    host.auras.clear();
    slots.overlay_frame([], &mut host);
    assert_eq!(host.auras, [(205, Some(149))]);
}

#[test]
fn installed_local_bone_armor_admits_once_and_cuts_the_same_hold() {
    use crate::play::movement::MovementLane;
    use crate::wire::Wire;
    use d2_gs::d2gs::decode_world_typed;

    d2r_assets::gamefiles::require();
    assert!(state_holds::on(), "exercise the default ordered path");
    assert!(crate::wire::state_overlays::own_state_function(14, None));
    let mut world = ClientWorld::new("Owner");
    world.apply(&WorldEvent::PlayerAssigned {
        id: 8,
        class: 2,
        name: b"Owner".to_vec(),
        position: Position { x: 10, y: 20 },
    });
    let owner = overlay_recipient((0, 8), &world, |_| None).unwrap();
    assert!(matches!(owner, OverlayRecipient::Local { id: 8, .. }));
    let movement = MovementLane::new(None, false, false);
    let mut wire = Wire::new();
    let mut order = state_holds::StateHolds::default();
    let mut slots = OverlaySlots::default();
    let mut held = HeldSet::default();
    let mut host = Host {
        anchors: vec![(owner, 7)],
        ..Host::default()
    };
    assert_eq!(world.resistance.player_state(14), None);
    let baseline = [0xaa, 0, 8, 0, 0, 0, 8, 0xff];
    let set = [0xa8, 0, 8, 0, 0, 0, 10, 14, 0xff, 0x01];
    let off = [0xa9, 0, 8, 0, 0, 0, 14];
    for (now, raw, active) in [
        (0, &baseline[..], false),
        (1400, &set[..], true),
        (30000, &off[..], false),
    ] {
        let (event, len) = decode_world_typed(raw).unwrap().unwrap();
        assert_eq!(len, raw.len());
        wire.before_world(&world, &event);
        world.apply(&event);
        assert!(wire.play_step(&mut world, &event, raw, now, &movement).is_none());
        assert_eq!(world.resistance.player_state(14), Some(active));
        let cues = wire.take_state_overlays();
        if raw[0] == 0xaa {
            assert!(cues.is_empty());
            continue;
        }
        let [cue] = cues.as_slice() else {
            panic!("expected a single state cue: {cues:?}")
        };
        let immediate = state_commands(cue, &world, |_| None);
        let delay = state_holds::cue_cast_ms(cue);
        assert_eq!(delay, None);
        // Compare the ordered branch against the direct command path.
        let admitted = order.admit(now, cue, immediate.clone(), delay);
        assert_eq!(immediate, admitted);
        assert_eq!(order.waiting(), 0);
        if active {
            let [OverlayCommand::Once(cast), OverlayCommand::Hold(shell)] = admitted.as_slice() else {
                panic!("unexpected admission: {admitted:?}");
            };
            assert_eq!((cast.owner, cast.asset.id, cast.aura), (owner, 140, None));
            assert_eq!((shell.owner, shell.asset.id, shell.aura), (owner, 141, None));
        } else {
            assert_eq!(admitted, [OverlayCommand::Cut(owner, 141)]);
        }
        for command in &admitted {
            held.apply(command);
        }
        slots.overlay_frame(admitted, &mut host);
        if active {
            assert_eq!(host.starts, [(owner, 140), (owner, 141)]);
            assert_eq!(held.commands().len(), 1);
            // Complete the one-shot on the mock host. The same shell must stay alive.
            host.owners.retain(|_, (_, row, _)| *row != 140);
            for frame in 1..858 {
                let due = order.due(now + frame * 1000 / 30);
                assert!(due.is_empty());
                slots.overlay_frame(due, &mut host);
            }
            assert_eq!(host.owners.len(), 1);
            assert!(host.cuts.is_empty());
        }
    }
    assert!(held.commands().is_empty());
    slots.overlay_frame(order.due(32000), &mut host);
    assert_eq!(host.starts, [(owner, 140), (owner, 141)]);
    assert_eq!(host.cuts.len(), 1);
    assert!(host.owners.is_empty());
}
