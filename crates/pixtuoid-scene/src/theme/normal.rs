use crate::sprite::Rgb;

use super::*;

/// The default `normal` theme — the only light-mode palette.
pub static NORMAL: Theme = Theme {
    name: "normal",
    display_name: "Coworking",
    surface: SurfaceColors {
        wall: Rgb::from_u32(0x383846),
        wall_trim: Rgb::from_u32(0x505064),
        carpet_base: Rgb::from_u32(0x966e48),
        carpet_light: Rgb::from_u32(0xb28a60),
        carpet_dark: Rgb::from_u32(0x765232),
        window_frame: Rgb::from_u32(0x181820),
        bg_fallback: Rgb::from_u32(0x1c2028),
    },
    office: OfficeColors {
        room_wall_trim_light: Rgb::from_u32(0x6e7080),
        room_wall_trim_dark: Rgb::from_u32(0x282a36),
        runner_base: Rgb::from_u32(0xa07846),
        runner_stripe: Rgb::from_u32(0x8c6437),
        runner_edge: Rgb::from_u32(0x5a3c23),
        neon_panel_bg: Rgb::from_u32(0x0c0e16),
        building_dark: Rgb::from_u32(0x141620),
        building_light: Rgb::from_u32(0x3c4152),
        city_lit_windows: [
            Rgb::from_u32(0xfcd76e),
            Rgb::from_u32(0xb4dcff),
            Rgb::from_u32(0xffb48c),
        ],
        city_dark_window: Rgb::from_u32(0x1e202c),
        clock_rim: Rgb::from_u32(0xc8c8d2),
        clock_face: Rgb::from_u32(0xf0f0f0),
        clock_hand: Rgb::from_u32(0x141419),
        shadow: Rgb::from_u32(0x1e1912),
    },
    lighting: LightingColors {
        day_sky_a: Rgb::from_u32(0x78a0c8),
        day_sky_b: Rgb::from_u32(0xa0bedc),
        night_sky_a: Rgb::from_u32(0x121a34),
        night_sky_b: Rgb::from_u32(0x1c2446),
        twilight_a: Rgb::from_u32(0xdc8250),
        twilight_b: Rgb::from_u32(0xf0aa6e),
        sun_spill: Rgb::from_u32(0xffe6a0),
        floor_lamp_halo: Rgb::from_u32(0xffd282),
        desk_lamp: Rgb::from_u32(0xffd282),
        night_tint: Rgb::from_u32(0x121626),
        sun_core: Rgb::from_u32(0xfff0aa),
        moon_core: Rgb::from_u32(0xecf2ff),
    },
    furniture: FurnitureColors {
        wood_top: Rgb::from_u32(0x845834),
        wood_trim: Rgb::from_u32(0x4e341c),
        rug_field: Rgb::from_u32(0x8c3c32),
        rug_trim: Rgb::from_u32(0x5a2823),
        rug_accent: Rgb::from_u32(0xbe8250),
        magazine: Rgb::from_u32(0x627ab2),
        magazine_trim: Rgb::from_u32(0x323c5c),
        chair_trim: Rgb::from_u32(0x3c2816),
        coffee_cup: Rgb::from_u32(0xc8beaa),
        coffee_cup_shadow: Rgb::from_u32(0xb4a082),
        tank_water: Rgb::from_u32(0x2e6f86),
        tank_water_line: Rgb::from_u32(0x9adbe8),
        tank_fish: Rgb::from_u32(0xe0862f),
        // Distinct from the lobster's carapace reds, so the two read apart.
        tank_fish_alt: Rgb::from_u32(0xd94f1f),
        tank_plant: Rgb::from_u32(0x3f8f3a),
        paper: Rgb::from_u32(0xe6e2d4),
        paper_shade: Rgb::from_u32(0xc2bdac),
    },
    effects: EffectColors {
        monitor_frame_lit: Rgb::from_u32(0xb4c8c8),
        monitor_idle: Rgb::from_u32(0x487091),
        sleep_z: Rgb::from_u32(0x6e6e8c),
        coffee_steam: Rgb::from_u32(0xbebed2),
        walking_dust: Rgb::from_u32(0x967855),
        requires_action_bubble: Rgb::from_u32(0xffd746),
    },
    tool_glow: ToolGlowColors {
        edit: Rgb::from_u32(0x64a0ff),
        read: Rgb::from_u32(0x50dcf0),
        bash: Rgb::from_u32(0xf0aa50),
        agent: Rgb::from_u32(0xc88cff),
        grep: Rgb::from_u32(0xb4dc78),
        default: Rgb::from_u32(0x8cf0aa),
    },
    ui: UiColors {
        label_running: Rgb::from_u32(0x3cdc3c),
        label_ok: Rgb::from_u32(0x3cdc3c),
        label_requires_action: Rgb::from_u32(0xdcc832),
        label_warn: Rgb::from_u32(0xdcc832),
        label_idle: Rgb::from_u32(0xa0a0a0),
        label_exiting: Rgb::from_u32(0x888888),
        tooltip_bg: Rgb::from_u32(0x14161e),
        tooltip_title: Rgb::from_u32(0xf0f0f0),
        tooltip_text: Rgb::from_u32(0xc8c8d2),
        tooltip_dim: Rgb::from_u32(0x8c8c96),
        neon_brand: Rgb::from_u32(0x50f0ff),
        neon_star: Rgb::from_u32(0xff64c8),
        neon_alert: Rgb::from_u32(0xdcc832),
    },
    appliance: ApplianceColors {
        vending_body: Rgb::from_u32(0x323741),
        vending_panel: Rgb::from_u32(0xb43c3c),
        vending_drinks: [
            Rgb::from_u32(0xdc3232),
            Rgb::from_u32(0x32a032),
            Rgb::from_u32(0x3250c8),
            Rgb::from_u32(0xdcb428),
        ],
        vending_trim: Rgb::from_u32(0xb4aa64),
        vending_dark: Rgb::from_u32(0x282a30),
        printer_body: Rgb::from_u32(0xdcdce1),
        printer_top: Rgb::from_u32(0x3c3c44),
        printer_glass: Rgb::from_u32(0x82b4c8),
        printer_paper: Rgb::from_u32(0xf5f5f0),
        printer_tray: Rgb::from_u32(0xb4b4b9),
        coats: [
            Rgb::from_u32(0xc83c3c),
            Rgb::from_u32(0x5078c8),
            Rgb::from_u32(0xf0f0f0),
        ],
    },
    source: SourceColors {
        claude_code: Rgb::from_u32(0xc86e12), // amber
        codex: Rgb::from_u32(0x1e80c0),       // blue
        reasonix: Rgb::from_u32(0x9c3cc0),    // violet
        antigravity: Rgb::from_u32(0x2e9e4a), // green
        codewhale: Rgb::from_u32(0x14b8b0),   // teal
        opencode: Rgb::from_u32(0xd83a3a),    // red
        copilot: Rgb::from_u32(0xe0609c),     // copilot rose
    },
};
