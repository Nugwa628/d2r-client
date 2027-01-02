//! What the connected client does with every option and every Controls command of the viewer's options
//! window (the host profile [`CLIENT`], `d2r_ui::options::Host`). The window keeps every row and its control (the
//! store is shared with the viewer); the row note says when the client applies it at the next start, does not apply it
//! yet, or never uses it. A coverage test checks [`OPTION_IDS`] and [`option`] against the layouts and store.
use d2r_ui::options::{Host, Support};
use Support::{Applies, NextStart, NotApplicable, NotYet};

/// Live same-frame Large Font Mode reload in `d2r-client` (`D2R_LIVE_LARGE_FONT=0` reverts to next-start).
pub fn live_large_font_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_LIVE_LARGE_FONT").map_or(true, |v| v.trim() != "0"))
}

/// Live Auto-Gold Pickup toggle in `d2r-client` (`D2R_AUTO_GOLD_PICKUP=0` disables).
pub fn auto_gold_pickup_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_AUTO_GOLD_PICKUP").map_or(true, |v| v.trim() != "0"))
}

/// The profile the client gives its options window.
pub const CLIENT: Host = Host {
    name: "the client",
    option,
    command,
    // the client's own Controls document and defaults (`skill_keys` module note)
    keys: Some(d2r_ui::options::HostKeys {
        doc: super::skill_keys::DOC,
        defaults: super::skill_keys::client_defaults,
        revision: super::skill_keys::DEFAULTS_REVISION,
        previous: super::skill_keys::previous_defaults,
        hidden: super::skill_keys::hidden_inputs,
    }),
};

/// Every option row id the viewer's options window lists (store ids and the window's `valueOf` rows).
#[cfg_attr(not(test), allow(dead_code))] // Used by the coverage test.
pub const OPTION_IDS: &[&str] = &[
    // Audio page
    "audio.sound", "audio.music", "audio.npc_speech", "audio.advanced_preset",
    // the Advanced sliders, three per category (one per preset)
    "audio.advanced_vo_1", "audio.advanced_vo_2", "audio.advanced_vo_3", "audio.advanced_sfx_1",
    "audio.advanced_sfx_2", "audio.advanced_sfx_3", "audio.advanced_ui_1", "audio.advanced_ui_2",
    "audio.advanced_ui_3", "audio.advanced_items_1", "audio.advanced_items_2", "audio.advanced_items_3",
    "audio.advanced_monsters_1", "audio.advanced_monsters_2", "audio.advanced_monsters_3",
    "audio.advanced_player_skills_1", "audio.advanced_player_skills_2", "audio.advanced_player_skills_3",
    "audio.advanced_ambient_1", "audio.advanced_ambient_2", "audio.advanced_ambient_3", "audio.advanced_combat_1",
    "audio.advanced_combat_2", "audio.advanced_combat_3",
    // Video page
    "video.window_mode", "vram", "video.dlss_sr", "video.dlss_nr", "video.dlss5_stabilization", "video.vsync",
    "video.framerate_cap", "video.graphics_preset", "video.anti_aliasing", "video.ambient_occlusion", "video.perspective",
    "video.character_detail", "video.environment_detail", "video.texture_quality", "video.texture_anisotropy",
    "video.transparency_quality", "video.vfx_quality", "video.vfx_lighting_quality", "video.shadow_quality",
    "video.sharpening", "video.gamma_hd",
    // Display pipeline extensions & Legacy Video Options
    "display.fullscreen_style", "display.resolution_scale", "display.background_framerate_cap",
    "display.legacy_active", "display.legacy_resolution", "display.legacy_widescreen", "display.legacy_emulation",
    "display.legacy_blended_shadows", "display.legacy_lighting_quality", "display.legacy_gamma",
    "display.legacy_contrast",
    // Gameplay page
    "gameplay.automap_size", "gameplay.automap_opacity", "gameplay.automap_fade",
    "gameplay.automap_center_when_cleared", "gameplay.automap_auto_open",
    "gameplay.automap_show_party", "gameplay.automap_show_names", "gameplay.camera_shake",
    "gameplay.attack_miss_indicator", "gameplay.show_clock", "gameplay.large_font", "gameplay.quick_cast",
    "gameplay.skill_bindings", "gameplay.offline_difficulty_scaling", "gameplay.difficulty_scaling_auto", "gameplay.color_blind_mode",
    "gameplay.color_blind_strength", "gameplay.chat_font_size", "gameplay.item_label_display", "gameplay.show_item_level", "gameplay.unfiltered_item_label_display", "gameplay.auto_gold_pickup",
    "gameplay.show_life_orb_text", "gameplay.show_mana_orb_text", "gameplay.continuous_melee_attack",
    "gameplay.perf_log", "gameplay.network_log",
    // Viewer page
    "viewer.hud", "viewer.audio", "viewer.audio_3d", "viewer.audio_compressor", "viewer.audio_steam",
    "viewer.audio_steam_output", "viewer.music", "viewer.monsters", "viewer.monster_mode", "viewer.monster_density",
    "viewer.difficulty", "viewer.loading_screen", "viewer.intro_video", "viewer.bestiary_dlss_nr", "viewer.fly_speed",
    "viewer.fly_fast_multiplier", "viewer.mouse_sensitivity", "viewer.fly_fov",
    // Recording rows (Viewer page)
    "record.encoder", "record.codec", "record.quality", "record.preset", "record.audio", "record.audio_bitrate",
    "record.ffmpeg_args", "record:status", "record:next", "binding:record",
    // Online game settings (character select's cog, `d2r_options::online`)
    "online.wide_item_drop", "online.max_players", "online.level_difference", "online.max_level_difference",
    "online.friends_join", "online.private_game_security", "online.terror_zones", "online.offline_terror_zones",
    "online.tcpip_public", "online.tcpip_port",
];

