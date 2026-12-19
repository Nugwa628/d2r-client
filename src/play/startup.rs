//! crates/client-split: `open_assets` (moved from play.rs unchanged): the game files and the prewarm threads
//! before a window opens. play.rs re-exports it as `crate::play::open_assets`.

/// The active game files: opened from `D2R_GAME_FILES`, else from the app cache (idempotent).
pub fn open_game_files() -> Result<&'static d2r_assets::gamefiles::GameFiles, d2r_assets::Error> {
    use d2r_assets::gamefiles;
    match gamefiles::init_from_env()? {
        Some(files) => Ok(files),
        None => gamefiles::init(&d2r_assets::app_paths::cache_root()),
    }
}

pub fn open_assets() -> Result<(), Box<dyn std::error::Error>> {
    use d2r_assets::gamefiles;
    open_game_files()?;
    // Bind before starting prewarm. Realm startup reuses this cached profile.
    // The engine queries the live session on each frame, including after disconnect.
    #[cfg(feature = "world")]
    if crate::ruleset::d2r() {
        crate::ruleset::bind_installed_profile()?;
        d2r_render::map_particles::castapi::monfx::warlock_demon::register_native(
            crate::world_feed::warlock_enabled,
        );
        d2r_render::map_particles::castapi::register_warlock_flights(
            crate::world_feed::warlock_enabled,
        );
    }
    // Pre-open CASC storage and warm lazy gameplay/wire/UI tables off the main thread so
    // storage open and table parses overlap D2GS handshake, item sounds, and Gfx::new
    // instead of stalling [main] on the first frame, hover, cast, or hit
    // (`D2R_CASC_PREOPEN=0`: open lazily; `D2R_TABLE_PREWARM=0`: parse tables lazily).
    if std::env::var("D2R_CASC_PREOPEN").map_or(true, |v| v.trim() != "0") {
        if let Some(files) = gamefiles::active() {
            let _ = crate::worker_stack::builder("casc-preopen")
                .spawn(move || {
                    let _ = files.open_storage();
                    prewarm_tables();
                });
        }
    } else if table_prewarm_on() && gamefiles::active().is_some() {
        let _ = crate::worker_stack::builder("table-prewarm").spawn(prewarm_tables);
    }
    #[cfg(d2r_world_host)]
    d2r_render::prepared::packaging::direct::DirectSession::prewarm_shared();
    crate::presentation::prewarm_ui_instance();
    Ok(())
}

/// Background pre-warm of `OnceLock` gameplay/wire/UI tables during join (`D2R_TABLE_PREWARM=0`: off).
pub fn table_prewarm_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_TABLE_PREWARM").map_or(true, |v| v.trim() != "0"))
}

/// Touches all immutable `OnceLock` gameplay, wire, sound, tooltip, item, skill, loot, and
/// teleport tables so they parse ahead of first frame/hover/cast/hit.
///
/// Idempotent and safe when called before CASC/game files are mounted (returns immediately
/// without poisoning any `OnceLock`).
pub fn prewarm_tables() {
    if !table_prewarm_on() {
        return;
    }
    let Some(files) = d2r_assets::gamefiles::active() else {
        return;
    };
    // Kick off the HD hand cursor art decode thread early.
    crate::ui::cursor::prewarm();
    // Engine teleport level-rules table (`levels.txt`).
    let _ = d2r_game::teleport_rules::prewarm(|| {
        files
            .read("data/global/excel/levels.txt")
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok())
    });
    // Wire-decoder and state tables.
    let _ = crate::wire::strings::ClassicStrings::installed();
    let _ = crate::wire::state_cues::StateRows::installed();
    let _ = crate::wire::state_cues::confirmed_auras::installed();
    let _ = crate::wire::state_overlays::OverlayRows::installed();
    let _ = crate::wire::state_overlays::NoOverlayMonsters::installed();
    let _ = crate::wire::unit_overlay_visual::aura_turn::installed();
    let _ = crate::wire::hire_list::HireTables::installed();
    let _ = crate::wire::item_use::BookRows::installed();
    let _ = crate::wire::npc_services::NpcClasses::installed();
    let _ = crate::wire::transmogrify::TransmogCodes::installed();
    // Gameplay, skill, combat, sound, item, tooltip, and UI tables.
    let _ = crate::casts::active_skill_costs();
    let _ = crate::server_delay::installed(|rel| files.read(rel).map_err(|e| e.to_string()));
    let _ = crate::cast_sounds::AnimData::installed();
    let _ = crate::cast_sounds::HitClasses::installed();
    let _ = crate::cast_sounds::CastSounds::installed();
    let _ = crate::play::cast_missile_sounds::CastMissileTables::installed();
    let _ = crate::play::impact_sounds::SoundNames::installed();
    let _ = crate::play::impact_sounds::MonSounds::installed();
    let _ = crate::play::monster_sounds::MonsterSoundTables::installed();
    let _ = crate::hero_speech::vo_strings();
    crate::hireling_feed::prewarm();
    crate::item_requirements::prewarm();
    let _ = crate::live_items::loose_filler_stats("");
    #[cfg(d2r_world_host)]
    crate::loot::facts::prewarm();
    crate::merchant_trade::prewarm();
    crate::monster_skill_modes::prewarm();
    let _ = crate::npc_menu_view::talk::quest_caption(0);
    let _ = crate::npc_menu_view::talk::installed();
    crate::presentation::panels::prewarm();
    let _ = crate::set_membership::installed();
    let _ = crate::skill_ui_bonus::Facts::installed();
    crate::portal_pick::prewarm();
    crate::ui::pets::prewarm();
    crate::ui::skill_use::prewarm();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prewarm_tables_is_idempotent_and_safe_without_mounted_data() {
        // Must never panic or block whether game files are mounted or absent.
        prewarm_tables();
        prewarm_tables();
    }
}
