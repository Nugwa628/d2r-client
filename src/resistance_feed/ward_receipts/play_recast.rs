//! Exercise the Play receive boundary in a separate libtest process. Only
//! that process may select the native ruleset and publish session caps.
use super::*;
use crate::{play::movement::MovementLane, ruleset, wire::Wire};
use d2r_render::world_frame::warcry_recipients::WarlockCommand;

struct Play {
    world: ClientWorld,
    movement: MovementLane,
    wire: Wire,
    now: u64,
}

impl Play {
    fn frame(&mut self, raw: &[u8]) {
        let (event, used) = decode_world_typed(raw).unwrap().unwrap();
        assert_eq!(used, raw.len());
        if raw[0] == 0x4d {
            assert!(matches!(
                &event,
                WorldEvent::Cast(CastPacket::AtPoint {
                    unit_type: PLAYER,
                    unit_id: ME,
                    skill: 387,
                    level: 1,
                    ..
                })
            ));
        }
        self.now += 1;
        self.wire.before_world(&self.world, &event);
        self.world.apply(&event);
        self.movement
            .observe(&event, self.world.position, self.world.player_id, self.now);
        assert!(
            self.wire
                .play_step(&mut self.world, &event, raw, self.now, &self.movement)
                .is_none()
        );
    }

    fn state(&mut self, message: StateMessage) {
        let raw = message
            .to_server_message(|s| self.world.resistance.send_width(s))
            .unwrap()
            .encode();
        self.frame(&raw);
    }

    fn mana(&mut self, value: u16) {
        let bits = 90u128
            | (u128::from(value) << 15)
            | (70 << 30)
            | (u128::from(POS.x) << 45)
            | (u128::from(POS.y) << 61);
        let mut raw = [0x95; 13];
        raw[1..].copy_from_slice(&bits.to_le_bytes()[..12]);
        self.frame(&raw);
    }

    fn commands(&self, pair: Option<(i32, i32)>, mana: u32) -> Vec<WarlockCommand> {
        check(&self.world, pair, mana);
        let visible = self
            .wire
            .states
            .units
            .get(&(PLAYER, ME))
            .is_some_and(|states| states.contains(&WARD));
        assert_eq!(
            visible,
            pair.is_some(),
            "wire state cues disagree with the owner list"
        );
        let snapshot = self
            .wire
            .warcry_recipients
            .snapshot(&self.world, &self.movement);
        let commands = snapshot.warlock_commands().unwrap();
        assert_eq!(commands.len(), usize::from(pair.is_some()));
        if let [command] = commands {
            let (id, assignment) = self.world.hud.skill_owner.unwrap().assignment();
            assert_eq!(command.owner, Recipient::Local { id, assignment });
            assert_eq!(command.action, WarlockAction::WardApplied);
        }
        commands.to_vec()
    }
}

#[test]
fn play_recast_and_break_revoke_undrawn_ward() {
    const CHILD: &str = "D2R_WARD_EXACT_CHILD";
    const DONE: &str = "ward completed Play assertions";
    let name = "resistance_feed::ward96::ward::play_recast_and_break_revoke_undrawn_ward";
    if std::env::var(CHILD).as_deref() != Ok(name) {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name, "--nocapture", "--test-threads=1"])
            .env(CHILD, name)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success() && stderr.lines().any(|line| line == DONE),
            "isolated Play test failed or did not run: {stdout}\n{stderr}"
        );
        return;
    }
    assert!(
        std::env::args()
            .skip(1)
            .eq(["--exact", name, "--nocapture", "--test-threads=1"].map(String::from))
    );
    ruleset::ward_native_child();
    let mut play = Play {
        world: ClientWorld::new("Ash"),
        movement: MovementLane::new(None, false, false),
        wire: Wire::new(),
        now: 0,
    };
    play.frame(&[0x03, 0, 1, 0, 0, 0, 1, 0, 0, 0, 0, 0]);
    let mut assignment = [0; 26];
    assignment[..9].copy_from_slice(&[0x59, ME as u8, 0, 0, 0, 7, b'A', b's', b'h']);
    assignment[22..].copy_from_slice(&[120, 0, 130, 0]);
    play.frame(&assignment);
    play.mana(131);
    play.state(baseline(ME));
    play.commands(None, 131);

    let cast = [
        0x4d, PLAYER, ME as u8, 0, 0, 0, 0x83, 1, 0, 0, 1, 120, 0, 130, 0, 0, 0,
    ];
    let full = 11_520;
    play.frame(&cast);
    play.commands(None, 131);
    play.state(set(ME, full, full));
    let queued = play.commands(Some((full, full)), 131);
    assert!(queued[0].pending());
    play.mana(111);
    play.state(set(ME, 7_891, full));
    assert_eq!(play.commands(Some((7_891, full)), 111), queued);
    play.frame(&cast);
    assert_eq!(play.commands(Some((7_891, full)), 111), queued);
    play.mana(91);
    assert_eq!(play.commands(Some((7_891, full)), 91), queued);
    // Keep the first render snapshot undrawn through the entire recast.
    for current in [full, 8_100, 4_133, 1_517] {
        play.state(set(ME, current, full));
        let next = play.commands(Some((current, full)), 91);
        assert_eq!(next, queued);
        assert!(next[0].pending());
    }
    play.frame(&[0xa9, PLAYER, ME as u8, 0, 0, 0, WARD as u8]);
    play.commands(None, 91);
    assert!(!queued[0].take());
    play.state(set(ME, full, full));
    let fresh = play.commands(Some((full, full)), 91);
    assert!(fresh[0].take());
    assert!(!play.commands(Some((full, full)), 91)[0].take());
    ruleset::set_negotiated_caps(0);
    assert!(
        play.wire
            .warcry_recipients
            .snapshot(&play.world, &play.movement)
            .warlock_commands()
            .is_none()
    );
    eprintln!("{DONE}");
}
