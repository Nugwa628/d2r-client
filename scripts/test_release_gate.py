"""CPU tests for scripts/release_gate.py's log analyzer: the drift rule's Teleport exemption (ZIP 47e gate), a
travel's late loading screen (ZIP 48 z48c frigid race), the Teleport landing search (ZIP 49c z49c lut) and the
identical-leg loop `move-loop` (z49b rogue.roof1, stall), the front-end leg f (frontend) and leg s, the packaged
d2-server.exe (tcpip-gate-leg-s: a fake server process for the ready line, the timeout, a non-zero exit and the
stdin-close stop; the stage, the verdict record and the packager's check).

The frigid.chest fixture contains movement, cast and correction lines. Its six 0x15
rebases came 5.8-9.8 s after the last move request and failed `drift-after-stop` before the exemption.

    python -I scripts/test_release_gate.py
"""
import importlib.util
import os
import sys

spec = importlib.util.spec_from_file_location("release_gate", os.path.join(os.path.dirname(os.path.abspath(__file__)), "release_gate.py"))
rg = importlib.util.module_from_spec(spec)
spec.loader.exec_module(rg)
fails = []


def check(name, got, want):
    ok = got == want
    print(("ok   " if ok else "FAIL ") + f"{name}: {got!r}" + ("" if ok else f" (want {want!r})"))
    if not ok:
        fails.append(name)


START = "move script: world ready, starting at 1 ms"
EXCERPT_47E = """\
input: cast 81263 ms opcode 0x0c hand Right skill 54 target Point { x: 3759, y: 5096 } stand false
move script: frigid.chest: teleport hop -> [3759, 5096] toward (3726, 5076) (d=52, try 0, stuck 0) -> none (confirmed position Some((3778, 5108)))
input: cast 81648 ms opcode 0x0c hand Right skill 54 target Point { x: 3765, y: 5100 } stand false
move script: frigid.chest: teleport hop -> [3765, 5100] toward (3726, 5076) (d=52, try 1, stuck 1) -> none (confirmed position Some((3778, 5108)))
move: wire 81662 ms S2C 0x15 type 1 id 1 local false point Position { x: 3759, y: 5096 } flags Some(1)
move: wire 81663 ms S2C 0x15 type 0 id 1 local true point Position { x: 3759, y: 5096 } flags Some(1)
move: correction 81663 0x15 rebase: server (3759, 5096) drawn [3778.00, 5108.00] -> [3759.00, 5096.00], jump 22.47, tolerance 3; last request 5795 ms ago
move: wire 81857 ms S2C 0x15 type 1 id 1 local false point Position { x: 3765, y: 5100 } flags Some(1)
move: wire 81859 ms S2C 0x15 type 0 id 1 local true point Position { x: 3765, y: 5100 } flags Some(1)
move: correction 81859 0x15 rebase: server (3765, 5100) drawn [3759.00, 5096.00] -> [3765.00, 5100.00], jump 7.21, tolerance 3; last request 5991 ms ago
move script: frigid.chest: teleport hop -> [3746, 5088] toward (3726, 5076) (d=39, try 2, stuck 0) -> none (confirmed position Some((3765, 5100)))
input: cast 82258 ms opcode 0x0c hand Right skill 54 target Point { x: 3752, y: 5092 } stand false
move script: frigid.chest: teleport hop -> [3752, 5092] toward (3726, 5076) (d=39, try 3, stuck 1) -> none (confirmed position Some((3765, 5100)))
move: wire 82465 ms S2C 0x15 type 0 id 1 local true point Position { x: 3752, y: 5092 } flags Some(1)
move: correction 82465 0x15 rebase: server (3752, 5092) drawn [3765.00, 5100.00] -> [3752.00, 5092.00], jump 15.26, tolerance 3; last request 6597 ms ago
move script: frigid.chest: teleport hop -> [3733, 5080] toward (3726, 5076) (d=26, try 0, stuck 0) -> none (confirmed position Some((3752, 5092)))
input: cast 82893 ms opcode 0x0c hand Right skill 54 target Point { x: 3739, y: 5084 } stand false
move script: frigid.chest: teleport hop -> [3739, 5084] toward (3726, 5076) (d=26, try 1, stuck 1) -> none (confirmed position Some((3752, 5092)))
move: wire 83070 ms S2C 0x15 type 0 id 1 local true point Position { x: 3739, y: 5084 } flags Some(1)
move: correction 83070 0x15 rebase: server (3739, 5084) drawn [3752.00, 5092.00] -> [3739.00, 5084.00], jump 15.26, tolerance 3; last request 7202 ms ago
move script: frigid.chest: teleport hop -> [3726, 5076] toward (3726, 5076) (d=13, try 2, stuck 0) -> none (confirmed position Some((3739, 5084)))
input: cast 83511 ms opcode 0x0c hand Right skill 54 target Point { x: 3726, y: 5076 } stand false
move script: frigid.chest: teleport hop -> [3726, 5076] toward (3726, 5076) (d=13, try 3, stuck 1) -> none (confirmed position Some((3739, 5084)))
move: wire 83721 ms S2C 0x15 type 0 id 1 local true point Position { x: 3725, y: 5077 } flags Some(1)
move: correction 83721 0x15 rebase: server (3725, 5077) drawn [3739.00, 5084.00] -> [3725.00, 5077.00], jump 15.65, tolerance 3; last request 7853 ms ago
move script: frigid.chest: BossNav open container rec=430 guid=66 mode=0 at [3726.0, 5076.0] (d=1.0) -> none (confirmed position Some((3725, 5077)))
input: cast 85532 ms opcode 0x0c hand Right skill 54 target Point { x: 3744, y: 5088 } stand false
move script: wsk.wpnav: teleport hop -> [3744, 5088] toward (3779, 5109) (d=54, try 0, stuck 0) -> none (confirmed position Some((3725, 5077)))
move: wire 85709 ms S2C 0x15 type 0 id 1 local true point Position { x: 3744, y: 5088 } flags Some(1)
move: correction 85709 0x15 rebase: server (3744, 5088) drawn [3725.00, 5077.00] -> [3744.00, 5088.00], jump 21.95, tolerance 3; last request 9841 ms ago
"""


# The waypoint's loading screen logs its first frame one line after the route's arrive step.
# It still belongs to that travel and should pass `loadscreen-without-level-change`.
FRIGID = """move script: frigid.wpmenu: the server opened the waypoint menu (0x63), level Some(109) -> none (confirmed position Some((5114, 5069)))
move script: frigid.travel: WaypointTravel to level 111 -> none (confirmed position Some((5114, 5069)))
d2r-client spawn: the loading screen stays up: entering the area
move script: frigid.arrive: level 111 ready (in_town Some(false), position Some((3778, 5108))) -> none (confirmed position Some((3778, 5108)))
d2r-client loadscreen: the loading screen shows (loadscreenpanelhd.json; first frame drawn in 130 ms); local video memory use 4.98 GB of a 15.95 GB budget
move script: frigid.wpclose: the waypoint menu is not open (no 0x63 since the press) -> none (confirmed position Some((3778, 5108)))
move script: frigid.arrived: shot frames-b/39-frigid.arrived-ui.png (waypoint menu open false) -> none (confirmed position Some((3778, 5108)))
d2r-client spawn: the loading screen ends: the hero's skill effects are built, the hero is placed and the ground is resident
d2r-client loadscreen: the loading screen ends after 2.5 s at progress 1.00; 3 sheets freed; local video memory use 5.63 GB of a 15.95 GB budget
"""
# Two of three Teleports landed 8 and 9 subtiles from the cast target.
LUT = """input: cast 116166 ms opcode 0x0c hand Right skill 54 target Point { x: 12600, y: 12064 } stand false
move: correction 116360 0x15 rebase: server (12600, 12063) drawn [12585.00, 12046.00] -> [12600.00, 12063.00], jump 22.67, tolerance 3; last request 2222 ms ago
input: cast 116791 ms opcode 0x0c hand Right skill 54 target Point { x: 12576, y: 12060 } stand false
move: correction 116964 0x15 rebase: server (12568, 12060) drawn [12600.00, 12063.00] -> [12568.00, 12060.00], jump 32.14, tolerance 3; last request 2826 ms ago
input: cast 117411 ms opcode 0x0c hand Right skill 54 target Point { x: 12557, y: 12084 } stand false
move: correction 117619 0x15 rebase: server (12548, 12084) drawn [12568.00, 12060.00] -> [12548.00, 12084.00], jump 31.24, tolerance 3; last request 3481 ms ago"""
SHOWS = "d2r-client loadscreen: the loading screen shows (loadscreenpanelhd.json; first frame drawn in 140 ms)"
ENDS = "d2r-client loadscreen: the loading screen ends after 1.0 s at progress 1.00"


def screens(v):
    return [f["line"] for f in v["hard_failures"] if f["rule"] == "loadscreen-without-level-change"]


def verdict(*parts):
    return rg.analyze_log("\n".join([START, *parts]), None, {"entries": []})


def drift(v):
    return [f["line"] for f in v["hard_failures"] if f["rule"] == "drift-after-stop"]


def corr(ms, sx, sy, kind="0x15 rebase", age=4000, tail="-> [{x}.00, {y}.00], jump 10.00"):
    return (f"move: correction {ms} {kind}: server ({sx}, {sy}) drawn [3700.00, 5000.00] " + tail.format(x=sx, y=sy)
            + f", tolerance 3; last request {age} ms ago")


def cast(ms, x, y, skill=54):
    return f"input: cast {ms} ms opcode 0x0c hand Right skill {skill} target Point {{ x: {x}, y: {y} }} stand false"


