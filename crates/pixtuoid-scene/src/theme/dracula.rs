use crate::sprite::Rgb;

use super::*;

// The colours of https://draculatheme.com/spec that several roles share, by the
// spec's names.
const BACKGROUND: Rgb = Rgb::from_u32(0x282a36);
const SELECTION: Rgb = Rgb::from_u32(0x44475a);
const FOREGROUND: Rgb = Rgb::from_u32(0xf8f8f2);
const COMMENT: Rgb = Rgb::from_u32(0x6272a4);
const RED: Rgb = Rgb::from_u32(0xff5555);
const ORANGE: Rgb = Rgb::from_u32(0xffb86c);
const YELLOW: Rgb = Rgb::from_u32(0xf1fa8c);
const GREEN: Rgb = Rgb::from_u32(0x50fa7b);
const CYAN: Rgb = Rgb::from_u32(0x8be9fd);
const PURPLE: Rgb = Rgb::from_u32(0xbd93f9);
const PINK: Rgb = Rgb::from_u32(0xff79c6);

/// The `dracula` dark theme.
pub(crate) static DRACULA: Theme = Theme {
    name: "dracula",
    display_name: "Dracula",
    surface: SurfaceColors {
        wall: BACKGROUND,
        wall_trim: SELECTION,
        carpet_base: Rgb::from_u32(0x342d3e),
        carpet_light: Rgb::from_u32(0x41374e),
        carpet_dark: Rgb::from_u32(0x262230),
        window_frame: Rgb::from_u32(0x1e1f28),
        bg_fallback: BACKGROUND,
    },
    office: OfficeColors {
        room_wall_trim_light: SELECTION,
        room_wall_trim_dark: Rgb::from_u32(0x1e1f28),
        runner_base: Rgb::from_u32(0x3c2d4b),
        runner_stripe: Rgb::from_u32(0x4b375f),
        runner_edge: Rgb::from_u32(0x281e34),
        neon_panel_bg: Rgb::from_u32(0x1e1f28),
        building_dark: Rgb::from_u32(0x191a23),
        building_light: Rgb::from_u32(0x46485f),
        city_lit_windows: [ORANGE, GREEN, PURPLE],
        city_dark_window: Rgb::from_u32(0x1e1f28),
        clock_rim: PURPLE,
        clock_face: FOREGROUND,
        clock_hand: BACKGROUND,
        shadow: Rgb::from_u32(0x14141c),
    },
    lighting: LightingColors {
        day_sky_a: Rgb::from_u32(0x826eaa),
        day_sky_b: Rgb::from_u32(0xa087c3),
        night_sky_a: Rgb::from_u32(0x1e142d),
        night_sky_b: Rgb::from_u32(0x2d1e41),
        twilight_a: PURPLE,
        twilight_b: PINK,
        sun_spill: ORANGE,
        floor_lamp_halo: PINK,
        desk_lamp: Rgb::from_u32(0xffca8c),
        night_tint: Rgb::from_u32(0x190f23),
        sun_core: ORANGE,
        moon_core: PURPLE,
    },
    furniture: FurnitureColors {
        wood_top: Rgb::from_u32(0x483a55),
        wood_trim: Rgb::from_u32(0x30263c),
        rug_field: Rgb::from_u32(0x462341),
        rug_trim: Rgb::from_u32(0x30162d),
        rug_accent: PINK,
        magazine: CYAN,
        magazine_trim: Rgb::from_u32(0x46747e),
        chair_trim: Rgb::from_u32(0x262732),
        coffee_cup: Rgb::from_u32(0x828091),
        coffee_cup_shadow: Rgb::from_u32(0x646273),
        tank_water: Rgb::from_u32(0x2b4a6f),
        tank_water_line: CYAN,
        tank_fish: ORANGE,
        tank_fish_alt: RED,
        tank_plant: GREEN,
        paper: Rgb::from_u32(0xf0ecf4),
        paper_shade: Rgb::from_u32(0xc0bad0),
    },
    effects: EffectColors {
        monitor_frame_lit: COMMENT,
        monitor_idle: Rgb::from_u32(0x48588c),
        sleep_z: CYAN,
        coffee_steam: PURPLE,
        walking_dust: Rgb::from_u32(0x444050),
        requires_action_mark: YELLOW,
    },
    tool_glow: ToolGlowColors {
        edit: CYAN,
        read: PINK,
        shell: ORANGE,
        task: PURPLE,
        search: GREEN,
        // The palette's one unclaimed accent: it must not collide with `edit`,
        // or `ToolKind::Other` and a turn between items glow like an edit.
        default: YELLOW,
    },
    ui: UiColors {
        label_running: GREEN,
        label_ok: GREEN,
        label_requires_action: YELLOW,
        label_warn: YELLOW,
        label_idle: Rgb::from_u32(0x96a2cc),
        label_exiting: Rgb::from_u32(0x8792b6),
        tooltip_bg: Rgb::from_u32(0x1e1f28),
        tooltip_title: FOREGROUND,
        tooltip_text: Rgb::from_u32(0xbdbbcd),
        tooltip_dim: Rgb::from_u32(0x8495c9),
        neon_brand: PURPLE,
        neon_star: PINK,
        neon_alert: YELLOW,
    },
    appliance: ApplianceColors {
        vending_body: Rgb::from_u32(0x2d2f3e),
        vending_panel: PURPLE,
        vending_drinks: [CYAN, PINK, ORANGE, GREEN],
        vending_trim: Rgb::from_u32(0xc89650),
        vending_dark: Rgb::from_u32(0x191a23),
        printer_body: Rgb::from_u32(0xe6e4f0),
        printer_top: Rgb::from_u32(0x414355),
        printer_glass: COMMENT,
        printer_paper: Rgb::from_u32(0xf0eef8),
        printer_tray: Rgb::from_u32(0x8c8aa0),
        coats: [PINK, CYAN, FOREGROUND],
    },
    source: SourceColors {
        claude_code: ORANGE,
        codex: CYAN,
        reasonix: PURPLE,
        antigravity: GREEN,
        codewhale: Rgb::from_u32(0x33b8a8), // deep teal
        opencode: RED,
        copilot: Rgb::from_u32(0xe0609c), // copilot rose
    },
};
