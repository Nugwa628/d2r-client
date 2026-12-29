use std::time::{Duration, Instant};

pub(super) const WARP_WARM_ENTER_SUBTILES: f32 = 45.0;
pub(super) const WARP_WARM_EXIT_SUBTILES: f32 = 65.0;
pub(super) const WAYPOINT_HOVER_DEBOUNCE: Duration = Duration::from_millis(150);
pub(super) const EXIT_TTL: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ProximityCandidate {
    pub dest_level: u16,
    pub distance_subtiles: f32,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct SelectorInput<'a> {
    pub ready: bool,
    pub onscreen_missing: u32,
    pub uploads_pending: u32,
    pub travelling: bool,
    pub memory_pressed: bool,
    pub waypoint_open: bool,
    pub hovered_waypoint_dest: Option<u16>,
    pub proximity: &'a [ProximityCandidate],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HintAction {
    None,
    Speculative(u16),
    ClearSpeculative,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ActiveSource {
    Waypoint(u16),
    Proximity(u16),
}

impl ActiveSource {
    fn dest(self) -> u16 {
        match self {
            Self::Waypoint(dest) | Self::Proximity(dest) => dest,
        }
    }
}

#[derive(Debug, Default)]
pub(super) struct NextMapSelector {
    active: Option<ActiveSource>,
    wp_hover: Option<(u16, Instant)>,
    outside_since: Option<Instant>,
}

impl NextMapSelector {
    pub(super) fn tick(
        &mut self,
        input: &SelectorInput<'_>,
        now: Instant,
        mut is_separate_plan: impl FnMut(u16) -> bool,
    ) -> HintAction {
        if input.memory_pressed {
            self.active = None;
            self.wp_hover = None;
            self.outside_since = None;
            return HintAction::ClearSpeculative;
        }
        let idle_ready = input.ready
            && input.onscreen_missing == 0
            && input.uploads_pending == 0
            && !input.travelling;
        if !idle_ready {
            self.wp_hover = None;
            return HintAction::None;
        }

        let hovered_wp = input
            .waypoint_open
            .then_some(input.hovered_waypoint_dest)
            .flatten()
            .filter(|&dest| is_separate_plan(dest));
        match hovered_wp {
            Some(dest) => {
                let since = match self.wp_hover {
                    Some((prev, started)) if prev == dest => started,
                    _ => {
                        self.wp_hover = Some((dest, now));
                        now
                    }
                };
                if now.saturating_duration_since(since) >= WAYPOINT_HOVER_DEBOUNCE {
                    self.outside_since = None;
                    let prev_dest = self.active.map(ActiveSource::dest);
                    self.active = Some(ActiveSource::Waypoint(dest));
                    return if prev_dest == Some(dest) {
                        HintAction::None
                    } else {
                        HintAction::Speculative(dest)
                    };
                }
            }
            None => self.wp_hover = None,
        }
        if input.waypoint_open {
            if matches!(self.active, Some(ActiveSource::Waypoint(_))) {
                self.outside_since = None;
            }
            return HintAction::None;
        }

        let active_prox_dest = match self.active {
            Some(ActiveSource::Proximity(dest)) => Some(dest),
            _ => None,
        };
        let mut nearest_enter: Option<ProximityCandidate> = None;
        let mut active_dist: Option<f32> = None;
        for &cand in input.proximity {
            if !cand.distance_subtiles.is_finite()
                || cand.distance_subtiles < 0.0
                || !is_separate_plan(cand.dest_level)
            {
                continue;
            }
            if active_prox_dest == Some(cand.dest_level) {
                active_dist = Some(active_dist.map_or(cand.distance_subtiles, |d| d.min(cand.distance_subtiles)));
            }
            if cand.distance_subtiles <= WARP_WARM_ENTER_SUBTILES {
                let better = nearest_enter.is_none_or(|cur| {
                    cand.distance_subtiles < cur.distance_subtiles
                        || (cand.distance_subtiles == cur.distance_subtiles && cand.dest_level < cur.dest_level)
                });
                if better {
                    nearest_enter = Some(cand);
                }
            }
        }

        match self.active {
            Some(ActiveSource::Proximity(active_dest)) => {
                if let Some(d) = active_dist
                    && d <= WARP_WARM_EXIT_SUBTILES
                {
                    self.outside_since = None;
                    if let Some(cand) = nearest_enter
                        && cand.dest_level != active_dest
                        && cand.distance_subtiles < d
                    {
                        self.active = Some(ActiveSource::Proximity(cand.dest_level));
                        return HintAction::Speculative(cand.dest_level);
                    }
                    return HintAction::None;
                }
                if let Some(cand) = nearest_enter {
                    self.outside_since = None;
                    self.active = Some(ActiveSource::Proximity(cand.dest_level));
                    return if cand.dest_level == active_dest {
                        HintAction::None
                    } else {
                        HintAction::Speculative(cand.dest_level)
                    };
                }
                let since = *self.outside_since.get_or_insert(now);
                if now.saturating_duration_since(since) > EXIT_TTL {
                    self.active = None;
                    self.outside_since = None;
                    return HintAction::ClearSpeculative;
                }
                HintAction::None
            }
            Some(ActiveSource::Waypoint(active_dest)) => {
                if let Some(cand) = nearest_enter {
                    self.outside_since = None;
                    self.active = Some(ActiveSource::Proximity(cand.dest_level));
                    return if cand.dest_level == active_dest {
                        HintAction::None
                    } else {
                        HintAction::Speculative(cand.dest_level)
                    };
                }
                let since = *self.outside_since.get_or_insert(now);
                if now.saturating_duration_since(since) > EXIT_TTL {
                    self.active = None;
                    self.outside_since = None;
                    return HintAction::ClearSpeculative;
                }
                HintAction::None
            }
            None => {
                self.outside_since = None;
                if let Some(cand) = nearest_enter {
                    self.active = Some(ActiveSource::Proximity(cand.dest_level));
                    return HintAction::Speculative(cand.dest_level);
                }
                HintAction::None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn idle_input<'a>(wp: Option<u16>, proximity: &'a [ProximityCandidate]) -> SelectorInput<'a> {
        SelectorInput {
            ready: true,
            onscreen_missing: 0,
            uploads_pending: 0,
            travelling: false,
            memory_pressed: false,
            waypoint_open: wp.is_some(),
            hovered_waypoint_dest: wp,
            proximity,
        }
    }

    #[test]
    fn selector_gates_on_idle_ready_and_applies_warp_hysteresis() {
        let mut sel = NextMapSelector::default();
        let t0 = Instant::now();
        let near = [ProximityCandidate { dest_level: 8, distance_subtiles: 40.0 }];
        let same_plan = [ProximityCandidate { dest_level: 2, distance_subtiles: 10.0 }];
        let separate = |dest: u16| dest != 1 && dest != 2;

        // Not ready, missing tiles, pending uploads, or travelling must gate speculative hints.
        for gated in [
            SelectorInput { ready: false, ..idle_input(None, &near) },
            SelectorInput { onscreen_missing: 1, ..idle_input(None, &near) },
            SelectorInput { uploads_pending: 2, ..idle_input(None, &near) },
            SelectorInput { travelling: true, ..idle_input(None, &near) },
        ] {
            assert_eq!(sel.tick(&gated, t0, separate), HintAction::None);
        }

        // Same-plan neighbours are never speculatively prewarmed.
        assert_eq!(sel.tick(&idle_input(None, &same_plan), t0, separate), HintAction::None);

        // Beyond enter radius does not start a speculative hint.
        let outside_enter = [ProximityCandidate { dest_level: 8, distance_subtiles: 46.0 }];
        assert_eq!(sel.tick(&idle_input(None, &outside_enter), t0, separate), HintAction::None);

        // Within enter radius (<= 45) starts speculative hint once, then stays steady.
        assert_eq!(sel.tick(&idle_input(None, &near), t0, separate), HintAction::Speculative(8));
        assert_eq!(sel.tick(&idle_input(None, &near), t0 + Duration::from_millis(50), separate), HintAction::None);

        // Hysteresis keeps the active target between 45 and 65 subtiles indefinitely.
        let band = [ProximityCandidate { dest_level: 8, distance_subtiles: 65.0 }];
        assert_eq!(sel.tick(&idle_input(None, &band), t0 + Duration::from_secs(30), separate), HintAction::None);

        // Beyond 65 subtiles starts the 10 s exit TTL; returning within 65 cancels the TTL.
        let far = [ProximityCandidate { dest_level: 8, distance_subtiles: 66.0 }];
        let t_exit = t0 + Duration::from_secs(40);
        assert_eq!(sel.tick(&idle_input(None, &far), t_exit, separate), HintAction::None);
        assert_eq!(sel.tick(&idle_input(None, &far), t_exit + Duration::from_secs(9), separate), HintAction::None);
        assert_eq!(sel.tick(&idle_input(None, &band), t_exit + Duration::from_secs(9) + Duration::from_millis(500), separate), HintAction::None);

        // Staying beyond 65 subtiles for > 10 s emits ClearSpeculative.
        let t_exit2 = t_exit + Duration::from_secs(12);
        assert_eq!(sel.tick(&idle_input(None, &far), t_exit2, separate), HintAction::None);
        assert_eq!(sel.tick(&idle_input(None, &far), t_exit2 + EXIT_TTL, separate), HintAction::None);
        assert_eq!(
            sel.tick(&idle_input(None, &far), t_exit2 + EXIT_TTL + Duration::from_millis(1), separate),
            HintAction::ClearSpeculative
        );
        assert_eq!(
            sel.tick(&idle_input(None, &far), t_exit2 + EXIT_TTL + Duration::from_secs(2), separate),
            HintAction::None
        );
    }

    #[test]
    fn waypoint_hover_debounces_and_outranks_proximity() {
        let mut sel = NextMapSelector::default();
        let t0 = Instant::now();
        let near = [ProximityCandidate { dest_level: 8, distance_subtiles: 20.0 }];
        let separate = |dest: u16| dest != 1;

        assert_eq!(sel.tick(&idle_input(None, &near), t0, separate), HintAction::Speculative(8));

        // Brief hover (< 150 ms) does not preempt proximity.
        let t1 = t0 + Duration::from_millis(10);
        assert_eq!(sel.tick(&idle_input(Some(40), &near), t1, separate), HintAction::None);
        assert_eq!(sel.tick(&idle_input(Some(40), &near), t1 + Duration::from_millis(149), separate), HintAction::None);

        // Switching to a different destination resets the 150 ms debounce timer.
        let t2 = t1 + Duration::from_millis(149);
        assert_eq!(sel.tick(&idle_input(Some(107), &near), t2, separate), HintAction::None);
        assert_eq!(sel.tick(&idle_input(Some(107), &near), t2 + Duration::from_millis(100), separate), HintAction::None);

        // Once hovered continuously for 150 ms, waypoint outranks proximity.
        assert_eq!(
            sel.tick(&idle_input(Some(107), &near), t2 + WAYPOINT_HOVER_DEBOUNCE, separate),
            HintAction::Speculative(107)
        );
        assert_eq!(
            sel.tick(&idle_input(Some(107), &near), t2 + Duration::from_millis(300), separate),
            HintAction::None
        );

        // Hovering a same-plan destination is ignored and does not trigger a hint.
        assert_eq!(
            sel.tick(&idle_input(Some(1), &[]), t2 + Duration::from_millis(400), separate),
            HintAction::None
        );
    }

    #[test]
    fn memory_pressure_clears_speculative_hint() {
        let mut sel = NextMapSelector::default();
        let t0 = Instant::now();
        let near = [ProximityCandidate { dest_level: 8, distance_subtiles: 25.0 }];
        let separate = |dest: u16| dest != 1;

        assert_eq!(sel.tick(&idle_input(None, &near), t0, separate), HintAction::Speculative(8));

        let pressed = SelectorInput { memory_pressed: true, ..idle_input(Some(107), &near) };
        assert_eq!(sel.tick(&pressed, t0 + Duration::from_millis(200), separate), HintAction::ClearSpeculative);

        // Once memory pressure lifts, eligible candidates can warm again.
        assert_eq!(
            sel.tick(&idle_input(None, &near), t0 + Duration::from_millis(250), separate),
            HintAction::Speculative(8)
        );
    }

    #[test]
    fn waypoint_panel_open_suppresses_proximity_preemption_between_rows() {
        let mut sel = NextMapSelector::default();
        let t0 = Instant::now();
        let near = [ProximityCandidate { dest_level: 8, distance_subtiles: 15.0 }];
        let separate = |dest: u16| dest != 1;
        let wp_input = |wp: Option<u16>| SelectorInput { waypoint_open: true, ..idle_input(wp, &near) };

        assert_eq!(sel.tick(&wp_input(Some(107)), t0, separate), HintAction::None);
        assert_eq!(
            sel.tick(&wp_input(Some(107)), t0 + WAYPOINT_HOVER_DEBOUNCE, separate),
            HintAction::Speculative(107)
        );

        let t_gap = t0 + Duration::from_millis(200);
        assert_eq!(sel.tick(&wp_input(None), t_gap, separate), HintAction::None);
        assert_eq!(sel.tick(&wp_input(None), t_gap + EXIT_TTL + Duration::from_secs(1), separate), HintAction::None);

        let t_next = t_gap + EXIT_TTL + Duration::from_secs(2);
        assert_eq!(sel.tick(&wp_input(Some(40)), t_next, separate), HintAction::None);
        assert_eq!(
            sel.tick(&wp_input(Some(40)), t_next + Duration::from_millis(149), separate),
            HintAction::None
        );
        assert_eq!(
            sel.tick(&wp_input(Some(40)), t_next + WAYPOINT_HOVER_DEBOUNCE, separate),
            HintAction::Speculative(40)
        );

        let t_close = t_next + Duration::from_millis(300);
        assert_eq!(sel.tick(&idle_input(None, &near), t_close, separate), HintAction::Speculative(8));
    }
}
