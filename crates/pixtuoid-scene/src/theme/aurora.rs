use crate::sprite::Rgb;

use super::*;

/// Aurora: polar-night teal, lit by the curtain's mint, blue and violet.
pub(crate) static AURORA: Theme = Theme {
    name: "aurora",
    display_name: "Aurora",
    kind: ThemeKind::Dark,
    surface: SurfaceColors {
        wall: Rgb {
            r: 0x0e,
            g: 0x1a,
            b: 0x22,
        },
        wall_trim: Rgb {
            r: 0x2f,
            g: 0x50,
            b: 0x58,
        },
        carpet_base: Rgb {
            r: 0x17,
            g: 0x29,
            b: 0x2f,
        },
        carpet_light: Rgb {
            r: 0x21,
            g: 0x40,
            b: 0x46,
        },
        carpet_dark: Rgb {
            r: 0x10,
            g: 0x1d,
            b: 0x24,
        },
        window_frame: Rgb {
            r: 0x08,
            g: 0x10,
            b: 0x16,
        },
        bg_fallback: Rgb {
            r: 0x0e,
            g: 0x1a,
            b: 0x22,
        },
    },
    office: OfficeColors {
        room_wall_trim_light: Rgb {
            r: 0x3f,
            g: 0x6a,
            b: 0x70,
        },
        room_wall_trim_dark: Rgb {
            r: 0x0f,
            g: 0x1c,
            b: 0x24,
        },
        runner_base: Rgb {
            r: 0x2a,
            g: 0x29,
            b: 0x46,
        },
        runner_stripe: Rgb {
            r: 0x3d,
            g: 0x3a,
            b: 0x66,
        },
        runner_edge: Rgb {
            r: 0x1c,
            g: 0x1c,
            b: 0x32,
        },
        neon_panel_bg: Rgb {
            r: 0x08,
            g: 0x10,
            b: 0x16,
        },
        building_dark: Rgb {
            r: 0x07,
            g: 0x0d,
            b: 0x14,
        },
        building_light: Rgb {
            r: 0x1f,
            g: 0x3a,
            b: 0x48,
        },
        city_lit_windows: [
            Rgb {
                r: 0x8f,
                g: 0xf0,
                b: 0xcf,
            },
            Rgb {
                r: 0xf2,
                g: 0xc2,
                b: 0x7a,
            },
            Rgb {
                r: 0xc3,
                g: 0xa6,
                b: 0xff,
            },
        ],
        city_dark_window: Rgb {
            r: 0x0e,
            g: 0x18,
            b: 0x20,
        },
        clock_rim: Rgb {
            r: 0x9c,
            g: 0xc4,
            b: 0xc4,
        },
        clock_face: Rgb {
            r: 0xdf,
            g: 0xf3,
            b: 0xee,
        },
        clock_hand: Rgb {
            r: 0x0e,
            g: 0x1a,
            b: 0x22,
        },
        shadow: Rgb {
            r: 0x06,
            g: 0x0b,
            b: 0x10,
        },
    },
    lighting: LightingColors {
        day_sky_a: Rgb {
            r: 0x8c,
            g: 0xc7,
            b: 0xd6,
        },
        day_sky_b: Rgb {
            r: 0x5a,
            g: 0x8f,
            b: 0xc4,
        },
        // The aurora itself: a green curtain low over the city, violet above it.
        night_sky_a: Rgb {
            r: 0x1f,
            g: 0x6a,
            b: 0x5e,
        },
        night_sky_b: Rgb {
            r: 0x1d,
            g: 0x1b,
            b: 0x46,
        },
        twilight_a: Rgb {
            r: 0xe5,
            g: 0x9a,
            b: 0x86,
        },
        twilight_b: Rgb {
            r: 0x8a,
            g: 0x78,
            b: 0xc8,
        },
        sun_spill: Rgb {
            r: 0xf4,
            g: 0xdc,
            b: 0xae,
        },
        floor_lamp_halo: Rgb {
            r: 0xf0,
            g: 0xc4,
            b: 0x8a,
        },
        desk_lamp: Rgb {
            r: 0xff,
            g: 0xc8,
            b: 0x8a,
        },
        night_tint: Rgb {
            r: 0x06,
            g: 0x10,
            b: 0x1c,
        },
        sun_core: Rgb {
            r: 0xf7,
            g: 0xcf,
            b: 0x8a,
        },
        moon_core: Rgb {
            r: 0xcf,
            g: 0xe0,
            b: 0xff,
        },
    },
    furniture: FurnitureColors {
        wood_top: Rgb {
            r: 0x3d,
            g: 0x3a,
            b: 0x5c,
        },
        wood_trim: Rgb {
            r: 0x29,
            g: 0x27,
            b: 0x3f,
        },
        rug_field: Rgb {
            r: 0x1d,
            g: 0x4a,
            b: 0x4c,
        },
        rug_trim: Rgb {
            r: 0x12,
            g: 0x30,
            b: 0x34,
        },
        rug_accent: Rgb {
            r: 0x8f,
            g: 0xf0,
            b: 0xcf,
        },
        magazine: Rgb {
            r: 0xc3,
            g: 0xa6,
            b: 0xff,
        },
        magazine_trim: Rgb {
            r: 0x5f,
            g: 0x52,
            b: 0x90,
        },
        chair_trim: Rgb {
            r: 0x16,
            g: 0x24,
            b: 0x2c,
        },
        coffee_cup: Rgb {
            r: 0x8f,
            g: 0xa9,
            b: 0xae,
        },
        coffee_cup_shadow: Rgb {
            r: 0x64,
            g: 0x7c,
            b: 0x84,
        },
        tank_water: Rgb {
            r: 0x1c,
            g: 0x5a,
            b: 0x6c,
        },
        tank_water_line: Rgb {
            r: 0x8f,
            g: 0xf0,
            b: 0xcf,
        },
        tank_fish: Rgb {
            r: 0xff,
            g: 0xb0,
            b: 0x70,
        },
        tank_fish_alt: Rgb {
            r: 0xc9,
            g: 0xa8,
            b: 0xff,
        },
        tank_plant: Rgb {
            r: 0x5f,
            g: 0xc0,
            b: 0x7a,
        },
        paper: Rgb {
            r: 0xe2,
            g: 0xef,
            b: 0xec,
        },
        paper_shade: Rgb {
            r: 0xae,
            g: 0xc4,
            b: 0xc4,
        },
    },
    effects: EffectColors {
        monitor_frame_lit: Rgb {
            r: 0x3f,
            g: 0x6a,
            b: 0x70,
        },
        monitor_idle: Rgb {
            r: 0x2e,
            g: 0x68,
            b: 0x78,
        },
        sleep_z: Rgb {
            r: 0xc3,
            g: 0xa6,
            b: 0xff,
        },
        coffee_steam: Rgb {
            r: 0xcf,
            g: 0xe6,
            b: 0xe4,
        },
        walking_dust: Rgb {
            r: 0x2c,
            g: 0x4a,
            b: 0x50,
        },
        requires_action_bubble: Rgb {
            r: 0xf2,
            g: 0xc2,
            b: 0x7a,
        },
    },
    tool_glow: ToolGlowColors {
        edit: Rgb {
            r: 0x7f,
            g: 0xb4,
            b: 0xff,
        },
        read: Rgb {
            r: 0x8f,
            g: 0xf0,
            b: 0xcf,
        },
        bash: Rgb {
            r: 0xf2,
            g: 0xc2,
            b: 0x7a,
        },
        agent: Rgb {
            r: 0xc3,
            g: 0xa6,
            b: 0xff,
        },
        grep: Rgb {
            r: 0x93,
            g: 0xdd,
            b: 0x8c,
        },
        default: Rgb {
            r: 0x4f,
            g: 0xc3,
            b: 0xd9,
        },
    },
    ui: UiColors {
        label_running: Rgb {
            r: 0x8f,
            g: 0xf0,
            b: 0xcf,
        },
        label_ok: Rgb {
            r: 0x93,
            g: 0xdd,
            b: 0x8c,
        },
        label_requires_action: Rgb {
            r: 0xf2,
            g: 0xc2,
            b: 0x7a,
        },
        label_warn: Rgb {
            r: 0xff,
            g: 0x8f,
            b: 0x9c,
        },
        label_idle: Rgb {
            r: 0x9d,
            g: 0xb8,
            b: 0xc2,
        },
        label_exiting: Rgb {
            r: 0x7a,
            g: 0x92,
            b: 0x9e,
        },
        tooltip_bg: Rgb {
            r: 0x0a,
            g: 0x14,
            b: 0x1b,
        },
        tooltip_title: Rgb {
            r: 0xf1,
            g: 0xfb,
            b: 0xf8,
        },
        tooltip_text: Rgb {
            r: 0xc4,
            g: 0xd8,
            b: 0xda,
        },
        tooltip_dim: Rgb {
            r: 0x6f,
            g: 0x8a,
            b: 0x94,
        },
        neon_brand: Rgb {
            r: 0x8f,
            g: 0xf0,
            b: 0xcf,
        },
        neon_star: Rgb {
            r: 0xc3,
            g: 0xa6,
            b: 0xff,
        },
        neon_alert: Rgb {
            r: 0xff,
            g: 0x9a,
            b: 0x62,
        },
    },
    appliance: ApplianceColors {
        vending_body: Rgb {
            r: 0x1a,
            g: 0x2f,
            b: 0x38,
        },
        vending_panel: Rgb {
            r: 0x8f,
            g: 0xf0,
            b: 0xcf,
        },
        vending_drinks: [
            Rgb {
                r: 0x8f,
                g: 0xf0,
                b: 0xcf,
            },
            Rgb {
                r: 0x7f,
                g: 0xb4,
                b: 0xff,
            },
            Rgb {
                r: 0xc3,
                g: 0xa6,
                b: 0xff,
            },
            Rgb {
                r: 0xf2,
                g: 0xc2,
                b: 0x7a,
            },
        ],
        vending_trim: Rgb {
            r: 0xa0,
            g: 0x8a,
            b: 0x5c,
        },
        vending_dark: Rgb {
            r: 0x08,
            g: 0x10,
            b: 0x16,
        },
        printer_body: Rgb {
            r: 0xb9,
            g: 0xcf,
            b: 0xd0,
        },
        printer_top: Rgb {
            r: 0x2a,
            g: 0x44,
            b: 0x4c,
        },
        printer_glass: Rgb {
            r: 0x7f,
            g: 0xd4,
            b: 0xe8,
        },
        printer_paper: Rgb {
            r: 0xf3,
            g: 0xf8,
            b: 0xf5,
        },
        printer_tray: Rgb {
            r: 0x6c,
            g: 0x86,
            b: 0x8e,
        },
        coats: [
            Rgb {
                r: 0xc3,
                g: 0xa6,
                b: 0xff,
            },
            Rgb {
                r: 0x5f,
                g: 0xbf,
                b: 0xa6,
            },
            Rgb {
                r: 0xe0,
                g: 0xe8,
                b: 0xe6,
            },
        ],
    },
    source: SourceColors {
        claude_code: Rgb {
            r: 0xf0,
            g: 0xa8,
            b: 0x78,
        },
        codex: Rgb {
            r: 0x8c,
            g: 0xc4,
            b: 0xff,
        },
        reasonix: Rgb {
            r: 0xc3,
            g: 0xa6,
            b: 0xff,
        },
        antigravity: Rgb {
            r: 0x93,
            g: 0xdd,
            b: 0x8c,
        },
        codewhale: Rgb {
            r: 0x2a,
            g: 0xb8,
            b: 0xa4,
        },
        opencode: Rgb {
            r: 0xff,
            g: 0x8f,
            b: 0x9c,
        },
        copilot: Rgb {
            r: 0xd8,
            g: 0x68,
            b: 0xc4,
        },
        openclaw: Rgb {
            r: 0xff,
            g: 0xaa,
            b: 0x30,
        },
        hermes: Rgb {
            r: 0x68,
            g: 0x58,
            b: 0xe0,
        },
        omp: Rgb {
            r: 0x8a,
            g: 0xc8,
            b: 0x32,
        },
        grok: Rgb {
            r: 0x30,
            g: 0xd0,
            b: 0xe8,
        },
        kimi: Rgb {
            r: 0xc4,
            g: 0x46,
            b: 0xfe,
        },
        jcode: Rgb {
            r: 0x60,
            g: 0xc0,
            b: 0x80,
        },
        dsh: Rgb {
            r: 0x4d,
            g: 0x6b,
            b: 0xfe,
        },
    },
};
