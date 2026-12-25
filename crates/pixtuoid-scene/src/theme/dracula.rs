use crate::sprite::Rgb;

use super::*;

/// The `dracula` dark theme.
pub(crate) static DRACULA: Theme = Theme {
    name: "dracula",
    display_name: "Dracula",
    surface: SurfaceColors {
        wall: Rgb::from_u32(0x282a36),
        wall_trim: Rgb::from_u32(0x44475a),
        carpet_base: Rgb::from_u32(0x342d3e),
        carpet_light: Rgb::from_u32(0x41374e),
        carpet_dark: Rgb::from_u32(0x262230),
        window_frame: Rgb::from_u32(0x1e1f28),
        bg_fallback: Rgb::from_u32(0x282a36),
    },
    office: OfficeColors {
        room_wall_trim_light: Rgb::from_u32(0x44475a),
        room_wall_trim_dark: Rgb::from_u32(0x1e1f28),
        runner_base: Rgb::from_u32(0x3c2d4b),
        runner_stripe: Rgb::from_u32(0x4b375f),
        runner_edge: Rgb::from_u32(0x281e34),
        neon_panel_bg: Rgb::from_u32(0x1e1f28),
        building_dark: Rgb::from_u32(0x191a23),
        building_light: Rgb::from_u32(0x46485f),
        city_lit_windows: [
            Rgb::from_u32(0xffb86c),
            Rgb::from_u32(0x50fa7b),
            Rgb::from_u32(0xbd93f9),
        ],
        city_dark_window: Rgb::from_u32(0x1e1f28),
        clock_rim: Rgb::from_u32(0xbd93f9),
        clock_face: Rgb::from_u32(0xf8f8f2),
        clock_hand: Rgb::from_u32(0x282a36),
        shadow: Rgb::from_u32(0x14141c),
    },
    lighting: LightingColors {
        day_sky_a: Rgb::from_u32(0x826eaa),
        day_sky_b: Rgb::from_u32(0xa087c3),
        night_sky_a: Rgb::from_u32(0x1e142d),
        night_sky_b: Rgb::from_u32(0x2d1e41),
        twilight_a: Rgb::from_u32(0xbd93f9),
        twilight_b: Rgb::from_u32(0xff79c6),
        sun_spill: Rgb::from_u32(0xffb86c),
        floor_lamp_halo: Rgb::from_u32(0xff79c6),
        desk_lamp: Rgb::from_u32(0xffca8c),
        night_tint: Rgb::from_u32(0x190f23),
        sun_core: Rgb::from_u32(0xffb86c),
        moon_core: Rgb::from_u32(0xbd93f9),
    },
    furniture: FurnitureColors {
        wood_top: Rgb::from_u32(0x483a55),
        wood_trim: Rgb::from_u32(0x30263c),
        rug_field: Rgb::from_u32(0x462341),
        rug_trim: Rgb::from_u32(0x30162d),
        rug_accent: Rgb::from_u32(0xff79c6),
        magazine: Rgb::from_u32(0x8be9fd),
        magazine_trim: Rgb::from_u32(0x46747e),
        chair_trim: Rgb::from_u32(0x262732),
        coffee_cup: Rgb::from_u32(0x828091),
        coffee_cup_shadow: Rgb::from_u32(0x646273),
        tank_water: Rgb::from_u32(0x2b4a6f),
        tank_water_line: Rgb::from_u32(0x8be9fd),
        tank_fish: Rgb::from_u32(0xffb86c),
        tank_fish_alt: Rgb::from_u32(0xff5555),
        tank_plant: Rgb::from_u32(0x50fa7a),
        paper: Rgb::from_u32(0xf0ecf4),
        paper_shade: Rgb::from_u32(0xc0bad0),
    },
    effects: EffectColors {
        monitor_frame_lit: Rgb::from_u32(0x6272a4),
        monitor_idle: Rgb::from_u32(0x48588c),
        sleep_z: Rgb::from_u32(0x8be9fd),
        coffee_steam: Rgb::from_u32(0xbd93f9),
        walking_dust: Rgb::from_u32(0x444050),
        requires_action_bubble: Rgb::from_u32(0xf1fa8c),
    },
    tool_glow: ToolGlowColors {
        edit: Rgb::from_u32(0x8be9fd),
        read: Rgb::from_u32(0xff79c6),
        bash: Rgb::from_u32(0xffb86c),
        agent: Rgb::from_u32(0xbd93f9),
        grep: Rgb::from_u32(0x50fa7b),
        // The palette's one unclaimed accent: it must not collide with `edit`,
        // or `ToolKind::Other` and a turn between items glow like an edit.
        default: Rgb::from_u32(0xf1fa8c),
    },
    ui: UiColors {
        label_running: Rgb::from_u32(0x50fa7b),
        label_ok: Rgb::from_u32(0x50fa7b),
        label_requires_action: Rgb::from_u32(0xf1fa8c),
        label_warn: Rgb::from_u32(0xf1fa8c),
        label_idle: Rgb::from_u32(0x96a2cc),
        label_exiting: Rgb::from_u32(0x8792b6),
        tooltip_bg: Rgb::from_u32(0x1e1f28),
        tooltip_title: Rgb::from_u32(0xf8f8f2),
        tooltip_text: Rgb::from_u32(0xbdbbcd),
        tooltip_dim: Rgb::from_u32(0x8495c9),
        neon_brand: Rgb::from_u32(0xbd93f9),
        neon_star: Rgb::from_u32(0xff79c6),
        neon_alert: Rgb::from_u32(0xf1fa8c),
    },
    appliance: ApplianceColors {
        vending_body: Rgb::from_u32(0x2d2f3e),
        vending_panel: Rgb::from_u32(0xbd93f9),
        vending_drinks: [
            Rgb::from_u32(0x8be9fd),
            Rgb::from_u32(0xff79c6),
            Rgb::from_u32(0xffb86c),
            Rgb::from_u32(0x50fa7b),
        ],
        vending_trim: Rgb::from_u32(0xc89650),
        vending_dark: Rgb::from_u32(0x191a23),
        printer_body: Rgb::from_u32(0xe6e4f0),
        printer_top: Rgb::from_u32(0x414355),
        printer_glass: Rgb::from_u32(0x6272a4),
        printer_paper: Rgb::from_u32(0xf0eef8),
        printer_tray: Rgb::from_u32(0x8c8aa0),
        coats: [
            Rgb::from_u32(0xff79c6),
            Rgb::from_u32(0x8be9fd),
            Rgb::from_u32(0xf8f8f2),
        ],
    },
    source: SourceColors {
        claude_code: Rgb::from_u32(0xffb86c), // dracula orange
        codex: Rgb::from_u32(0x8be9fd),       // dracula cyan
        reasonix: Rgb::from_u32(0xbd93f9),    // dracula purple
        antigravity: Rgb::from_u32(0x50fa7b), // dracula green
        codewhale: Rgb::from_u32(0x33b8a8),   // deep teal
        opencode: Rgb::from_u32(0xff5555),    // dracula red
        copilot: Rgb::from_u32(0xe0609c),     // copilot rose
    },
};