def main():
    # 1. the 47e excerpt: six server-confirmed teleports, no drift
    v = verdict(EXCERPT_47E)
    check("47e excerpt: no drift-after-stop", drift(v), [])
    check("47e excerpt: six teleport relocations, six corrections", (v["checks"]["teleport_relocations"], v["checks"]["corrections"]), (6, 6))
    # the same rebases without their casts are drift (the rule still bites)
    no_casts = "\n".join(l for l in EXCERPT_47E.splitlines() if not l.startswith("input: cast"))
    check("47e excerpt without the casts: six drift fails", len(drift(verdict(no_casts))), 6)

    # 2. a real walk drift after the excerpt (no cast) still fails
    check("walk drift after teleports: fails", len(drift(verdict(EXCERPT_47E, corr(90000, 3700, 5000)))), 1)
    # 3. a rebase far from the cast target, inside the window
    check("rebase 100 subtiles from the cast target: fails", len(drift(verdict(cast(95000, 3800, 5100), corr(95300, 3700, 5000)))), 1)
    # 4. a cast older than the window
    check("cast 3.5 s before the rebase: fails", len(drift(verdict(cast(100000, 3700, 5000), corr(103500, 3700, 5000)))), 1)
    # 5. one cast confirms one rebase
    check("second rebase at the same cast's target: fails",
          len(drift(verdict(cast(110000, 3700, 5000), corr(110200, 3700, 5000), corr(110400, 3700, 5000)))), 1)
    # 6. a rebase before the cast, and another skill's cast
    check("rebase before the cast: fails", len(drift(verdict(corr(119900, 3700, 5000), cast(120000, 3700, 5000)))), 1)
    check("non-Teleport cast (skill 36): fails", len(drift(verdict(cast(121000, 3700, 5000, skill=36), corr(121200, 3700, 5000)))), 1)
    # 7. a 0x5F report that kept the drawn position is drift even on a teleport target
    kept = corr(130200, 3700, 5000, kind="0x5F report on 0x95", tail="kept, d 28.02")
    check("0x5F report on 0x95 (kept) at the cast target: fails", len(drift(verdict(cast(130000, 3700, 5000), kept))), 1)
    # 8. an applied 0x95 rebase at the target is exempt; a landing 4 subtiles off is exempt
    check("0x95 rebase at the cast target: exempt", drift(verdict(cast(140000, 3700, 5000), corr(140300, 3700, 5000, kind="0x95 rebase"))), [])
    check("rebase 4 subtiles from the target: exempt", drift(verdict(cast(141000, 3700, 5000), corr(141300, 3704, 4997))), [])
    # 8b. z49c lut.wpnav: the server landed two Teleports 8 and 9 subtiles off their targets (landing search)
    v = verdict(LUT)
    check("z49c lut: landings 8 and 9 subtiles off are exempt", drift(v), [])
    check("z49c lut: three teleport relocations", v["checks"]["teleport_relocations"], 3)
    check("rebase 11 subtiles from the target: fails", len(drift(verdict(cast(142000, 3700, 5000), corr(142200, 3711, 5000)))), 1)
    # 9. casts do not carry over into the next leg's session (its own ms clock)
    check("cast in leg a, rebase in leg b: fails",
          len(drift(verdict(cast(150000, 3700, 5000), "release_gate leg b abc client_sha256 x start t", START, corr(150200, 3700, 5000)))), 1)

    # 10. z48c frigid: a travel's loading screen whose first frame follows the arrive step is the travel's own
    v = verdict(FRIGID)
    check("z48c frigid: late travel loading screen is not without-level-change", screens(v), [])
    check("z48c frigid: recorded as a late travel loading screen", v["checks"].get("late_travel_loadscreens"), [6])
    walk = "move script: frigid.walk: walk leg -> [3790, 5110] toward (3790, 5110) (d=12, try 0, stuck 0) -> none (confirmed position Some((3778, 5108)))"
    # 11. the HARD stays for a loading screen with no travel: after the travel's screen ended, a second one fails
    check("second loading screen after the travel's ended: fails", len(screens(verdict(FRIGID, walk, SHOWS, ENDS))), 1)
    # 12. a second screen while the travel's first is still up (no end line between them) fails too
    two = FRIGID.replace("d2r-client spawn: the loading screen ends", SHOWS + "\nd2r-client spawn: the loading screen ends", 1)
    check("two loading screens for one travel: fails", len(screens(verdict(two))), 1)
    # 13. a walk loading screen with no travel order at all fails (playtest-act4-walk-loadscreen)
    a4 = "move script: pandemonium.walk: walk leg -> [5050, 5020] toward (5050, 5020) (d=9, try 0, stuck 0) -> none (confirmed position Some((5043, 5018)))"
    check("walk loading screen without travel: fails", len(screens(verdict(a4, SHOWS, ENDS))), 1)
    # 14. a travel whose screen never showed does not cover a loading screen in the next scenario
    nxt = "move script: wsk.wpnav: walk leg -> [3744, 5088] toward (3779, 5109) (d=54, try 0, stuck 0) -> none (confirmed position Some((3725, 5077)))"
    no_screen = "\n".join(l for l in FRIGID.splitlines() if "loadscreen" not in l)
    check("uncovered screen in the next scenario: fails", len(screens(verdict(no_screen, nxt, SHOWS, ENDS))), 1)
    # 15. the ordinary order (screen before arrive) still passes and is not counted as late
    ordinary = "\n".join([FRIGID.splitlines()[1], SHOWS, FRIGID.splitlines()[3], ENDS])
    vo = verdict(ordinary)
    check("ordinary travel screen before arrive: passes", (screens(vo), vo["checks"].get("late_travel_loadscreens")), ([], None))


    # 16. Repeat the same 0x03 that moves nothing, from a standing
    # hero, for a leg 17 subtiles away; `route pending` lines between the sends do not break the row
    def leg(lx, ly, sx, sy, px, py, step="rogue.roof1", d=225):
        return (f"move script: {step}: gate roof: toward box 1025548418: run leg -> [{lx}, {ly}] toward (5623, 5743) "
                f"(d {d}, closest {d}) -> 0x03 Run(Position {{ x: {sx}, y: {sy} }}) (confirmed position Some(({px}, {py})))")
    pending = ("move script: rogue.roof1: gate roof: toward box 1025548418: route pending from (5848, 5733) toward "
               "(5623, 5743) (d 225, closest 225) -> none (confirmed position Some((5848, 5733)))")
    z49b = [leg(5831, 5739, 5848, 5733, 5848, 5735)] * 6 + [pending] + [leg(5831, 5739, 5848, 5733, 5848, 5733)] * 6
    loops = lambda v: [f["line"] for f in v["hard_failures"] if f["rule"] == "move-loop"]
    check("z49b identical no-move legs: one move-loop at the 10th send", loops(verdict(*z49b)), [12])
    # 17. a hero who runs one leg: the step repeats the leg itself while the confirmed cell lags (dc8906bda bank-go)
    check("running leg with a lagging confirmed cell: no move-loop", loops(verdict(*[leg(5174, 6136, 5174, 6136, 5200, 6111)] * 15)), [])
    # 18. a target a few subtiles off inside a wall (50c73250 depth-behind, leg 5 away): the gate's target, not a loop
    check("near unreachable spot (leg 5 away): no move-loop", loops(verdict(*[leg(5655, 4776, 5660, 4777, 5660, 4777, "rogue.depth-behind", 5)] * 15)), [])
    # 19. nine such sends, and a row broken by another step, stay below the rule
    check("nine no-move sends: no move-loop", loops(verdict(*z49b[:9])), [])
    other = "move script: rogue.roof1-shot: shot x.png (waypoint menu open false) -> none (confirmed position Some((5848, 5733)))"
    check("row broken by another step: no move-loop", loops(verdict(*z49b[:6], other, *z49b[6:12])), [])

    # 20. The 0x03 of the leg [6138, 4985] flips between the
    # leg and (6138, 5002) under a standing hero; the 4th return to an earlier send is the rule's line
    def home(sx, sy, px=6140, lx=6138, ly=4985):
        return (f"move script: rogue.home: gate roof home (6124, 4925): run leg -> [{lx}, {ly}] toward (6124, 4925) "
                f"(d 77, closest 77) -> 0x03 Run(Position {{ x: {sx}, y: {sy} }}) (confirmed position Some(({px}, 5002)))")
    alternating = [home(6139, 4986), home(6138, 4985), home(6138, 5002), home(6138, 4985), home(6138, 5002),
             home(6138, 4985, 6139), home(6138, 5002, 6139), home(6138, 4985), home(6138, 5002), home(6138, 4985)]
    flips = lambda v: [f["line"] for f in v["hard_failures"] if f["rule"] == "move-flip"]
    check("alternating sends: one move-flip at the 4th return (7th send; verdict line 1 is its header)", flips(verdict(*alternating)), [8])
    check("alternating sends: no move-loop", loops(verdict(*alternating)), [])
    # 21. a running leg whose send slides on (the lane's clamp from a moving drawn hero) never returns
    sliding = [home(6140 - k, 5002 - 2 * k, 6140) for k in range(12)]
    check("sliding sends of a running leg: no move-flip", flips(verdict(*sliding)), [])
    # 22. three returns (9bd526442 rogue.home, the hero went on) stay below the rule
    check("three returns: no move-flip", flips(verdict(*alternating[:6])), [])
    # 23. a leg within MOVE_LOOP_LEG of the hero (a near target) does not count
    check("near leg alternating: no move-flip", flips(verdict(*[home(6138, 4997 + 5 * (k % 2), 6140, 6138, 4997) for k in range(12)])), [])
    # 24. z49b's identical no-move row is move-loop, not move-flip
    check("z49b identical sends: no move-flip", flips(verdict(*z49b)), [])

    # 25. A Fallen pack on the leg causes three blocked
    # no-move legs, a Teleport escape, the wait for its landing, then runs from the landing cell: no move-loop
    def blocked(px, py, sx=None, sy=None):
        sx, sy = (px, py) if sx is None else (sx, sy)
        return (f"move script: rogue.roof2: gate roof: toward box 855520126: run leg -> [5634, 5148] toward (5302, 5263) "
                f"(d 353, closest 353, route left 357); units block: 41 unit(s) in the collision, the server path ends on "
                f"[{px}, {py}] with them and on [5634, 5148] without (nearest [[5652, 5125]]) -> 0x03 Run(Position {{ x: {sx}, y: {sy} }}) "
                f"(confirmed position Some(({px}, {py})))")
    tp = ("move script: rogue.roof2: gate roof: toward box 855520126: unit escape 1/6: Teleport hop to [5634, 5148] "
          "past the pack on the run leg [5634, 5148] toward (5302, 5263) (d 353, closest 353, route left 357) -> none "
          "(confirmed position Some((5655, 5123)))")
    wait = ("move script: rogue.roof2: gate roof: toward box 855520126: unit escape: waiting for the escape from "
            "(5655, 5123) to land (300 ms; toward (5302, 5263), d 353, closest 353) -> none (confirmed position Some((5655, 5123)))")
    landed = [blocked(5634, 5148, 5612, 5160)] * 3
    ok = verdict(*[blocked(5655, 5123)] * 3, tp, wait, *landed)
    check("pack escape that lands: no move-loop", loops(ok), [])
    check("pack escape: counted and warned", (ok["checks"]["unit_escapes"], [w["rule"] for w in ok["warnings"]].count("unit-escape")), (1, 1))
    # 26. an escape that does not move the hero keeps the row: the 10th identical no-move send fails as before
    stuck = [blocked(5655, 5123)] * 3 + [tp, wait] + [blocked(5655, 5123)] * 3 + [tp, wait] + [blocked(5655, 5123)] * 4
    check("pack escape that does not move the hero: move-loop at the 10th send (line 1 is the header)", loops(verdict(*stuck)), [15])
    # 27. In town with a hireling on the diagonal, a sidestep run is an
    # escape too: counted, no row break; one that lands ends the row, one that does not keeps it
    side = ("move script: rogue.roof2: gate roof: toward box 855520126: unit escape 1/6: sidestep run to [5659, 5119] "
            "around the units on the run leg [5634, 5148] toward (5302, 5263) (in town Some(true), teleport false; d 353, closest 353, "
            "route left 357) -> 0x03 Run(Position { x: 5659, y: 5119 }) (confirmed position Some((5655, 5123)))")
    ok = verdict(*[blocked(5655, 5123)] * 3, side, wait, *landed)
    check("sidestep that lands: no move-loop, counted", (loops(ok), ok["checks"]["unit_escapes"]), ([], 1))
    stuck = [blocked(5655, 5123)] * 3 + [side, wait] + [blocked(5655, 5123)] * 3 + [side, wait] + [blocked(5655, 5123)] * 4
    check("sidestep that does not move the hero: move-loop at the 10th send", loops(verdict(*stuck)), [15])

    hand_drift_tests()
    route_tests()
    generated_producer_tests()
    chest_tests()
    output_root_tests()
    check_diagnostic_tests()
    build_slot_tests()
    realm_host_tests()
    compiler_tests()
    frontend_tests()
    server_tests()


