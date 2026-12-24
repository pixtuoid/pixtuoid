use crate::sprite::Rgb;

use super::*;

/// Catppuccin Mocha — warm pastels on dark chocolate.
/// Based on <https://github.com/catppuccin/catppuccin>
pub(crate) static CATPPUCCIN: Theme = Theme {
    name: "catppuccin",
    display_name: "Catppuccin",
    surface: SurfaceColors {
        wall: Rgb::from_u32(0x1e1e2e),
        wall_trim: Rgb::from_u32(0x45475a),
        carpet_base: Rgb::from_u32(0x313244),
        carpet_light: Rgb::from_u32(0x3b3c50),
        carpet_dark: Rgb::from_u32(0x272737),
        window_frame: Rgb::from_u32(0x181825),
        bg_fallback: Rgb::from_u32(0x1e1e2e),
    },
    office: OfficeColors {
        room_wall_trim_light: Rgb::from_u32(0x45475a),
        room_wall_trim_dark: Rgb::from_u32(0x181825),
        runner_base: Rgb::from_u32(0x373241),
        runner_stripe: Rgb::from_u32(0x413a4e),
        runner_edge: Rgb::from_u32(0x272432),
        neon_panel_bg: Rgb::from_u32(0x181825),
        building_dark: Rgb::from_u32(0x141420),
        building_light: Rgb::from_u32(0x46485f),
        city_lit_windows: [
            Rgb::from_u32(0xf9e2af),
            Rgb::from_u32(0xf5c2e7),
            Rgb::from_u32(0x94e2d5),
        ],
        city_dark_window: Rgb::from_u32(0x181825),
        clock_rim: Rgb::from_u32(0xb4befe),
        clock_face: Rgb::from_u32(0xcdd6f4),
        clock_hand: Rgb::from_u32(0x1e1e2e),
        shadow: Rgb::from_u32(0x11111b),
    },
    lighting: LightingColors {
        day_sky_a: Rgb::from_u32(0x6e7396),
        day_sky_b: Rgb::from_u32(0x878caf),
        night_sky_a: Rgb::from_u32(0x11111b),
        night_sky_b: Rgb::from_u32(0x181825),
        twilight_a: Rgb::from_u32(0xfab387),
        twilight_b: Rgb::from_u32(0xf5c2e7),
        sun_spill: Rgb::from_u32(0xf9e2af),
        floor_lamp_halo: Rgb::from_u32(0xf9e2af),
        desk_lamp: Rgb::from_u32(0xf9e2af),
        night_tint: Rgb::from_u32(0x11111b),
        // Catppuccin peach sun / lavender moon.
        sun_core: Rgb::from_u32(0xfab387),
        moon_core: Rgb::from_u32(0xb4befe),
    },
    furniture: FurnitureColors {
        wood_top: Rgb::from_u32(0x45475a),
        wood_trim: Rgb::from_u32(0x313244),
        rug_field: Rgb::from_u32(0x3c2d41),
        rug_trim: Rgb::from_u32(0x2a2030),
        rug_accent: Rgb::from_u32(0xcba6f7),
        magazine: Rgb::from_u32(0x89b4fa),
        magazine_trim: Rgb::from_u32(0x445a7d),
        chair_trim: Rgb::from_u32(0x272737),
        coffee_cup: Rgb::from_u32(0x7f849c),
        coffee_cup_shadow: Rgb::from_u32(0x6c7086),
        tank_water: Rgb::from_u32(0x45647e),
        tank_water_line: Rgb::from_u32(0x89dceb),
        tank_fish: Rgb::from_u32(0xfab387),
        tank_fish_alt: Rgb::from_u32(0xf38ba8),
        tank_plant: Rgb::from_u32(0xa6e3a1),
        paper: Rgb::from_u32(0xf2e9de),
        paper_shade: Rgb::from_u32(0xc4baa8),
    },
    effects: EffectColors {
        monitor_frame_lit: Rgb::from_u32(0x45475a),
        monitor_idle: Rgb::from_u32(0x566896),
        sleep_z: Rgb::from_u32(0x89dceb),
        coffee_steam: Rgb::from_u32(0xcba6f7),
        walking_dust: Rgb::from_u32(0x3b3c50),
        requires_action_bubble: Rgb::from_u32(0xf9e2af),
    },
    tool_glow: ToolGlowColors {
        edit: Rgb::from_u32(0x89b4fa),
        read: Rgb::from_u32(0x74c7ec),
        bash: Rgb::from_u32(0xfab387),
        agent: Rgb::from_u32(0xcba6f7),
        grep: Rgb::from_u32(0xa6e3a1),
        default: Rgb::from_u32(0x94e2d5),
    },
    ui: UiColors {
        label_running: Rgb::from_u32(0xa6e3a1),
        label_ok: Rgb::from_u32(0xa6e3a1),
        label_requires_action: Rgb::from_u32(0xf9e2af),
        label_warn: Rgb::from_u32(0xf9e2af),
        label_idle: Rgb::from_u32(0x9399b2),
        label_exiting: Rgb::from_u32(0x82879f),
        tooltip_bg: Rgb::from_u32(0x181825),
        tooltip_title: Rgb::from_u32(0xcdd6f4),
        tooltip_text: Rgb::from_u32(0xa6adc8),
        tooltip_dim: Rgb::from_u32(0x8a8ea5),
        neon_brand: Rgb::from_u32(0x89b4fa),
        neon_star: Rgb::from_u32(0xf5c2e7),
        neon_alert: Rgb::from_u32(0xf9e2af),
    },
    appliance: ApplianceColors {
        vending_body: Rgb::from_u32(0x37384a),
        vending_panel: Rgb::from_u32(0x89b4fa),
        vending_drinks: [
            Rgb::from_u32(0xfab387),
            Rgb::from_u32(0x74c7ec),
            Rgb::from_u32(0xa6e3a1),
            Rgb::from_u32(0xcba6f7),
        ],
        vending_trim: Rgb::from_u32(0xd2b4a0),
        vending_dark: Rgb::from_u32(0x181825),
        printer_body: Rgb::from_u32(0xcdd6f4),
        printer_top: Rgb::from_u32(0x45475a),
        printer_glass: Rgb::from_u32(0x94e2d5),
        printer_paper: Rgb::from_u32(0xf5f0eb),
        printer_tray: Rgb::from_u32(0x898ca5),
        coats: [
            Rgb::from_u32(0xfab387),
            Rgb::from_u32(0x89b4fa),
            Rgb::from_u32(0xcba6f7),
        ],
    },
    source: SourceColors {
        claude_code: Rgb::from_u32(0xfab387), // catppuccin peach
        codex: Rgb::from_u32(0x89dceb),       // catppuccin sky
        reasonix: Rgb::from_u32(0xcba6f7),    // catppuccin mauve
        antigravity: Rgb::from_u32(0xa6e3a1), // catppuccin green
        codewhale: Rgb::from_u32(0x33c0ac), // deep teal — pulled off the pale sky codex uses (badge legibility)
        opencode: Rgb::from_u32(0xf38ba8),  // catppuccin red
        copilot: Rgb::from_u32(0xe0609c),   // copilot rose
    },
};
