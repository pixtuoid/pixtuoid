use crate::sprite::Rgb;

use super::*;

/// Gruvbox Dark — retro warm amber on dark brown.
/// Based on <https://github.com/morhetz/gruvbox>
pub(crate) static GRUVBOX: Theme = Theme {
    name: "gruvbox",
    display_name: "Gruvbox",
    surface: SurfaceColors {
        wall: Rgb::from_u32(0x282828),
        wall_trim: Rgb::from_u32(0x504945),
        carpet_base: Rgb::from_u32(0x3c3836),
        carpet_light: Rgb::from_u32(0x504945),
        carpet_dark: Rgb::from_u32(0x32302f),
        window_frame: Rgb::from_u32(0x1d2021),
        bg_fallback: Rgb::from_u32(0x282828),
    },
    office: OfficeColors {
        room_wall_trim_light: Rgb::from_u32(0x665c54),
        room_wall_trim_dark: Rgb::from_u32(0x1d2021),
        runner_base: Rgb::from_u32(0x463c2d),
        runner_stripe: Rgb::from_u32(0x5a4b37),
        runner_edge: Rgb::from_u32(0x322a20),
        neon_panel_bg: Rgb::from_u32(0x1d2021),
        building_dark: Rgb::from_u32(0x1d2021),
        building_light: Rgb::from_u32(0x554e48),
        city_lit_windows: [
            Rgb::from_u32(0xfabd2f),
            Rgb::from_u32(0xfe8019),
            Rgb::from_u32(0xb8bb26),
        ],
        city_dark_window: Rgb::from_u32(0x1d2021),
        clock_rim: Rgb::from_u32(0xa89984),
        clock_face: Rgb::from_u32(0xebdbb2),
        clock_hand: Rgb::from_u32(0x282828),
        shadow: Rgb::from_u32(0x141412),
    },
    lighting: LightingColors {
        day_sky_a: Rgb::from_u32(0x827869),
        day_sky_b: Rgb::from_u32(0x9b8c7d),
        night_sky_a: Rgb::from_u32(0x141414),
        night_sky_b: Rgb::from_u32(0x1d2021),
        twilight_a: Rgb::from_u32(0xfe8019),
        twilight_b: Rgb::from_u32(0xfabd2f),
        sun_spill: Rgb::from_u32(0xfabd2f),
        floor_lamp_halo: Rgb::from_u32(0xfe8019),
        desk_lamp: Rgb::from_u32(0xfebe64),
        night_tint: Rgb::from_u32(0x121210),
        // Moon brightened toward blue: gruvbox's own aqua leans green and would
        // not read as cool.
        sun_core: Rgb::from_u32(0xfabd2f),
        moon_core: Rgb::from_u32(0x6ea0aa),
    },
    furniture: FurnitureColors {
        wood_top: Rgb::from_u32(0x504945),
        wood_trim: Rgb::from_u32(0x3c3836),
        rug_field: Rgb::from_u32(0x462d23),
        rug_trim: Rgb::from_u32(0x321e16),
        rug_accent: Rgb::from_u32(0xfe8019),
        magazine: Rgb::from_u32(0x83a598),
        magazine_trim: Rgb::from_u32(0x42524c),
        chair_trim: Rgb::from_u32(0x2d2a26),
        coffee_cup: Rgb::from_u32(0xa89984),
        coffee_cup_shadow: Rgb::from_u32(0x928374),
        tank_water: Rgb::from_u32(0x2e5a66),
        tank_water_line: Rgb::from_u32(0x83a598),
        tank_fish: Rgb::from_u32(0xfe8019),
        tank_fish_alt: Rgb::from_u32(0xcc241d),
        tank_plant: Rgb::from_u32(0x98971a),
        paper: Rgb::from_u32(0xebdbb2),
        paper_shade: Rgb::from_u32(0xbdae93),
    },
    effects: EffectColors {
        monitor_frame_lit: Rgb::from_u32(0x504945),
        monitor_idle: Rgb::from_u32(0x385460),
        sleep_z: Rgb::from_u32(0x83a598),
        coffee_steam: Rgb::from_u32(0xa89984),
        walking_dust: Rgb::from_u32(0x504945),
        requires_action_bubble: Rgb::from_u32(0xfabd2f),
    },
    tool_glow: ToolGlowColors {
        edit: Rgb::from_u32(0x83a598),
        read: Rgb::from_u32(0x8ec07c),
        bash: Rgb::from_u32(0xfe8019),
        agent: Rgb::from_u32(0xd3869b),
        grep: Rgb::from_u32(0xb8bb26),
        // Yellow, not the gruvbox blue: that one is byte-identical to `edit`, and
        // the remaining spare accents are all green-family.
        default: Rgb::from_u32(0xfabd2f),
    },
    ui: UiColors {
        label_running: Rgb::from_u32(0xb8bb26),
        label_ok: Rgb::from_u32(0xb8bb26),
        label_requires_action: Rgb::from_u32(0xfabd2f),
        label_warn: Rgb::from_u32(0xfabd2f),
        label_idle: Rgb::from_u32(0xa89984),
        label_exiting: Rgb::from_u32(0x9d8e7e),
        tooltip_bg: Rgb::from_u32(0x1d2021),
        tooltip_title: Rgb::from_u32(0xebdbb2),
        tooltip_text: Rgb::from_u32(0xbdae93),
        tooltip_dim: Rgb::from_u32(0xa09182),
        neon_brand: Rgb::from_u32(0xfabd2f),
        neon_star: Rgb::from_u32(0xfe8019),
        neon_alert: Rgb::from_u32(0xfb4934),
    },
    appliance: ApplianceColors {
        vending_body: Rgb::from_u32(0x2d2a26),
        vending_panel: Rgb::from_u32(0xfabd2f),
        vending_drinks: [
            Rgb::from_u32(0xfe8019),
            Rgb::from_u32(0x8ec07c),
            Rgb::from_u32(0xb8bb26),
            Rgb::from_u32(0xd3869b),
        ],
        vending_trim: Rgb::from_u32(0xb48755),
        vending_dark: Rgb::from_u32(0x1d2021),
        printer_body: Rgb::from_u32(0xdcd2c3),
        printer_top: Rgb::from_u32(0x46413c),
        printer_glass: Rgb::from_u32(0x83a598),
        printer_paper: Rgb::from_u32(0xf0ebe1),
        printer_tray: Rgb::from_u32(0x91877d),
        coats: [
            Rgb::from_u32(0xf08c50),
            Rgb::from_u32(0x83a598),
            Rgb::from_u32(0xebc88c),
        ],
    },
    source: SourceColors {
        claude_code: Rgb::from_u32(0xfe8019), // gruvbox bright orange
        codex: Rgb::from_u32(0x83a598),       // gruvbox bright blue
        reasonix: Rgb::from_u32(0xd3869b),    // gruvbox bright purple
        antigravity: Rgb::from_u32(0xb8bb26), // gruvbox bright green
        codewhale: Rgb::from_u32(0x45a0a8),   // deep teal
        opencode: Rgb::from_u32(0xfb4934),    // gruvbox bright red
        copilot: Rgb::from_u32(0xff7ab0),     // copilot rose
    },
};