def hand_drift_tests():
    # Recorder joins use the hand driver without verdict()'s move-script START.
    def analyze(*lines, **kw):
        return rg.analyze_log("\n".join(lines), **kw)

    record = "hand: segment 0 Record secs=1.5 ms=16 hero=Some([3700.0, 5000.0]) server=Some([3700, 5000])"
    hold = "hand: segment 1 Hold { angle: 0.0 } secs=2.2 ms=1510 hero=Some([3700.0, 5000.0]) server=Some([3700, 5000])"
    up = "hand: segment 0 Up secs=2.5 ms=0 hero=None server=None"
    late = corr(6000, 3705, 5000, age=2000, tail="-> [{x}.00, {y}.00], jump 5.00")
    v = analyze(SHOWS, ENDS, late, record, late, hold, late)
    check("hand Record arms drift from segment zero", (drift(v), v["checks"]["corrections"]), ([5, 7], 3))
    v = analyze(record, hold)
    check("hand alone cannot satisfy route coverage", (v["route_started"], v["legs_started"], v["result"]), (False, [], "fail"))
    check("hand segment messages other than a start do not arm drift",
          drift(analyze(hold, "hand: segment 0 reached its end ms=500 hero=None", "echo " + record, late)), [])
    check("hand start age and distance boundaries",
          drift(analyze(up, late.replace("2000 ms", "1499 ms"), late.replace("2000 ms ago", "none"),
                        late.replace("jump 5.00", "jump 3.00"), late.replace("2000 ms", "1500 ms"))), [5])
    check("hand Teleport exempts one rebase", drift(analyze(record, cast(5900, 3705, 5000), late, late)), [4])

    travel, arrive = FRIGID.splitlines()[1:4:2]
    for step in ("travel", "enter"):
        order = travel.replace(".travel:", f".{step}:")
        v = analyze(START, order, record, START, late, arrive, late, SHOWS, ENDS, SHOWS)
        check(f"repeated starts cannot end {step} or grant another screen",
              (drift(v), screens(v), v["checks"].get("late_travel_loadscreens")), ([7], [10], [8]))
        check(f"first hand start during {step} must wait for arrival", drift(analyze(order, record, late, arrive, late)), [5])

    waypoint = "hand: Waypoint menu open, travel to level 111 ms=2000 hero=[3700.0, 5000.0]"
    landed = "hand: Waypoint arrived ms=5000 hero=[3800.0, 5100.0]"
    v = analyze(record, waypoint, record, late, SHOWS, late, ENDS, late, landed, late)
    check("hand waypoint protects travel until arrival", (drift(v), screens(v)), ([10], []))
    check("hand loading protects corrections until the screen ends", drift(analyze(record, SHOWS, late, ENDS, late)), [5])

    v = analyze("release_gate leg a start", record, START, late, "release_gate leg b start", late, up, late, legs=("a", "b"))
    check("new leg resets input and still needs its own move script",
          (drift(v), v["legs_started"], any(c.startswith("leg b:") for c in v["coverage_failures"])), ([4, 8], ["a"], True))


def route_tests():
    import io
    from contextlib import redirect_stdout
    from unittest.mock import patch

    route = rg.build_route()
    embedded = rg.EMBEDDED_ROUTE.read_text(encoding="utf-8").replace("\r\n", "\n")
    check("route parity: embedded gate_route.txt matches build_route()", embedded, route)

    out = io.StringIO()
    with patch.object(sys, "argv", ["release_gate.py", "route", "--check"]), redirect_stdout(out):
        rc = rg.main()
    check("route parity: route --check passes", (rc, "matches build_route()" in out.getvalue()), (0, True))

    leg_a = [line for line in rg.route_leg(route, "a").splitlines() if line and not line.startswith("#")]
    leg_b = [line for line in rg.route_leg(route, "b").splitlines() if line and not line.startswith("#")]
    tp_step = "rogue.tp 100 SelectRight 54"
    roof1_step = "rogue.roof1 200 Roof 700"
    panel_close_step = "rogue.panel-close 300 Panel 4"
    check("route ordering: leg a contains explicit Teleport selection before rogue.roof1",
          (leg_a.count(tp_step), leg_b.count(tp_step)), (1, 0))
    idx_close = leg_a.index(panel_close_step)
    idx_tp = leg_a.index(tp_step)
    idx_roof1 = leg_a.index(roof1_step)
    check("route ordering: rogue.tp runs after rogue.panel-close and immediately before rogue.roof1",
          (idx_close < idx_tp, idx_tp + 1 == idx_roof1), (True, True))
    select_right_steps = [line for line in leg_a if " SelectRight " in line]
    check("route ordering: SelectRight steps in leg a",
          select_right_steps, ["rogue.tp 100 SelectRight 54", "chaos.tp 100 SelectRight 54"])
    check("route ordering: chaos.tp still immediately precedes chaos.enter",
          leg_a.index("chaos.tp 100 SelectRight 54") + 1 == leg_a.index("chaos.enter 200 BossNav 108 5"), True)


def generated_producer_tests():
    line = "906 frame 2188 generated producer FAILED 80-80: unsupported or invalid encoded graph: re-produced window differs from its catalogued row"
    v = verdict(line)
    rules = [f["rule"] for f in v["hard_failures"]]
    check("generated producer FAILED triggers hard failure", ("generated-producer-failed" in rules, v["result"]), (True, "fail"))
    check("generated producer FAILED count recorded", v["rule_counts"].get("generated-producer-failed"), 1)
    clean = verdict("906 SRCCACHE frame 978: srccache: released after 5.0 s idle")
    check("clean log has no generated-producer-failed", clean["rule_counts"].get("generated-producer-failed"), None)


def chest_tests():
    def line(sc, detail):
        return f"move script: {sc}.chest-check: {detail} -> none (confirmed position Some((3687, 5084)))"

    def chest_fails(v):
        return [(f["scenario"], f["line"]) for f in v["hard_failures"] if f["rule"] == "chest-no-server-operate"]

    ok_frigid = line("frigid", "gate chest: server operate response: container rec=430 guid=67 at [3685.0, 5085.0] mode 2")
    unattempted_frigid = line("frigid", "gate chest: no container was pressed (none in AOI)")
    unattempted_wsk = line("wsk", "gate chest: no container was pressed (none in AOI)")
    gone_wsk = line("wsk", "gate chest: no server operate response: container guid=67 is no longer live")
    still_mode0_wsk = line("wsk", "gate chest: no server operate response: container rec=430 guid=67 at [3685.0, 5085.0] still mode 0")
    gone_frigid = line("frigid", "gate chest: no server operate response: container guid=67 is no longer live")
    still_mode0_frigid = line("frigid", "gate chest: no server operate response: container rec=430 guid=67 at [3685.0, 5085.0] still mode 0")

    v = verdict(ok_frigid)
    check("chest: successful Frigid chest passes check and coverage",
          (chest_fails(v), v["checks"]["chest"], "chest" in v["coverage"]["frigid"]["missing"]),
          ([], [{"scenario": "frigid", "ok": True, "exercised": True, "line": 2}], False))

    v = verdict(unattempted_frigid)
    check("chest: unattempted required Frigid chest fails coverage without hard failure",
          (chest_fails(v), v["checks"]["chest"], "chest" in v["coverage"]["frigid"]["missing"],
           any(c.startswith("frigid:") and "chest" in c for c in v["coverage_failures"])),
          ([], [{"scenario": "frigid", "ok": False, "exercised": False, "line": 2}], True, True))
    v = verdict()
    check("chest: absent required Frigid chest fails coverage without hard failure",
          (chest_fails(v), "chest" in v["coverage"]["frigid"]["missing"]), ([], True))

    v = verdict(unattempted_wsk)
    check("chest: unattempted optional WSK chest has no hard failure or WSK coverage failure",
          (chest_fails(v), v["checks"]["chest"], "chest" in v["coverage"]["wsk"]["missing"]),
          ([], [{"scenario": "wsk", "ok": False, "exercised": False, "line": 2}], False))
    v = verdict(ok_frigid, unattempted_wsk)
    check("chest: Frigid success with unattempted optional WSK chest has no hard failure or chest coverage failure",
          (chest_fails(v), "chest" in v["coverage"]["frigid"]["missing"], "chest" in v["coverage"]["wsk"]["missing"]),
          ([], False, False))

    for label, sc, entry in (
        ("WSK gone", "wsk", gone_wsk),
        ("WSK still mode 0", "wsk", still_mode0_wsk),
        ("Frigid gone", "frigid", gone_frigid),
        ("Frigid still mode 0", "frigid", still_mode0_frigid),
    ):
        v = verdict(entry)
        check(f"chest: negative {label} triggers chest-no-server-operate",
              (chest_fails(v), v["checks"]["chest"], v["rule_counts"].get("chest-no-server-operate"), v["result"]),
              ([(sc, 2)], [{"scenario": sc, "ok": False, "exercised": True, "line": 2}], 1, "fail"))

    v = verdict(ok_frigid, gone_wsk)
    check("chest: successful Frigid followed by negative WSK still fails",
          (chest_fails(v), v["rule_counts"].get("chest-no-server-operate"), v["result"]),
          ([("wsk", 3)], 1, "fail"))


