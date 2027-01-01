use crate::sprite::Rgb;

use super::*;

/// [Tokyo Night's](https://raw.githubusercontent.com/folke/tokyonight.nvim/main/extras/lua/tokyonight_night.lua)
/// foreground.
const FOREGROUND: Rgb = Rgb::from_u32(0xc0caf5);

/// The `tokyo-night` dark theme.
pub(crate) static TOKYO_NIGHT: Theme = Theme {
    name: "tokyo-night",
    display_name: "Tokyo Night",
    surface: SurfaceColors {
        wall: Rgb::from_u32(0x1a1b26),
        wall_trim: Rgb::from_u32(0x414868),
        carpet_base: Rgb::from_u32(0x24283b),
        carpet_light: Rgb::from_u32(0x303448),
        carpet_dark: Rgb::from_u32(0x1a1c2a),
        window_frame: Rgb::from_u32(0x12121c),
        bg_fallback: Rgb::from_u32(0x1a1b26),
    },
    office: OfficeColors {
        room_wall_trim_light: Rgb::from_u32(0x414868),
        room_wall_trim_dark: Rgb::from_u32(0x161824),
        runner_base: Rgb::from_u32(0x282c3e),
        runner_stripe: Rgb::from_u32(0x34384e),
        runner_edge: Rgb::from_u32(0x1c1e2c),
        neon_panel_bg: Rgb::from_u32(0x12121c),
        building_dark: Rgb::from_u32(0x12121c),
        building_light: Rgb::from_u32(0x373e5a),
        city_lit_windows: [
            Rgb::from_u32(0xb4c8ff),
            Rgb::from_u32(0xe0af68),
            Rgb::from_u32(0x9ece6a),
        ],
        city_dark_window: Rgb::from_u32(0x161824),
        clock_rim: Rgb::from_u32(0xa9b1d6),
        clock_face: FOREGROUND,
        clock_hand: Rgb::from_u32(0x1a1b26),
        shadow: Rgb::from_u32(0x0e0e16),
    },
    lighting: LightingColors {
        day_sky_a: Rgb::from_u32(0x5573b4),
        day_sky_b: Rgb::from_u32(0x6e8cc8),
        night_sky_a: Rgb::from_u32(0x0e1020),
        night_sky_b: Rgb::from_u32(0x161a32),
        twilight_a: Rgb::from_u32(0x7aa2f7),
        twilight_b: Rgb::from_u32(0x7dcfff),
        sun_spill: Rgb::from_u32(0xb4c8ff),
        floor_lamp_halo: Rgb::from_u32(0x7aa2f7),
        desk_lamp: Rgb::from_u32(0xffbe78),
        night_tint: Rgb::from_u32(0x0a0c1a),
        // Amber sun (city_lit_windows[1]'s hue) / blue moon.
        sun_core: Rgb::from_u32(0xe0af68),
        moon_core: Rgb::from_u32(0x7aa2f7),
    },
    furniture: FurnitureColors {
        wood_top: Rgb::from_u32(0x2a3452),
        wood_trim: Rgb::from_u32(0x1c243c),
        rug_field: Rgb::from_u32(0x1e2846),
        rug_trim: Rgb::from_u32(0x141c32),
        rug_accent: Rgb::from_u32(0x7aa2f7),
        magazine: Rgb::from_u32(0x7aa2f7),
        magazine_trim: Rgb::from_u32(0x3c507c),
        chair_trim: Rgb::from_u32(0x1c1e2c),
        coffee_cup: Rgb::from_u32(0x6e738c),
        coffee_cup_shadow: Rgb::from_u32(0x50546c),
        tank_water: Rgb::from_u32(0x2a4a73),
        tank_water_line: Rgb::from_u32(0x7dcfff),
        tank_fish: Rgb::from_u32(0xff9e64),
        tank_fish_alt: Rgb::from_u32(0xf7768e),
        tank_plant: Rgb::from_u32(0x9ece6a),
        paper: Rgb::from_u32(0xd5dced),
        paper_shade: Rgb::from_u32(0xa5adc8),
    },
    effects: EffectColors {
        monitor_frame_lit: Rgb::from_u32(0x414868),
        monitor_idle: Rgb::from_u32(0x385c91),
        sleep_z: Rgb::from_u32(0x7dcfff),
        coffee_steam: Rgb::from_u32(0xbb9af7),
        walking_dust: Rgb::from_u32(0x303448),
        requires_action_mark: Rgb::from_u32(0xe0af68),
    },
    tool_glow: ToolGlowColors {
        edit: Rgb::from_u32(0x7aa2f7),
        read: Rgb::from_u32(0x7dcfff),
        shell: Rgb::from_u32(0xe0af68),
        task: Rgb::from_u32(0xbb9af7),
        search: Rgb::from_u32(0x9ece6a),
        // The palette's spare `green1`: its cyan is `read`.
        default: Rgb::from_u32(0x73daca),
    },
    ui: UiColors {
        label_running: Rgb::from_u32(0x9ece6a),
        label_ok: Rgb::from_u32(0x9ece6a),
        label_requires_action: Rgb::from_u32(0xe0af68),
        label_warn: Rgb::from_u32(0xe0af68),
        label_idle: Rgb::from_u32(0x969ec8),
        label_exiting: Rgb::from_u32(0x7c83ac),
        tooltip_bg: Rgb::from_u32(0x12121c),
        tooltip_title: FOREGROUND,
        tooltip_text: Rgb::from_u32(0xa9b1d6),
        tooltip_dim: Rgb::from_u32(0x7d85a9),
        neon_brand: Rgb::from_u32(0x7aa2f7),
        neon_star: Rgb::from_u32(0xf7768e),
        neon_alert: Rgb::from_u32(0xe0af68),
    },
    appliance: ApplianceColors {
        vending_body: Rgb::from_u32(0x24283b),
        vending_panel: Rgb::from_u32(0x7aa2f7),
        vending_drinks: [
            Rgb::from_u32(0x7aa2f7),
            Rgb::from_u32(0x7dcfff),
            Rgb::from_u32(0x9ece6a),
            Rgb::from_u32(0xe0af68),
        ],
        vending_trim: Rgb::from_u32(0x7f7350),
        vending_dark: Rgb::from_u32(0x12121c),
        printer_body: FOREGROUND,
        printer_top: Rgb::from_u32(0x24283b),
        printer_glass: Rgb::from_u32(0x7dcfff),
        printer_paper: Rgb::from_u32(0xf5f5f0),
        printer_tray: Rgb::from_u32(0x6e7896),
        coats: [
            Rgb::from_u32(0x7aa2f7),
            Rgb::from_u32(0xf7768e),
            Rgb::from_u32(0xdcdce1),
        ],
    },
    source: SourceColors {
        claude_code: Rgb::from_u32(0xe0af68), // tokyo-night yellow
        codex: Rgb::from_u32(0x7dcfff),       // tokyo-night cyan
        reasonix: Rgb::from_u32(0xbb9af7),    // tokyo-night magenta
        antigravity: Rgb::from_u32(0x9ece6a), // tokyo-night green
        codewhale: Rgb::from_u32(0x2ac0b0),   // deep teal
        opencode: Rgb::from_u32(0xf7768e),    // tokyo-night red
        copilot: Rgb::from_u32(0xd05cc8), // copilot rose-magenta (tokyo-night's opencode is pink-red)
    },
};