/// The Video rows the client exports at its start ([`super::boot::early_exports`]) for the engine crates its world
/// host links (d2r-render, d2r-quality, d2r-assets): the same variables the viewer exports.
pub const START_EXPORTS: &[&str] = &[
    "video.anti_aliasing", "video.ambient_occlusion", "video.perspective", "video.character_detail",
    "video.environment_detail", "video.texture_quality", "video.texture_anisotropy", "video.transparency_quality",
    "video.vfx_quality", "video.vfx_lighting_quality", "video.shadow_quality", "video.sharpening", "video.gamma_hd",
];

/// The rows the world host applies while the client runs ([`super::live`]; d2r-render, feature `world`).
pub const WORLD_LIVE: &[&str] = &[
    "video.vfx_lighting_quality", "video.shadow_quality", "video.sharpening", "video.gamma_hd", "video.framerate_cap", "video.perspective", "vram",
    "display.resolution_scale",
    "gameplay.color_blind_mode", "gameplay.color_blind_strength", "gameplay.camera_shake",
];

/// A live row (module [`super::live`]): applies, unless that module or the world host build is off.
fn live_row(world: bool) -> Support {
    if !super::live::enabled() {
        NotYet("live options switched off (D2R_CLIENT_LIVE_OPTIONS=0)")
    } else if world && !cfg!(feature = "world") {
        NotYet("this build has no world host (feature world)")
    } else {
        Applies
    }
}

/// The automap rows and keys ([`super::automap`]): the viewer's automap on the world host's plan.
fn automap_row() -> Support {
    if !super::switch_on(super::automap::ENV) {
        NotYet("switched off (D2R_CLIENT_AUTOMAP=0)")
    } else if !cfg!(feature = "world") {
        NotYet("this build has no world host (feature world)")
    } else {
        Applies
    }
}