# Front-end fixture covering the header, loop arming, stage open, guard failures and timeout.
GUARD = ("render input: Standard668 guard PS b10[31].3 = 0x0 (actual 0x3); upload window 2: renderer preparation: ready "
         "owner: graph: source authority: closed or revoked source/demand/domain")
FRONTEND_49C = [
    "frontend_check stage X:\\example\\stages\\check\\x shadow 3 cap 300",
    "realm: charlist Hero class=1 lvl=99 flags=0x0f20 act=0",
    "REALM_LOOP: armed dir=X:\\example\\frames\\frontend\\loop game2=abc",
    "d2r-client realm: opening the 3D stage of the realm screens on its thread (1 characters, [1680, 945])",
    "d2r-client realm: stage specifications in 133 ms (loadperf, before the open's own split)",
    "realm stage open: " + GUARD,
    "REALM_LOOP: safety timeout in phase WaitInitialSelect screen=Select busy=false",
    "d2r-client realm: stage retirement: " + GUARD,
    "d2r-client stablepath: the client's process is ending (code 0)",
]
FRONTEND_PASS = [
    "release_gate leg f 0123abc client_sha256 00ff shadow 3 start 2026-12-09T12:00:00Z",
    "REALM_LOOP: armed dir=X:\\frames-f game2=abc",
    "d2r-client realm: opening the 3D stage of the realm screens on its thread (1 characters, [1920, 1080])",
    "d2r-client realm: 3D stage open: stages [\"act1\"]",
    "REALM_LOOP: 01-select-initial rows=1 selected=Some(0) looks=1",
    "REALM_LOOP: launching Game 1 (Private Play diff=0, idx=0)",
    "hand: segment 0 Up secs=2.5 ms=0 hero=None server=None",
    "hand: segment 8 SaveExit secs=1.5 ms=21000 hero=None server=None",
    "REALM_LOOP: 02-select-return rows=1 selected=Some(0) looks=1 notice=None",
    "REALM_LOOP: single-game proof complete; exiting cleanly",
]


GATEWAY_ARGS = ["--gateway-rev", "c" * 40, "--gateway-sha256", "d" * 64]


def output_root_tests():
    from unittest.mock import patch

    for cmd, args in (("run", [*GATEWAY_ARGS, "--skip-build", "--legs", "sfab"]),
                      ("check", ["--commit", "a" * 40]), ("server", [])):
        for flags, expected in (([], "configured gate"), (["--out-root", "job gate"], "job gate")):
            argv = ["release_gate.py", cmd, *args, *flags]
            with (patch.object(rg, "DEFAULT_OUT", rg.Path("configured gate")), patch.object(sys, "argv", argv),
                  patch.object(rg, f"cmd_{cmd}") as handler):
                rg.main()
                check(f"{cmd} output root", handler.call_args.args[0].out_root, expected)


def check_diagnostic_tests():
    """Exercise the check parser and handler in process with synthetic verdicts only."""
    import io
    import json
    import tempfile
    from contextlib import redirect_stderr, redirect_stdout
    from unittest.mock import patch

    commit, client, digest, rev = "c" * 40, "a" * 64, "b" * 64, "d" * 40
    marker = "QZLEAK"
    hostile = marker + "/fixture\nrelease gate PASS\x1b[0m"
    base = {"schema": rg.SCHEMA, "commit": commit, "result": "pass", "client_sha256": client}
    server = {"result": "pass", "sha256": digest, "revision": rev}
    server_args = ["--server-sha256", digest, "--server-rev", rev]
    with tempfile.TemporaryDirectory(prefix=marker) as tmp:
        root = rg.Path(tmp) / (marker + " gate")
        path = root / commit / "verdict.json"

        def probe(name, reason, *args, key=commit, status=1):
            argv = ["release_gate.py", "check", "--commit", key, "--out-root", str(root), *args]
            out, err = io.StringIO(), io.StringIO()
            with patch.object(sys, "argv", argv), redirect_stdout(out), redirect_stderr(err):
                rc = rg.main()
            text = out.getvalue()
            # Report only predicates so even a failing control cannot echo the rejected input.
            safe = all(token.casefold() not in text.casefold() for token in (marker, tmp, "\x1b"))
            check("check diagnostics: " + name,
                  (rc, reason in text, safe, len(text.splitlines()), not err.getvalue()),
                  (status, True, True, 1, True))

        missing = f"no release-gate verdict for {commit} (verdict.json missing or unreadable)"
        probe("missing root", missing)
        probe("non-hash commit", "no release-gate verdict for unknown", key=marker)
        check("check leaves missing root absent", root.exists(), False)
        path.parent.mkdir(parents=True)
        probe("missing verdict", missing)
        path.mkdir()
        probe("directory instead of file", missing)
        path.rmdir()
        duplicate = b'{"result":"fail",' + json.dumps(base).encode()[1:]
        for name, data in (("bad UTF-8", b"\xff"), ("truncated", b'{"QZLEAK":'),
                           ("non-object", b'["QZLEAK"]'), ("duplicate result", duplicate),
                           ("excessive nesting", b'{"x":' + b"[" * 5000 + b"]" * 5000 + b"}")):
            path.write_bytes(data)
            probe(name, missing)

        def write(**fields):
            path.write_text(json.dumps(base | fields), encoding="utf-8")

        write(result="fail", rule_counts={hostile: 1}, coverage_failures=[hostile])
        probe("rule details", f"release gate FAILED for {commit}")
        write(client_sha256=hostile, dxcompiler_sha256=hostile)
        probe("recorded client", "verdict client SHA-256", "--client-sha256", client)
        probe("recorded compiler", "verdict dxcompiler.dll SHA-256", "--dxcompiler-sha256", digest)
        write()
        probe("requested client", "verdict client SHA-256", "--client-sha256", hostile)
        probe("missing server", "has no leg s", "--server-sha256", hostile)
        write(server=server | {"result": "fail", "failure": "exit code 1\n" + hostile})
        probe("server failure suffix", "FAILED: see server leg in verdict.json", *server_args)
        write(server=server | {"sha256": hostile, "revision": hostile})
        probe("recorded server fields", "tested d2-server.exe unknown (unknown)", *server_args)
        write(server=server, finished_utc=hostile)
        probe("requested server digest", "not the packaged unknown", "--server-sha256", hostile)
        probe("requested revision", "not unknown", "--server-sha256", digest, "--server-rev", hostile)
        probe("timestamp with matching pins", f"release gate PASS for {commit} (unknown)", *server_args, status=0)


def build_slot_tests():
    import tempfile
    from unittest.mock import patch

    with tempfile.TemporaryDirectory() as d:
        root = rg.Path(d)
        helper, log = root / "build_slots.py", root / "build.log"
        with (patch.object(rg, "BUILD_SLOTS", helper), patch.object(subprocess, "call", return_value=0) as call,
              patch.object(subprocess, "Popen", side_effect=AssertionError("unexpected process"))):
            rc = rg.build(root, root / "target", log, 1)
            check("missing build slot helper stops before log or process", (rc, log.exists(), call.called), (2, False, False))
            helper.touch()
            check("configured slot helper", rg.build(root, root / "target", log, 1), 0)
            prefix = [sys.executable, "-I", str(helper), "run", "--job", "release-gate", "--", "cargo"]
            check("each build uses the configured slot helper",
                  [c.args[0][:len(prefix)] == prefix for c in call.call_args_list], [True] * 3)
        with (patch.object(rg, "BUILD_SLOTS", None), patch.object(subprocess, "call", return_value=0) as call,
              patch.object(subprocess, "Popen", side_effect=AssertionError("unexpected process"))):
            check("no slot wrapper builds directly", rg.build(root, root / "target", log, 1), 0)
            check("each direct build starts cargo", [c.args[0][0] for c in call.call_args_list], ["cargo"] * 3)
    with tempfile.TemporaryDirectory() as d:
        runner = rg.Path(d) / "gpu_run.py"
        with patch.object(rg, "GPU_RUN", runner), patch.object(rg.LAYOUT, "setting", return_value=str(runner)):
            check("missing GPU runner refuses GPU legs", rg.gpu_runner_problem("sfab") is not None, True)
            check("the server leg needs no GPU runner", rg.gpu_runner_problem("s"), None)
            runner.touch()
            check("configured GPU runner", rg.gpu_runner_problem("sfab"), None)
        with patch.object(rg.LAYOUT, "setting", return_value=""):
            check("unset GPU runner refuses GPU legs", rg.gpu_runner_problem("a") is not None, True)
    with tempfile.TemporaryDirectory() as d:
        settings = rg.Path(d) / "settings.json"
        settings.write_text('{"host_share": "{layout_root}/host", "gpu_run": "{host_share}/gpu_run.py", '
                            '"scratch_root": "{missing}/x"}', encoding="utf-8")
        env = {"D2_SETTINGS": str(settings), "D2R_LAYOUT_ROOT": d}
        with patch.dict(os.environ, env):
            for key in ("D2R_GPU_RUN_PY", "D2R_SCRATCH_ROOT"):
                os.environ.pop(key, None)
            check("a setting may reference another settings file key",
                  rg.LAYOUT.path("gpu_run"), rg.Path(d) / "host/gpu_run.py")
            try:
                rg.LAYOUT.setting("scratch_root")
                got = None
            except SystemExit as e:
                got = str(e)
            check("an unknown reference fails", got, "d2layout: unknown setting reference")
            try:
                rg.LAYOUT.setting("host_share")
                got = None
            except KeyError:
                got = "KeyError"
            check("an unknown setting name fails", got, "KeyError")


