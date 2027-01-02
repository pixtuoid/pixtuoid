use crate::sprite::Rgb;

use super::*;

// The colours of
// https://github.com/morhetz/gruvbox/blob/master/colors/gruvbox.vim that several
// roles share, by its names.
const DARK0_HARD: Rgb = Rgb::from_u32(0x1d2021);
const DARK0: Rgb = Rgb::from_u32(0x282828);
const DARK1: Rgb = Rgb::from_u32(0x3c3836);
const DARK2: Rgb = Rgb::from_u32(0x504945);
const LIGHT1: Rgb = Rgb::from_u32(0xebdbb2);
const LIGHT3: Rgb = Rgb::from_u32(0xbdae93);
const LIGHT4: Rgb = Rgb::from_u32(0xa89984);
const BRIGHT_RED: Rgb = Rgb::from_u32(0xfb4934);
const BRIGHT_GREEN: Rgb = Rgb::from_u32(0xb8bb26);
const BRIGHT_YELLOW: Rgb = Rgb::from_u32(0xfabd2f);
const BRIGHT_BLUE: Rgb = Rgb::from_u32(0x83a598);
const BRIGHT_PURPLE: Rgb = Rgb::from_u32(0xd3869b);
const BRIGHT_AQUA: Rgb = Rgb::from_u32(0x8ec07c);
const BRIGHT_ORANGE: Rgb = Rgb::from_u32(0xfe8019);

/// Gruvbox Dark — retro warm amber on dark brown.
pub(crate) static GRUVBOX: Theme = Theme {
    name: "gruvbox",
    display_name: "Gruvbox",
    surface: SurfaceColors {
        wall: DARK0,
        wall_trim: DARK2,
        carpet_base: DARK1,
        carpet_light: DARK2,
        carpet_dark: Rgb::from_u32(0x32302f),
        window_frame: DARK0_HARD,
        bg_fallback: DARK0,
    },
    office: OfficeColors {
        room_wall_trim_light: Rgb::from_u32(0x665c54),
        room_wall_trim_dark: DARK0_HARD,
        runner_base: Rgb::from_u32(0x463c2d),
        runner_stripe: Rgb::from_u32(0x5a4b37),
        runner_edge: Rgb::from_u32(0x322a20),
        neon_panel_bg: DARK0_HARD,
        building_dark: DARK0_HARD,
        building_light: Rgb::from_u32(0x554e48),
        city_lit_windows: [BRIGHT_YELLOW, BRIGHT_ORANGE, BRIGHT_GREEN],
        city_dark_window: DARK0_HARD,
        clock_rim: LIGHT4,
        clock_face: LIGHT1,
        clock_hand: DARK0,
        shadow: Rgb::from_u32(0x141412),
    },
    lighting: LightingColors {
        day_sky_a: Rgb::from_u32(0x827869),
        day_sky_b: Rgb::from_u32(0x9b8c7d),
        night_sky_a: Rgb::from_u32(0x141414),
        night_sky_b: DARK0_HARD,
        twilight_a: BRIGHT_ORANGE,
        twilight_b: BRIGHT_YELLOW,
        sun_spill: BRIGHT_YELLOW,
        floor_lamp_halo: BRIGHT_ORANGE,
        desk_lamp: Rgb::from_u32(0xfebe64),
        night_tint: Rgb::from_u32(0x121210),
        sun_core: BRIGHT_YELLOW,
        // Brightened toward blue: gruvbox's own aqua leans green and would not
        // read as cool.
        moon_core: Rgb::from_u32(0x6ea0aa),
    },
    furniture: FurnitureColors {
        wood_top: DARK2,
        wood_trim: DARK1,
        rug_field: Rgb::from_u32(0x462d23),
        rug_trim: Rgb::from_u32(0x321e16),
        rug_accent: BRIGHT_ORANGE,
        magazine: BRIGHT_BLUE,
        magazine_trim: Rgb::from_u32(0x42524c),
        chair_trim: Rgb::from_u32(0x2d2a26),
        coffee_cup: LIGHT4,
        coffee_cup_shadow: Rgb::from_u32(0x928374),
        tank_water: Rgb::from_u32(0x2e5a66),
        tank_water_line: BRIGHT_BLUE,
        tank_fish: BRIGHT_ORANGE,
        tank_fish_alt: Rgb::from_u32(0xcc241d),
        tank_plant: Rgb::from_u32(0x98971a),
        paper: LIGHT1,
        paper_shade: LIGHT3,
    },
    effects: EffectColors {
        monitor_frame_lit: DARK2,
        monitor_idle: Rgb::from_u32(0x385460),
        sleep_z: BRIGHT_BLUE,
        coffee_steam: LIGHT4,
        walking_dust: DARK2,
        requires_action_mark: BRIGHT_YELLOW,
    },
    tool_glow: ToolGlowColors {
        edit: BRIGHT_BLUE,
        read: BRIGHT_AQUA,
        shell: BRIGHT_ORANGE,
        task: BRIGHT_PURPLE,
        search: BRIGHT_GREEN,
        default: BRIGHT_YELLOW,
    },
    ui: UiColors {
        label_running: BRIGHT_GREEN,
        label_ok: BRIGHT_GREEN,
        label_requires_action: BRIGHT_YELLOW,
        label_warn: BRIGHT_YELLOW,
        label_idle: LIGHT4,
        label_exiting: Rgb::from_u32(0x9d8e7e),
        tooltip_bg: DARK0_HARD,
        tooltip_title: LIGHT1,
        tooltip_text: LIGHT3,
        tooltip_dim: Rgb::from_u32(0xa09182),
        neon_brand: BRIGHT_YELLOW,
        neon_star: BRIGHT_ORANGE,
        neon_alert: BRIGHT_RED,
    },
    appliance: ApplianceColors {
        vending_body: Rgb::from_u32(0x2d2a26),
        vending_panel: BRIGHT_YELLOW,
        vending_drinks: [BRIGHT_ORANGE, BRIGHT_AQUA, BRIGHT_GREEN, BRIGHT_PURPLE],
        vending_trim: Rgb::from_u32(0xb48755),
        vending_dark: DARK0_HARD,
        printer_body: Rgb::from_u32(0xdcd2c3),
        printer_top: Rgb::from_u32(0x46413c),
        printer_glass: BRIGHT_BLUE,
        printer_paper: Rgb::from_u32(0xf0ebe1),
        printer_tray: Rgb::from_u32(0x91877d),
        coats: [
            Rgb::from_u32(0xf08c50),
            BRIGHT_BLUE,
            Rgb::from_u32(0xebc88c),
        ],
    },
    source: SourceColors {
        claude_code: BRIGHT_ORANGE,
        codex: BRIGHT_BLUE,
        reasonix: BRIGHT_PURPLE,
        antigravity: BRIGHT_GREEN,
        codewhale: Rgb::from_u32(0x45a0a8),
        opencode: BRIGHT_RED,
        copilot: Rgb::from_u32(0xff7ab0),
    },
};