/// The recorder rows and the record key ([`super::recorder`]): the viewer's recorder in the world host build.
fn record_row() -> Support {
    if !super::switch_on(super::recorder::ENV) {
        NotYet("switched off (D2R_CLIENT_RECORD=0)")
    } else if !cfg!(feature = "map-record") {
        NotYet("this build has no world host (feature world)")
    } else {
        Applies
    }
}

/// What the client does with option `id`.
pub fn option(id: &str) -> Support {
    match id {
        id if (id.starts_with("audio.") && id != "audio.npc_speech" || id == "viewer.audio" || id == "viewer.audio_compressor")
            && !super::switch_on(super::SOUND_ENV) => NotYet("switched off (D2R_CLIENT_SOUND=0)"),
        "audio.sound" | "audio.music" | "audio.npc_speech" | "audio.advanced_preset" => Applies,
        id if id.starts_with("audio.advanced_") => Applies,
        "viewer.audio" | "viewer.audio_compressor" => Applies,
        id if WORLD_LIVE.contains(&id) || id == "video:vram" => live_row(true),
        "video.vsync" | "video.window_mode" | "display.fullscreen_style" | "display.background_framerate_cap" => live_row(false),
        "display.legacy_active"
        | "display.legacy_resolution"
        | "display.legacy_widescreen"
        | "display.legacy_emulation"
        | "display.legacy_blended_shadows"
        | "display.legacy_lighting_quality"
        | "display.legacy_gamma"
        | "display.legacy_contrast" => live_row(true),
        "video.graphics_preset" => Applies,
        id if START_EXPORTS.contains(&id) => {
            if super::switch_on(super::EXPORTS_ENV) {
                NextStart
            } else {
                NotYet("start exports switched off (D2R_CLIENT_OPTION_EXPORTS=0)")
            }
        }
        "video.dlss_sr" => NotYet("the client world host runs no DLSS Super Resolution pass"),
        "video.dlss_nr" => NotYet("the client world host runs no DLSS NR pass"),
        "video.dlss5_stabilization" => NotYet("needs DLSS NR in the client"),
        "gameplay.automap_size" | "gameplay.automap_opacity" | "gameplay.automap_fade"
        | "gameplay.automap_center_when_cleared" | "gameplay.automap_auto_open"
        | "gameplay.automap_show_party" | "gameplay.automap_show_names" => automap_row(),
        "gameplay.attack_miss_indicator" => NotYet("the miss check exists, its text is not drawn"),
        "gameplay.show_clock" if !super::switch_on(super::OPTIONS_ENV) => NotYet("switched off (D2R_CLIENT_OPTIONS=0)"),
        "gameplay.show_clock" => Applies,
        "gameplay.show_life_orb_text" | "gameplay.show_mana_orb_text" => Applies,
        "gameplay.chat_font_size" => Applies,
        "gameplay.item_label_display" | "gameplay.show_item_level" | "gameplay.unfiltered_item_label_display" => Applies,
        "gameplay.auto_gold_pickup" if auto_gold_pickup_on() => Applies,
        "gameplay.auto_gold_pickup" => NotYet("switched off (D2R_AUTO_GOLD_PICKUP=0)"),
        "gameplay.large_font" if live_large_font_on() => Applies,
        "gameplay.large_font" => NextStart,
        "gameplay.quick_cast" if !super::switch_on(super::quick_cast::ENV) => NotYet("switched off (D2R_CLIENT_QUICK_CAST=0)"),
        "gameplay.quick_cast" => Applies,
        "gameplay.skill_bindings" if !super::switch_on(super::skill_keys::BINDS_ENV) => NotYet("switched off (D2R_CLIENT_SKILL_BINDS=0)"),
        "gameplay.skill_bindings" => Applies,
        "gameplay.offline_difficulty_scaling" | "gameplay.difficulty_scaling_auto" => Applies,
        "gameplay.continuous_melee_attack" => Applies,
        "gameplay.perf_log" | "gameplay.network_log" => Applies,
        "viewer.hud" if !super::switch_on(super::HUD_ENV) => NotYet("switched off (D2R_CLIENT_HUD=0)"),
        "viewer.hud" => Applies,
        "viewer.audio_3d" => NotYet("the client places no sound in 3D"),
        "viewer.audio_steam" | "viewer.audio_steam_output" => NotYet("the client mixer has no Steam Audio"),
        "viewer.music" => NotYet("the client plays no music"),
        "viewer.monsters" | "viewer.monster_mode" | "viewer.monster_density" => NotApplicable("the server spawns the monsters"),
        "viewer.difficulty" => NotApplicable("the server sets the difficulty of a connected game"),
        "viewer.loading_screen" | "viewer.intro_video" if !super::switch_on(super::intro::ENV) => NotYet("switched off (D2R_CLIENT_INTRO=0)"),
        "viewer.intro_video" => Applies,
        "viewer.loading_screen" if !cfg!(feature = "world") => NotYet("this build has no world host (feature world)"),
        "viewer.loading_screen" => Applies,
        "viewer.bestiary_dlss_nr" => NotYet("the client Bestiary render view draws without DLSS NR (cinema)"),
        "viewer.fly_speed" | "viewer.fly_fast_multiplier" | "viewer.mouse_sensitivity" | "viewer.fly_fov" => {
            NotApplicable("the client has no free fly camera")
        }
        id if id.starts_with("record") || id == "binding:record" => record_row(),
        "online.max_players" | "online.level_difference" | "online.max_level_difference" => {
            NotYet("the lobby's Create Game tab keeps its own fields")
        }
        "online.wide_item_drop" | "online.friends_join" | "online.private_game_security" | "online.terror_zones" => {
            NotApplicable("the 1.14d game creation carries no such field")
        }
        "online.offline_terror_zones" => NotApplicable("the server runs the terror zones of a connected game"),
        // the TCP/IP game (realm_ui::tcpip): the multiplayer toggle and the host's bind read them
        "online.tcpip_public" | "online.tcpip_port" => Applies,
        _ => NotYet("no client reader"),
    }
}