def realm_host_tests():
    import argparse
    import tempfile
    from unittest.mock import patch

    for host in ("localhost", "gate-1.example.test", "192.0.2.1", None):
        argv = ["release_gate.py", "run", *GATEWAY_ARGS] + (["--realm-host", host] if host else [])
        with patch.object(sys, "argv", argv), patch.object(rg, "cmd_run") as run:
            rg.main()
            args = run.call_args.args[0]
        check(f"realm arguments for {host}", rg.realm_args(args), ["--server", host] if host else [])
    for bad in ("", "a..b", "-x", "x-", "a" * 64, "999.1.1.1", "host:80", "a b", "a&b", "a|b",
                "a^b", "%PATH%", "!var!", 'a"b', "a\nb", "a>file", "::1", "é",
                "bnet.minimoo.eu", "asgardpvp.com", "play.asgardpvp.com", "asgard.example.test"):
        try:
            rg.realm_host(bad)
        except argparse.ArgumentTypeError:
            continue
        check(f"invalid realm host {bad!r} rejected", False, True)

    argv = ["release_gate.py", "run", *GATEWAY_ARGS, "--madwars", "--account-index", "2"]
    with patch.object(sys, "argv", argv), patch.object(rg, "cmd_run") as run:
        rg.main()
        args = run.call_args.args[0]
    check("madwars flag and account index parsed", (args.madwars, args.realm_host, args.account_index), (True, None, 2))
    try:
        with patch.object(sys, "argv", ["release_gate.py", "run", *GATEWAY_ARGS, "--madwars", "--realm-host", "localhost"]):
            rg.main()
        check("madwars and realm-host mutually exclusive", False, True)
    except SystemExit as exc:
        check("madwars and realm-host mutually exclusive", exc.code, 2)

    with tempfile.TemporaryDirectory() as d:
        comp = rg.Path(d)
        (comp / "other.cmd").touch()
        try:
            rg.companion_play_cmd(comp)
        except FileNotFoundError:
            pass
        else:
            check("missing Play.cmd refused", False, True)
        (comp / "Play.cmd").touch()
        check("gate launcher", rg.companion_play_cmd(comp).name, "Play.cmd")


def compiler_tests():
    import tempfile
    from types import SimpleNamespace
    from unittest.mock import patch

    data = {"D2R_GAME": "custom install", "D2R_CLASSIC_DIR": "classic", "D2R_CLASSIC_ITEMSTATCOST": "columns.txt"}
    overrides = {"D2R_GAME_FILES": "old", "D2R_PREPARED_DIR": "old", "D2R_TRANSLATED": "old",
                 "D2R_GPU_LOCK_DIR": "test", "D2R_HAND": "old", "D2R_REALM_PASSWORD": "fake"}
    with patch.dict(os.environ, data | overrides | {"PATH": "bin"}, clear=True):
        check("clean_env keeps installs, strips inherited caches, test lock and drivers", rg.clean_env(), data | {"PATH": "bin"})

    with tempfile.TemporaryDirectory() as d:
        root = rg.Path(d)
        comp, stage = root / "companions", root / "bin"
        comp.mkdir()
        stage.mkdir()
        compiler = b"development compiler"
        (comp / "dxcompiler.dll").write_bytes(compiler)
        digest = rg.stage_dxcompiler(comp, stage)
        check("compiler-only companions", digest, rg.hashlib.sha256(compiler).hexdigest())

        def verify():
            v = {"result": "pass", "rule_counts": {}, "hard_failures": []}
            rg.verify_dxcompiler(v, stage, digest)
            return v["result"], v["dxcompiler_sha256"], v["rule_counts"]

        (comp / "dxcompiler.dll").write_bytes(b"another compiler")
        check("verdict follows staged bytes", verify(), ("pass", digest, {}))
        (stage / "dxcompiler.dll").write_bytes(b"another compiler")
        check("staged compiler replacement fails", verify(), ("fail", digest, {"dxcompiler": 1}))
        (stage / "dxcompiler.dll").rename(stage / "moved.dll")
        check("missing staged compiler fails", verify(), ("fail", digest, {"dxcompiler": 1}))
        (stage / "dxcompiler.dll").write_bytes(compiler)
        (stage / "dxil.dll").touch()
        check("validator added during gate fails", verify(), ("fail", digest, {"dxcompiler": 1}))



