use crate::sprite::Rgb;

use super::*;

// The colours of Mocha in
// https://github.com/catppuccin/palette/blob/main/palette.json that several roles
// share, by its names.
const PINK: Rgb = Rgb::from_u32(0xf5c2e7);
const MAUVE: Rgb = Rgb::from_u32(0xcba6f7);
const RED: Rgb = Rgb::from_u32(0xf38ba8);
const PEACH: Rgb = Rgb::from_u32(0xfab387);
const YELLOW: Rgb = Rgb::from_u32(0xf9e2af);
const GREEN: Rgb = Rgb::from_u32(0xa6e3a1);
const TEAL: Rgb = Rgb::from_u32(0x94e2d5);
const SKY: Rgb = Rgb::from_u32(0x89dceb);
const SAPPHIRE: Rgb = Rgb::from_u32(0x74c7ec);
const BLUE: Rgb = Rgb::from_u32(0x89b4fa);
const LAVENDER: Rgb = Rgb::from_u32(0xb4befe);
const TEXT: Rgb = Rgb::from_u32(0xcdd6f4);
const SURFACE1: Rgb = Rgb::from_u32(0x45475a);
const SURFACE0: Rgb = Rgb::from_u32(0x313244);
const BASE: Rgb = Rgb::from_u32(0x1e1e2e);
const MANTLE: Rgb = Rgb::from_u32(0x181825);
const CRUST: Rgb = Rgb::from_u32(0x11111b);

/// Catppuccin Mocha — warm pastels on dark chocolate.
pub(crate) static CATPPUCCIN: Theme = Theme {
    name: "catppuccin",
    display_name: "Catppuccin",
    surface: SurfaceColors {
        wall: BASE,
        wall_trim: SURFACE1,
        carpet_base: SURFACE0,
        carpet_light: Rgb::from_u32(0x3b3c50),
        carpet_dark: Rgb::from_u32(0x272737),
        window_frame: MANTLE,
        bg_fallback: BASE,
    },
    office: OfficeColors {
        room_wall_trim_light: SURFACE1,
        room_wall_trim_dark: MANTLE,
        runner_base: Rgb::from_u32(0x373241),
        runner_stripe: Rgb::from_u32(0x413a4e),
        runner_edge: Rgb::from_u32(0x272432),
        neon_panel_bg: MANTLE,
        building_dark: Rgb::from_u32(0x141420),
        building_light: Rgb::from_u32(0x46485f),
        city_lit_windows: [YELLOW, PINK, TEAL],
        city_dark_window: MANTLE,
        clock_rim: LAVENDER,
        clock_face: TEXT,
        clock_hand: BASE,
        shadow: CRUST,
    },
    lighting: LightingColors {
        day_sky_a: Rgb::from_u32(0x6e7396),
        day_sky_b: Rgb::from_u32(0x878caf),
        night_sky_a: CRUST,
        night_sky_b: MANTLE,
        twilight_a: PEACH,
        twilight_b: PINK,
        sun_spill: YELLOW,
        floor_lamp_halo: YELLOW,
        desk_lamp: YELLOW,
        night_tint: CRUST,
        sun_core: PEACH,
        moon_core: LAVENDER,
    },
    furniture: FurnitureColors {
        wood_top: SURFACE1,
        wood_trim: SURFACE0,
        rug_field: Rgb::from_u32(0x3c2d41),
        rug_trim: Rgb::from_u32(0x2a2030),
        rug_accent: MAUVE,
        magazine: BLUE,
        magazine_trim: Rgb::from_u32(0x445a7d),
        chair_trim: Rgb::from_u32(0x272737),
        coffee_cup: Rgb::from_u32(0x7f849c),
        coffee_cup_shadow: Rgb::from_u32(0x6c7086),
        tank_water: Rgb::from_u32(0x45647e),
        tank_water_line: SKY,
        tank_fish: PEACH,
        tank_fish_alt: RED,
        tank_plant: GREEN,
        paper: Rgb::from_u32(0xf2e9de),
        paper_shade: Rgb::from_u32(0xc4baa8),
    },
    effects: EffectColors {
        monitor_frame_lit: SURFACE1,
        monitor_idle: Rgb::from_u32(0x566896),
        sleep_z: SKY,
        coffee_steam: MAUVE,
        walking_dust: Rgb::from_u32(0x3b3c50),
        requires_action_mark: YELLOW,
    },
    tool_glow: ToolGlowColors {
        edit: BLUE,
        read: SAPPHIRE,
        shell: PEACH,
        task: MAUVE,
        search: GREEN,
        default: TEAL,
    },
    ui: UiColors {
        label_running: GREEN,
        label_ok: GREEN,
        label_requires_action: YELLOW,
        label_warn: YELLOW,
        label_idle: Rgb::from_u32(0x9399b2),
        label_exiting: Rgb::from_u32(0x82879f),
        tooltip_bg: MANTLE,
        tooltip_title: TEXT,
        tooltip_text: Rgb::from_u32(0xa6adc8),
        tooltip_dim: Rgb::from_u32(0x8a8ea5),
        neon_brand: BLUE,
        neon_star: PINK,
        neon_alert: YELLOW,
    },
    appliance: ApplianceColors {
        vending_body: Rgb::from_u32(0x37384a),
        vending_panel: BLUE,
        vending_drinks: [PEACH, SAPPHIRE, GREEN, MAUVE],
        vending_trim: Rgb::from_u32(0xd2b4a0),
        vending_dark: MANTLE,
        printer_body: TEXT,
        printer_top: SURFACE1,
        printer_glass: TEAL,
        printer_paper: Rgb::from_u32(0xf5f0eb),
        printer_tray: Rgb::from_u32(0x898ca5),
        coats: [PEACH, BLUE, MAUVE],
    },
    source: SourceColors {
        claude_code: PEACH,
        codex: SKY,
        reasonix: MAUVE,
        antigravity: GREEN,
        codewhale: Rgb::from_u32(0x33c0ac), // deep teal — pulled off the pale sky codex uses (badge legibility)
        opencode: RED,
        copilot: Rgb::from_u32(0xe0609c),
    },
};