/// What the client does with the viewer's Controls command `id` (`d2r_ui::bindings::COMMANDS`).
pub fn command(id: &str) -> Support {
    command_with(id, super::switch_on(super::skill_keys::ENV))
}

/// [`command`] with the key file switch (`D2R_CLIENT_SKILL_KEYS`) given, so a test needs no environment.
pub(super) fn command_with(id: &str, skill_keys_on: bool) -> Support {
    match id {
        "hud" if !super::switch_on(super::HUD_ENV) => NotYet("switched off (D2R_CLIENT_HUD=0)"),
        "hud" => Applies,
        "loot_filter" | "show_items_unfiltered" => Applies,
        // zoom and automap also read their row directly (menu.rs), so they keep working under the switch
        id if id != "zoom" && id != "automap" && super::skill_keys::target_id_of(id).is_some() && !skill_keys_on => {
            NotApplicable("the client binds it through the game key file (D2R_CLIENT_SKILL_KEYS=0)")
        }
        "character" | "inventory" | "quest_log" | "skill_tree" | "skill_pick" | "clear_screen" | "chat" | "run" | "run_lock"
        | "stand_still" | "force_move" | "show_items" => Applies,
        id if id.starts_with("say") => Applies,
        "message_log" if std::env::var_os("D2R_MESSAGE_LOG_TOGGLE").is_some_and(|v| v == "0") => NotYet("switched off (D2R_MESSAGE_LOG_TOGGLE=0)"),
        "message_log" => Applies,
        "fly_forward" | "fly_back" | "fly_left" | "fly_right" => Applies, // Move Up / Down / Left / Right (key file ids 63-66)
        "minimap" if !super::automap::minimap_v_on() => NotYet("switched off (D2R_AUTOMAP_MINIMAP_V=0)"),
        "minimap" => automap_row(),
        "toggle_renderer" => live_row(true),
        "skill_prev" | "skill_next" if !super::switch_on(super::skill_cycle::ENV) => NotYet("switched off (D2R_CLIENT_SKILL_CYCLE=0)"),
        "skill_prev" | "skill_next" => Applies,
        id if (id.starts_with("skill") || id == "weapons") && !skill_keys_on => {
            NotApplicable("the client binds it through the game key file (D2R_CLIENT_SKILL_KEYS=0)")
        }
        id if id.starts_with("skill") || id == "weapons" => Applies,
        "automap" | "automap_layout" => automap_row(),
        "belt_show" | "belt1" | "belt2" | "belt3" | "belt4" => Applies,
        "party" | "hireling" => Applies, // ui: Party / Mercenary Screen (key file ids 2 / 54)
        "avatar" => NotApplicable("the server owns the character"),
        "terror" => NotApplicable("the server owns the terror zones"),
        "record" => record_row(),
        "nr" | "nr_preset" | "nr_preset_prev" | "nr_style" | "nr_style_prev" => NotYet("the client world host runs no DLSS NR pass"),
        "zoom" => live_row(true),
        "zoom_in" | "zoom_out" | "view" => NotYet("the client camera keeps the game framing (no free zoom)"),
        id if id.starts_with("fly") || id == "camera_reset" => NotApplicable("the client has no free fly camera"),
        "spawn_mode" | "spawn_density" => NotApplicable("the server spawns the monsters"),
        "reset" => NotApplicable("a viewer test key"),
        _ => NotYet("no client reader"),
    }
}