def frontend_tests():
    import subprocess
    import tempfile

    def fe(lines, **kw):
        return rg.analyze_log("\n".join(lines), None, None, **kw)

    def counts(v):
        return v["rule_counts"]

    def cov(v, word="leg f"):
        return [c for c in v["coverage_failures"] if word in c]

    # 25. the ZIP 49c front end: two guard lines (stage open, stage retirement) and the WaitInitialSelect timeout
    v = fe(FRONTEND_49C, frontend_only=True)
    check("49c front end: guard, stage fault and loop timeout",
          counts(v), {"realm-loop-timeout": 1, "realm-stage-fault": 2, "standard-guard": 2})
    check("49c front end: rule lines (header is line 1)",
          [(f["rule"], f["line"]) for f in v["hard_failures"]],
          [("standard-guard", 6), ("realm-stage-fault", 6), ("realm-loop-timeout", 7), ("standard-guard", 8), ("realm-stage-fault", 8)])
    check("49c front end: only `armed` reached; coverage names the missing milestones",
          (v["frontend"]["milestones"], v["frontend"]["shadow"], len(cov(v, "never reached stage-open, character-select"))), ({"armed": 3}, 3, 1))
    check("49c front end: fails", v["result"], "fail")
    # 26. the same lines under the gate's own leg f header, inside a gate run
    gate_49c = ["release_gate leg f 663f9e2ba client_sha256 00 shadow 3 start x"] + FRONTEND_49C[1:]
    check("49c as gate leg f: same rules", counts(fe(gate_49c, legs=("f",))), counts(v))
    # 27. a front end that reaches every milestone with shadows on passes (front end alone)
    v = fe(FRONTEND_PASS, frontend_only=True)
    check("passing front end: pass, every milestone, two hand segments",
          (v["result"], sorted(v["frontend"]["milestones"]), v["frontend"]["hand_segments"]),
          ("pass", sorted(k for k, _ in rg.FRONTEND_MILESTONES), 2))
    # 28. Shadow Quality 0 (or no shadow in the header) fails coverage
    check("front end with shadow 0: coverage fail", len(cov(fe([FRONTEND_PASS[0].replace("shadow 3", "shadow 0")] + FRONTEND_PASS[1:], frontend_only=True), "Shadow Quality")), 1)
    check("front end without a shadow field: coverage fail", len(cov(fe([FRONTEND_PASS[0].replace(" shadow 3", "")] + FRONTEND_PASS[1:], frontend_only=True), "Shadow Quality")), 1)
    # 29. Game 1 without the hand script (no --test-drivers): the loop times out in WaitReturnSelect
    no_hand = [l for l in FRONTEND_PASS[:6]] + ["REALM_LOOP: safety timeout in phase WaitReturnSelect screen=Game busy=false"]
    v = fe(no_hand, frontend_only=True)
    check("Game 1 without the hand script: loop timeout, missing return, hand warning",
          (counts(v), len(cov(v, "never reached character-select-return, proof-complete")), [w["rule"] for w in v["warnings"]]),
          ({"realm-loop-timeout": 1}, 1, ["frontend-no-hand-script"]))
    # 30. every stage fault form; the stage's normal lines are not faults
    faults = ["d2r-client realm: stage frame failed (logged once): x", "d2r-client realm: stage select: x (logged once)",
              "d2r-client realm: stage retirement: x", "d2r-client realm: stage thread: x (UI over the cleared frame)",
              "d2r-client realm: the stage open thread panicked (UI over the cleared frame)", "d2r-client realm: stage surface refused: x",
              "realm stage open: x", "realm stage specifications: x"]
    check("eight stage fault forms", counts(verdict(*faults)).get("realm-stage-fault"), 8)
    normal = FRONTEND_PASS[2:4] + ["d2r-client realm: stage specifications in 133 ms (loadperf)", "d2r-client realm: the window presents the 3D stage (Bgra8UnormSrgb, 1920x1080)"]
    check("normal stage lines: no fault", counts(verdict(*normal)), {})
    check("Shadow Quality refused: hard fail", counts(verdict("d2r-client options: Shadow Quality 3 refused: no device")), {"shadow-quality-refused": 1})
    check("guard inside a route leg: hard fail", counts(verdict("render: " + GUARD)), {"standard-guard": 1})
    # 31. a gate run without leg f fails coverage; with a passing leg f it does not (and f needs no `world ready`)
    route_a = ["release_gate leg a 0123abc client_sha256 00ff start x", START]
    check("gate run without leg f: coverage names it", len(cov(fe(route_a, legs=("a",)), "(front end) was not run")), 1)
    v = fe(FRONTEND_PASS + route_a, legs=("f", "a"))
    check("gate run with a passing leg f: no leg f coverage failure", cov(v), [])
    check("gate run with a passing leg f: no hard failure", counts(v), {})
    check("legs given as f only: route coverage still expected", any("never" in c and "route" in c for c in fe(FRONTEND_PASS, legs=("f",))["coverage_failures"]), True)
    # 32. the old analyzer interface (legs None, route log alone) does not ask for the front end
    check("route log alone (legs None): no front-end coverage", cov(verdict(), "front end"), [])

    # 33. feed: the credentials reach the client's stdin, never its argv
    with tempfile.TemporaryDirectory() as d:
        prof = os.path.join(d, "p.txt")
        with open(prof, "w", encoding="utf-8") as f:
            f.write("account: acc\npassword: s3cret\ncharacter: Hero\n")
        client = [sys.executable, "-I", "-c", "import sys; a, p = sys.stdin.readline().strip(), sys.stdin.readline().strip(); "
                  "sys.exit(0 if (a, p) == ('acc', 's3cret') and 's3cret' not in ' '.join(sys.argv) else 3)"]
        check("feed: account and password on stdin", rg.feed([prof, "--", *client]), 0)
        check("feed: the profile's character line", rg.profile_character(rg.Path(prof)), "Hero")
        with open(prof, "w", encoding="utf-8") as f:
            f.write("account: acc\n")
        check("feed: profile without a password", rg.feed([prof, "--", *client]), 2)
        check("feed: bad usage", rg.feed([prof, *client]), 2)
        # Exercise each partially populated profile without ever starting a child.
        import io
        from contextlib import redirect_stderr, redirect_stdout
        from unittest.mock import patch

        for field, marker in (("account", "SyntheticAccount489"), ("password", "SyntheticPassword725")):
            with open(prof, "w", encoding="utf-8") as f:
                f.write(f"{field}: {marker}\n")
            out, err = io.StringIO(), io.StringIO()
            with patch.object(rg.subprocess, "Popen") as start, redirect_stdout(out), redirect_stderr(err):
                rc = rg.feed([prof, "--", "unused-client"])
            diagnostic = out.getvalue() + err.getvalue()
            check(f"feed: invalid profile keeps {field} private",
                  (rc, start.called, "release_gate feed:" in diagnostic, marker in diagnostic),
                  (2, False, True, False))
        r = subprocess.run([sys.executable, "-I", os.path.join(os.path.dirname(os.path.abspath(__file__)), "release_gate.py"), "feed"],
                           capture_output=True, text=True)
        check("feed via main(): usage exit 2", r.returncode, 2)

        # Markdown accounts file (.workspace/realm-test-accounts.md format) with multi-account selection and --env override.
        md = os.path.join(d, "realm-test-accounts.md")
        with open(md, "w", encoding="utf-8") as f:
            f.write("# Realm test accounts\nMadWars only.\n- alpha_acc / alpha_pwd\n- beta_acc / beta_pwd\n")
        check("read_profile: markdown entry 0", rg.read_profile(rg.Path(md), index=0), ("alpha_acc", "alpha_pwd"))
        check("read_profile: markdown entry 1", rg.read_profile(rg.Path(md), index=1), ("beta_acc", "beta_pwd"))
        check("read_profile: out-of-range entry", rg.read_profile(rg.Path(md), index=2), ("", ""))
        check_md_2 = [sys.executable, "-I", "-c", "import sys; a, p = sys.stdin.readline().strip(), sys.stdin.readline().strip(); "
                      "sys.exit(0 if (a, p) == ('beta_acc', 'beta_pwd') and 'beta_pwd' not in ' '.join(sys.argv) else 3)"]
        check("feed: markdown --account-index 2 on stdin", rg.feed([md, "--account-index", "2", "--", *check_md_2]), 0)
        check_env_child = [sys.executable, "-I", "-c",
                           "import os, sys; a, p = sys.stdin.readline().strip(), sys.stdin.readline().strip(); "
                           "leaked = any(k.startswith('D2R_REALM_ACCOUNT') or k.startswith('D2R_REALM_PASSWORD') for k in os.environ); "
                           "sys.exit(0 if (a, p) == ('env_acc', 'env_pwd') and not leaked else 3)"]
        with patch.dict(os.environ, {"D2R_REALM_ACCOUNT": "env_acc", "D2R_REALM_PASSWORD": "env_pwd"}):
            check("feed: --env passes stdin and strips credential env from child", rg.feed(["--env", "--", *check_env_child]), 0)
        for key, marker in (("D2R_REALM_ACCOUNT", "SyntheticEnvAcct901"), ("D2R_REALM_PASSWORD", "SyntheticEnvPwd902")):
            out, err = io.StringIO(), io.StringIO()
            with patch.dict(os.environ, {key: marker}, clear=True), patch.object(rg.subprocess, "Popen") as start, \
                    redirect_stdout(out), redirect_stderr(err):
                rc = rg.feed(["--env", "--", "unused-client"])
            diagnostic = out.getvalue() + err.getvalue()
            check(f"feed: partial --env keeps {key} private",
                  (rc, start.called, "release_gate feed:" in diagnostic, marker in diagnostic),
                  (2, False, True, False))

    # 34. deps native hook: `run` refuses a tree whose lockfile brings back a native crate
    with tempfile.TemporaryDirectory() as d:
        os.makedirs(os.path.join(d, "d2r-client"))
        lock = os.path.join(d, "d2r-client", "Cargo.lock")
        with open(lock, "w", encoding="utf-8") as f:
            f.write('version = 4\n\n[[package]]\nname = "structured-zstd"\nversion = "0.4.4"\nsource = "registry+https://github.com/rust-lang/crates.io-index"\n')
        check("native hook: clean lockfile", rg.native_violations(rg.Path(d)), [])
        with open(lock, "a", encoding="utf-8") as f:
            f.write('\n[[package]]\nname = "zstd-sys"\nversion = "2.0.13+zstd.1.5.6"\nsource = "registry+https://github.com/rust-lang/crates.io-index"\n')
        check("native hook: zstd-sys in the lockfile", [x["rule"] for x in rg.native_violations(rg.Path(d))], ["lock-crate"])

    # 35. nobevy 1209 hook: `run` refuses a tree that brings Bevy back (lockfile or Rust path)
    with tempfile.TemporaryDirectory() as d:
        os.makedirs(os.path.join(d, "d2r-es", "src"))
        lock = os.path.join(d, "d2r-es", "Cargo.lock")
        with open(lock, "w", encoding="utf-8") as f:
            f.write('version = 4\n\n[[package]]\nname = "glam"\nversion = "0.33.12"\nsource = "registry+https://github.com/rust-lang/crates.io-index"\n')
        check("bevy hook: clean tree", rg.native_violations(rg.Path(d)), [])
        with open(lock, "a", encoding="utf-8") as f:
            f.write('\n[[package]]\nname = "bevy_render"\nversion = "0.20.1"\nsource = "registry+https://github.com/rust-lang/crates.io-index"\n')
        check("bevy hook: bevy_render in the lockfile", [x["rule"] for x in rg.native_violations(rg.Path(d))], ["bevy-lock"])
        with open(os.path.join(d, "d2r-es", "src", "lib.rs"), "w", encoding="utf-8") as f:
            f.write("use bevy::math::Mat4;\n")
        check("bevy hook: bevy:: path", sorted(x["rule"] for x in rg.native_violations(rg.Path(d))), ["bevy-lock", "bevy-path"])

    # 36. select-stage 1210 (z50b leg f): a gate shot that is not the requested 1920x1080 is a `shot-size` warning
    with tempfile.TemporaryDirectory() as d:
        def png(name, w, h):
            path = os.path.join(d, name)
            with open(path, "wb") as f:
                f.write(rg.PNG_MAGIC + (13).to_bytes(4, "big") + b"IHDR" + w.to_bytes(4, "big") + h.to_bytes(4, "big") + bytes(5))
            return path
        shots = {"frontend.01-select-initial": png("01-select-initial.png", 1680, 945),
                 "rogue.walk1": png("0001-rogue.walk1-ui.png", 1920, 1080)}
        broken = os.path.join(d, "broken.png")
        with open(broken, "wb") as f:
            f.write(b"not a png")
        check("shot size: IHDR read", rg.png_size(rg.Path(shots["rogue.walk1"])), (1920, 1080))
        check("shot size: only the 1680x945 select shot warns",
              [w["text"].split(",")[0] for w in rg.shot_size_warnings(shots)], ["frontend.01-select-initial: 1680x945"])
        check("shot size: unreadable", [w["rule"] for w in rg.shot_size_warnings({"x": broken})], ["shot-size"])
        check("shot size: native set passes", rg.shot_size_warnings({"rogue.walk1": shots["rogue.walk1"]}), [])


# A fake d2-server for leg s. Mode (argv[1]) picks the behaviour; the rest of argv is the real
# command's arguments (serve-tcpip ...), which the fake writes to its output so the tests see what the leg passed.
FAKE_SERVER = r"""
import sys, time
mode = sys.argv[1]
print("fake d2-server " + " ".join(sys.argv[2:]), flush=True)
print("loading tables", flush=True)
if mode == "nonzero":
    print("d2r data build 99999 is not a checked build", file=sys.stderr, flush=True)
    sys.exit(1)
if mode == "hang":
    time.sleep(60)
    sys.exit(0)
if mode == "notexact":
    print("INFO listening on 127.0.0.1:50123 (tcp)", flush=True)
    sys.stdin.read()
    sys.exit(0)
line = {"port4000": "listening on 127.0.0.1:4000", "public": "listening on 0.0.0.0:50124"}.get(mode, "listening on 127.0.0.1:50123")
print(line, flush=True)
if mode == "dies":
    sys.exit(2)
if mode == "ignore-eof":
    sys.stdin.read()
    time.sleep(60)
data = sys.stdin.read()
print("stdin closed after %d bytes: orderly stop" % len(data), flush=True)
sys.exit(3 if mode == "eof3" else 0)
"""


# tcpip-warm-server: a fake `serve-control` (protocol 1) for the leg's warm smoke. Mode (argv[1]) picks the
# behaviour; it answers JSON command lines on stdin with JSON event lines on stdout and logs to stderr.
FAKE_CONTROL = r"""
import json, sys, time
mode = sys.argv[1]
def emit(**ev):
    sys.stdout.write(json.dumps(ev) + "\n"); sys.stdout.flush()
print("fake serve-control " + " ".join(sys.argv[2:]), file=sys.stderr, flush=True)
if mode == "dataerr":
    emit(event="error", id=None, code="data", message="no .build.info"); sys.exit(1)
if mode == "noready":
    time.sleep(60); sys.exit(0)
if mode == "noise":
    emit(event="prepared", id=None, ms=3)
    print("not json at all", flush=True)
protocol = {"proto2": 2, "proto_true": True, "proto_float": 1.0}.get(mode, 1)
emit(event="ready", protocol=protocol, server="00d5ff9d", data="d2r", data_build=91636, load_ms=812, extra=True)
hosting, port = None, 50200
for line in sys.stdin:
    cmd = json.loads(line)
    c, i = cmd.get("cmd"), cmd.get("id")
    if c == "host":
        if mode == "bind":
            emit(event="error", id=i, code="bind", message="address in use"); continue
        port += 1
        emit(event="game", id=i, name=cmd["game"]["name"], difficulty="normal", hardcore=False, classic=False)
        emit(event="listening", id=i, addr=("0.0.0.0" if mode == "public" else "127.0.0.1") + ":%d" % port, more="ignored")
        hosting = i
    elif c == "stop-host":
        if mode == "nostop":
            continue
        emit(event="host-ended", id=hosting, reason="error" if mode == "stoperror" else "stopped"); hosting = None
    elif c == "shutdown":
        break
if hosting:
    emit(event="host-ended", id=hosting, reason="error" if mode == "shuterror" else "stopped")
if mode == "nobye":
    sys.exit(0)
emit(event="bye")
if mode == "hangexit":
    time.sleep(60)
sys.exit(3 if mode == "exit3" else 0)
"""