/// Display label for `s` in the coverage report.
#[cfg_attr(not(test), allow(dead_code))]
pub fn word(s: Support) -> &'static str {
    match s {
        Applies => "applies",
        NextStart => "applies at the next start",
        NotYet(_) => "not yet",
        NotApplicable(_) => "not applicable",
    }
}

/// The reason of `s` ("" for the applied rows).
#[cfg_attr(not(test), allow(dead_code))]
pub fn reason(s: Support) -> &'static str {
    match s {
        NotYet(r) | NotApplicable(r) => r,
        _ => "",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolution_scale_is_promoted_to_live_world_option() {
        assert!(WORLD_LIVE.contains(&"display.resolution_scale"));
        let expected = if cfg!(feature = "world") && super::super::live::enabled() {
            Support::Applies
        } else {
            live_row(true)
        };
        assert_eq!(option("display.resolution_scale"), expected);
    }

    #[test]
    fn continuous_melee_attack_is_supported() {
        assert!(OPTION_IDS.contains(&"gameplay.continuous_melee_attack"));
        assert_eq!(option("gameplay.continuous_melee_attack"), Support::Applies);
    }

    #[test]
    fn diag_log_options_and_all_store_defs_have_client_verdicts() {
        for id in ["gameplay.perf_log", "gameplay.network_log"] {
            assert!(OPTION_IDS.contains(&id), "{id} missing from OPTION_IDS");
            assert_eq!(option(id), Support::Applies, "{id}");
        }
        for def in d2r_ui::options::store::viewer_defs() {
            assert!(OPTION_IDS.contains(&def.id), "{} missing from OPTION_IDS", def.id);
            assert_ne!(
                option(def.id),
                Support::NotYet("no client reader"),
                "{} falls through to default verdict",
                def.id
            );
        }
    }
}

/// Runs `f` with `u` in HD mode. The Legacy view needs it around each widget that has only an HD layout: at the
/// classic scale such a widget is 3.6 times too large. Bounds and pointer tests of the widget need it too.
pub fn hd_layout<T>(u: &mut d2r_ui::ui::Ui<'_>, f: impl FnOnce(&mut d2r_ui::ui::Ui<'_>) -> T) -> T {
    let mode = u.mode;
    u.set_mode(d2r_ui::assets::UiMode::Hd);
    let out = f(u);
    u.set_mode(mode);
    out
}