def control_tests(d, check):
    from pathlib import Path
    fake = d / "fake_control.py"
    fake.write_text(FAKE_CONTROL, encoding="utf-8")

    def run(mode, n, **kw):
        log = d / f"control-{n}.log"
        rec = rg.run_server_control([sys.executable, "-I", str(fake), mode, "serve-control"], log, d, **kw)
        return rec, log.read_text(encoding="utf-8")

    # 47. the warm smoke: ready, host, listening, stop-host, host-ended, host again, shutdown -> host-ended, bye, exit 0
    game = d / "game"
    check("control command (d2r)", rg.control_command(Path("bin/d2-server.exe"), game, "d2r")[1:],
          ["serve-control", "--data-dir", str(game), "--data", "d2r"])
    check("control command (legacy): no --data", rg.control_command(Path("x.exe"), game, "legacy")[1:], ["serve-control", "--data-dir", str(game)])
    rec, log = run("ok", 1)
    check("warm: pass", (rec["failure"], rec["protocol"], rec["server"], rec["bye"], rec["exit_code"], rec["killed"]), (None, 1, "00d5ff9d", True, 0, False))
    check("warm: integer protocol and literal bye", (type(rec["protocol"]) is int, rec["bye"] is True), (True, True))
    check("warm: two games on one process", [(g["id"], g["addr"], g.get("ended")) for g in rec["games"]],
          [("gate-1", "127.0.0.1:50201", "stopped"), ("gate-2", "127.0.0.1:50202", "stopped")])
    check("warm: times recorded", all(isinstance(g["host_to_listening_s"], float) for g in rec["games"]) and rec["games"][0]["stop_to_host_ended_s"] is not None, True)
    check("warm: log has commands, events, stderr and the PASS footer",
          ('"cmd":"shutdown"' in log, 'event {"event": "bye"}' in log, "log fake serve-control" in log, "PASS" in log.splitlines()[-1]), (True, True, True, True))
    # 48. unknown events and fields are ignored; a line that is not JSON fails (stdout carries JSON lines only)
    rec, _ = run("stoperror", 13)
    check("warm: host error on stop fails", "gate-1 ended with 'error'" in rec["failure"], True)
    rec, _ = run("shuterror", 14)
    check("warm: host error on shutdown fails", "gate-2 ended with 'error'" in rec["failure"], True)
    rec, _ = run("noise", 2)
    check("warm: a non-JSON stdout line fails", ("instead of ready" in (rec["failure"] or ""), rec["exit_code"]), (True, 0))
    # 49. failures: protocol, bind error, data error, no ready, no host-ended, no bye, exit codes; the kill only after the grace
    rec, _ = run("proto2", 3)
    check("warm: protocol 2 fails, stopped in order", ("control protocol 2" in rec["failure"], rec["killed"], rec["exit_code"]), (True, False, 0))
    # Both JSON values compare equal to 1 in Python. Reject them before sending the first host command.
    for n, mode, token in ((15, "proto_true", "true"), (16, "proto_float", "1.0")):
        rec, log = run(mode, n)
        check(f"warm: reject protocol {token} before hosting",
              (f'"protocol": {token},' in log, rec["failure"], rec["games"], '"cmd":"host"' in log,
               rec["killed"], rec["exit_code"]),
              (True, "control protocol invalid, the client speaks 1", [], False, False, 0))
    rec, _ = run("bind", 4)
    check("warm: bind error fails with the event", ("error instead of listening of gate-1" in rec["failure"], "address in use" in rec["failure"]), (True, True))
    rec, _ = run("public", 5)
    check("warm: 0.0.0.0 fails", "not the loopback" in rec["failure"], True)
    rec, _ = run("dataerr", 6)
    check("warm: data error before ready", ("error instead of ready" in rec["failure"], rec["exit_code"]), (True, 1))
    rec, _ = run("noready", 7, ready_timeout=1, kill_grace=1)
    check("warm: no ready -> killed after the grace", (rec["failure"], rec["killed"]), ("no ready within 1 s", True))
    rec, _ = run("nostop", 8, step_timeout=1)
    check("warm: no host-ended after stop-host", (rec["failure"], rec["killed"], rec["exit_code"]), ("no host-ended of gate-1 within 1 s", False, 0))
    rec, _ = run("nobye", 9)
    check("warm: no bye fails", ((rec["failure"] or "").startswith("eof instead of bye") or "?eof instead of bye" in (rec["failure"] or ""), rec["bye"]), (True, False))
    rec, _ = run("exit3", 10)
    check("warm: exit 3 after bye fails", rec["failure"], "exit code 3 after bye (want 0)")
    rec, _ = run("hangexit", 11, stop_timeout=1, kill_grace=1)
    check("warm: no exit after bye -> killed", (rec["failure"], rec["killed"]), ("no exit within 1 s after bye", True))
    rec = rg.run_server_control([str(d / "no-such-server.exe")], d / "control-12.log", d)
    check("warm: missing exe fails to start", rec["failure"].startswith("could not start"), True)
    return fake


def server_tests():
    import json
    import io
    from contextlib import redirect_stdout
    import tempfile
    from pathlib import Path

    with tempfile.TemporaryDirectory() as d:
        d = Path(d)
        fake = d / "fake_server.py"
        fake.write_text(FAKE_SERVER, encoding="utf-8")

        def run(mode, n, **kw):
            log = d / f"server-{n}.log"
            rec = rg.run_server([sys.executable, "-I", str(fake), mode, "serve-tcpip"], log, d, **kw)
            return rec, log.read_text(encoding="utf-8")

        # 37. the contract's command line: loopback port 0, --data d2r only for an installation with .build.info
        game = d / "game"
        (game / "Data").mkdir(parents=True)
        check("server kind: classic folder is legacy", rg.server_data_kind(game), "legacy")
        (game / ".build.info").write_text("Branch!STRING:0\n", encoding="utf-8")
        check("server kind: .build.info is d2r", rg.server_data_kind(game), "d2r")
        check("server kind: explicit legacy wins", rg.server_data_kind(game, "legacy"), "legacy")
        cmd = rg.server_command(Path("bin/d2-server.exe"), game, "d2r")
        check("server command (d2r)", cmd[1:], ["serve-tcpip", "-ip", "127.0.0.1:0", "--data-dir", str(game), "--data", "d2r", "--exit-on-input-end"])
        check("server command (legacy): no --data", rg.server_command(Path("x.exe"), game, "legacy")[1:],
              ["serve-tcpip", "-ip", "127.0.0.1:0", "--data-dir", str(game), "--exit-on-input-end"])
        check("server command: never unverified, mod dir or port 4000",
              any(x in " ".join(cmd) for x in ("--d2r-unverified-build", "--mod-dir", ":4000", "0.0.0.0")), False)

        # 38. ready, then stdin closed: orderly stop, exit 0
        rec, log = run("ready", 1)
        check("ready: pass", (rec["failure"], rec["addr"], rec["port"], rec["exit_code"], rec["killed"]), (None, "127.0.0.1", 50123, 0, False))
        check("ready: times recorded", rec["ready_s"] is not None and rec["stop_s"] is not None and rec["stop_s"] < 10, True)
        check("ready: the server saw stdin end (nothing written to it)", "stdin closed after 0 bytes: orderly stop" in log, True)
        check("ready: log has the start, every output line and the PASS footer",
              ("release_gate leg s" in log.splitlines()[0], "loading tables" in log, "PASS" in log.splitlines()[-1], rec["output_lines"]), (True, True, True, 4))
        # 39. no ready line in time: stdin closed, then killed after the grace; fails
        rec, log = run("hang", 2, ready_timeout=1, kill_grace=1)
        check("timeout: fails, killed", (rec["failure"].startswith("no ready line"), rec["killed"], rec["ready_s"]), (True, True, None))
        check("timeout: kill logged", "killed: no exit within 1 s after stdin closed" in log, True)
        # 40. a non-zero exit before the ready line (d2r refuses an unchecked build): fails with the code, stderr kept
        rec, log = run("nonzero", 3)
        check("non-zero exit: fails with code 1", (rec["exit_code"], "exited with code 1 before the ready line" in rec["failure"], rec["killed"]), (1, True, False))
        check("non-zero exit: stderr in the log", "is not a checked build" in log, True)
        # 41. stdin-close exits: non-zero after the stop fails; a server that ignores the end of stdin is killed and fails
        rec, _ = run("eof3", 4)
        check("stdin close, exit 3: fails", (rec["exit_code"], rec["failure"]), (3, "exit code 3 after stdin closed (want 0)"))
        rec, _ = run("ignore-eof", 5, stop_timeout=1)
        check("stdin close ignored: killed, fails", (rec["killed"], "killed" in rec["failure"]), (True, True))
        # 42. the address: port 4000 and a non-loopback bind fail (still stopped orderly); the ready line must be exact
        rec, _ = run("port4000", 6)
        check("port 4000: fails, orderly exit", ("never 4000" in rec["failure"], rec["exit_code"]), (True, 0))
        rec, _ = run("public", 7)
        check("0.0.0.0: fails", "not the loopback" in rec["failure"], True)
        # Only readiness needs a short deadline. Allow the normal shutdown grace after EOF.
        rec, log = run("notexact", 8, ready_timeout=1)
        if rec["killed"]:
            print(log)
        check("prefixed ready line: fake emitted the near match", "INFO listening on 127.0.0.1:50123 (tcp)" in log, True)
        check("prefixed ready line: timed out waiting for readiness", (rec["failure"] or "").startswith("no ready line"), True)
        check("prefixed ready line: not ready (timeout), closed orderly", (rec["ready_s"], rec["killed"], rec["exit_code"]), (None, False, 0))
        rec, _ = run("dies", 9)
        # (it may die before or just after the leg closes stdin: either message, the leg fails with its exit code)
        check("exit 2 right after the ready line: fails", (rec["exit_code"], rec["failure"] is not None), (2, True))
        rec = rg.run_server([str(d / "no-such-server.exe")], d / "server-10.log", d)
        check("missing exe: fails to start", rec["failure"].startswith("could not start"), True)

        # 43. server_leg: the stage is loaded and verified, its exe staged and hashed; the fake runs in its place
        ps = rg.package_server_module()
        rev = "aaa25f6ac8013ab72fbf54b24e69f4d017cd95e2"
        exe = b"MZ fake d2-server for the gate"
        release = {"revision": rev, "built_utc": "2026-12-12T06:53:18+00:00", "revision_text": f"{rev} 2026-12-12T06:53:18+00:00\n".encode(),
                   "exe": exe, "copy": "d2-server-aaa25f6a.exe"}
        files = {f"{ps.LICENCE_DIR}/{n}": n.encode() for n in ("LICENSE.txt", "README.txt", "crates.txt", "crate-licences.txt")}
        sources = {"d2-server": rev, "d2-proto": "89f10498fc9f5355e5cafecaf16fa4c14d2747d0", "casc-reader-rs": "ada365cbdb53d823afef0359b4d26d12a4d2f8d2"}
        stage = d / "d2-server-stage"
        ps.write_stage(stage, release, sources, files, 3)
        seen = []

        control = control_tests(d, check)
        warm_seen = []

        def fake_runner(mode):
            def runner(cmd, log, cwd, **kw):
                seen.append(cmd)
                return rg.run_server([sys.executable, "-I", str(fake), mode, *cmd[1:]], log, cwd, **kw)
            return runner

        def fake_warm(mode):
            def runner(cmd, log, cwd, **kw):
                warm_seen.append(cmd)
                return rg.run_server_control([sys.executable, "-I", str(control), mode, *cmd[1:]], log, cwd, **kw)
            return runner

        rg_server_leg = rg.server_leg

        def server_leg(*args, warm="ok", **kw):
            return rg_server_leg(*args, warm_runner=fake_warm(warm), **kw)

        rec = server_leg(stage, game, "auto", d / "bin", d / "leg-s.log", runner=fake_runner("ready"))
        check("server_leg: pass with the stage's sha256 and revisions",
              (rec["result"], rec["sha256"], rec["revision"], rec["sources"]["d2-proto"], rec["data"], rec["port"], rec["exit_code"]),
              ("pass", rg.hashlib.sha256(exe).hexdigest(), rev, sources["d2-proto"], "d2r", 50123, 0))
        check("server_leg: runs the staged copy with the contract's arguments",
              (seen[-1][0], seen[-1][1:]), (str(d / "bin" / "d2-server.exe"), rg.server_command(Path("x"), game, "d2r")[1:]))
        check("server_leg: then the warm server, the same staged copy",
              (warm_seen[-1][0], warm_seen[-1][1:]), (str(d / "bin" / "d2-server.exe"), rg.control_command(Path("x"), game, "d2r")[1:]))
        check("server_leg: the warm record", (rec["warm"]["bye"], [g["id"] for g in rec["warm"]["games"]], rec["warm"]["log"].endswith("leg-s-warm.log")),
              (True, ["gate-1", "gate-2"], True))
        check("server_leg: summary names the warm hosts", "warm ready" in rg.server_summary(rec) and "gate-2" in rg.server_summary(rec), True)
        rec = server_leg(stage, game, "auto", d / "bin", d / "leg-s.log", runner=fake_runner("ready"), warm="nostop")
        check("server_leg: a failed warm smoke fails the leg", (rec["result"], rec["failure"].startswith("warm server: no host-ended")), ("fail", True))
        check("server_leg: wanted revision", server_leg(stage, game, "auto", d / "bin", d / "leg-s.log", rev[:7], runner=fake_runner("ready"))["result"], "pass")
        rec = server_leg(stage, game, "auto", d / "bin", d / "leg-s.log", "0ed86546", runner=fake_runner("ready"))
        check("server_leg: other revision refused", (rec["result"], "not the requested 0ed86546" in rec["failure"]), ("fail", True))
        rec = server_leg(stage, game, "auto", d / "bin", d / "leg-s.log", runner=fake_runner("nonzero"))
        check("server_leg: server failure fails the leg, sha256 still recorded", (rec["result"], rec["exit_code"], rec["sha256"] is not None), ("fail", 1, True))
        rec = server_leg(d / "no-stage", game, "auto", d / "bin", d / "leg-s.log", runner=fake_runner("ready"))
        check("server_leg: missing stage", (rec["result"], rec["failure"].startswith("server stage:")), ("fail", True))
        rec = server_leg(stage, d / "no-game", "auto", d / "bin", d / "leg-s.log", runner=fake_runner("ready"))
        check("server_leg: missing game folder", (rec["result"], "does not exist" in rec["failure"]), ("fail", True))
        (stage / "d2-server.exe").write_bytes(exe + b"x")
        rec = server_leg(stage, game, "auto", d / "bin", d / "leg-s.log", runner=fake_runner("ready"))
        check("server_leg: changed stage exe refused", (rec["result"], "is not the release build" in rec["failure"]), ("fail", True))
        (stage / "d2-server.exe").write_bytes(exe)
        good = server_leg(stage, game, "auto", d / "bin", d / "leg-s.log", runner=fake_runner("ready"))

        # 44. apply_server: missing leg s is coverage, a failed one a hard `server-smoke`, a passing one changes nothing
        base = lambda: {"result": "pass", "hard_failures": [], "coverage_failures": [], "rule_counts": {}}
        v = rg.apply_server(base(), None)
        check("apply_server: no leg s -> coverage fail", (v["result"], "leg s (d2-server.exe) was not run" in v["coverage_failures"][0]), ("fail", True))
        v = rg.apply_server(base(), {"result": "fail", "failure": "boom"})
        check("apply_server: failed leg s -> server-smoke", (v["result"], v["rule_counts"], v["server"]["failure"]), ("fail", {"server-smoke": 1}, "boom"))
        private = r"C:\synthetic-stage-marker\unavailable\d2-server.exe"
        broken = good | {"result": "fail", "failure": f"server stage: {private} unavailable"}
        v = rg.apply_server(base(), broken)
        out = io.StringIO()
        with redirect_stdout(out):
            rg.summarize(v)
        safe = "leg s FAIL: see private server log"
        check("server summary: private detail stays in the record",
              (private in v["server"]["failure"], rg.server_summary(broken) == safe,
               safe in out.getvalue(), "HARD server-smoke x1" in out.getvalue(),
               "synthetic-stage-marker" in out.getvalue()), (True, True, True, True, False))
        v = rg.apply_server(base(), good)
        check("apply_server: passing leg s", (v["result"], v["server"]["sha256"]), ("pass", good["sha256"]))
        failed = base() | {"result": "fail", "coverage_failures": ["x"]}
        check("apply_server: a failed verdict stays failed", rg.apply_server(failed, good)["result"], "fail")

        # 45. check(): the packager's server requirement
        commit, client = "c" * 40, "d" * 64
        root = d / "gate"
        (root / commit).mkdir(parents=True)

        def write_verdict(**kw):
            v = {"schema": rg.SCHEMA, "commit": commit, "result": "pass", "client_sha256": client, "finished_utc": "t"} | kw
            (root / commit / "verdict.json").write_text(json.dumps(v), encoding="utf-8")

        write_verdict(server=good)
        sha_ok = good["sha256"]
        check("check: server sha256 and revision match", rg.check(commit, client, root, sha_ok, rev)[0], True)
        check("check: without a server sha the old check", rg.check(commit, client, root)[0], True)
        pin = "5888d3e590f5bfd8743484e7f31313996734adec5741506271a5c6368cbe8ba9"
        check("check: legacy verdict lacks compiler evidence", rg.check(commit, client, root, sha_ok, rev, dxcompiler_sha=pin)[0], False)
        write_verdict(server=good, dxcompiler_sha256=pin)
        check("check: exact compiler and server", rg.check(commit, client, root, sha_ok, rev, dxcompiler_sha=pin)[0], True)
        for wrong in ("", pin[:12], "f" * 64):
            check("check: invalid or different compiler pin refused", rg.check(commit, client, root, sha_ok, rev, dxcompiler_sha=wrong)[0], False)
        ok, msg = rg.check(commit, client, root, "e" * 64, rev)
        check("check: other server sha256 refused", (ok, "not the packaged eeeeeeeeeeeeeeee" in msg), (False, True))
        ok, msg = rg.check(commit, client, root, sha_ok, "0ed86546" + "0" * 32)
        check("check: other server revision refused", (ok, "tested d2-server aaa25f6ac801" in msg), (False, True))
        # Change only one warm field in an otherwise passing record with the exact packaged identity.
        for key, value, reason in (("protocol", True, "invalid warm server protocol"),
                                   ("protocol", 1.0, "invalid warm server protocol"),
                                   ("bye", False, "missing warm server bye"),
                                   ("bye", 1, "missing warm server bye")):
            write_verdict(server=good | {"warm": good["warm"] | {key: value}}, dxcompiler_sha256=pin)
            ok, msg = rg.check(commit, client, root, sha_ok, rev, dxcompiler_sha=pin)
            check(f"check: refuse warm {key}={value!r}", (ok, msg), (False, reason))
        write_verdict()
        ok, msg = rg.check(commit, client, root, sha_ok, rev)
        check("check: verdict without leg s refused", (ok, "has no leg s" in msg), (False, True))
        write_verdict(server=good | {"result": "fail", "failure": "exit code 1"})
        ok, msg = rg.check(commit, client, root, sha_ok, rev)
        check("check: failed leg s refused", (ok, "FAILED: exit code 1" in msg), (False, True))

        # 46. `check` and `server` on the command line
        script = os.path.join(os.path.dirname(os.path.abspath(__file__)), "release_gate.py")
        write_verdict(server=good, dxcompiler_sha256=pin)
        for expected, rc in ((pin, 0), ("f" * 64, 1)):
            r = subprocess.run([sys.executable, "-I", script, "check", "--commit", commit, "--out-root", str(root),
                                "--dxcompiler-sha256", expected], capture_output=True, text=True)
            check("check CLI: compiler pin", r.returncode, rc)
        r = subprocess.run([sys.executable, "-I", script, "check", "--commit", commit, "--client-sha256", client, "--out-root", str(root),
                            "--server-sha256", "e" * 64], capture_output=True, text=True)
        check("check CLI: other server exit 1", (r.returncode, "not the packaged" in r.stdout), (1, True))
        r = subprocess.run([sys.executable, "-I", script, "server", "--server-stage", str(d / "no-stage"), "--server-data-dir", str(game),
                            "--out", str(d / "srv")], capture_output=True, text=True)
        check("server CLI: missing stage exit 1 with server.json", (r.returncode, json.loads((d / "srv" / "server.json").read_text())["result"]), (1, "fail"))
        check("server CLI: failed summary and report name omit private paths",
              (r.stdout.splitlines() == [f"release_gate: {safe}", "release_gate: server.json"], r.stderr == ""),
              (True, True))


import subprocess

main()
print(f"{'FAILED ' + str(len(fails)) if fails else 'all passed'}")
sys.exit(1 if fails else 0)
