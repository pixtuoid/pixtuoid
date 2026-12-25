//! Each agent's colors: the outfit, hair and skin a character frame is
//! recolored with.

use crate::sprite::{Pixel, Rgb};
use pixtuoid_core::AgentSlot;

use crate::composite::blend_rgb;
use crate::sim::outfit_seed_for;

/// A complete shirt + pants combo, keyed by the agent's cwd basename (same
/// basename → same outfit, so the office reads as a color-coded org-chart). Whole outfits rather than independent shirt and pants colors, so
/// the pairing is always harmonious instead of a random clash.
#[derive(Clone, Copy)]
struct Outfit {
    shirt: Rgb,
    pants: Rgb,
}

/// The curated outfit pool, indexed by the cwd seed modulo its length (Team
/// Palette): warm `[0..8)` then cool `[8..16)` — an aesthetic grouping, NOT a
/// personality axis.
const OUTFITS: &[Outfit; 16] = &[
    // Warm
    // Wes Anderson — Grand Budapest concierge (cream + plum)
    Outfit {
        shirt: Rgb {
            r: 0xee,
            g: 0xe1,
            b: 0xc6,
        },
        pants: Rgb {
            r: 0x4a,
            g: 0x2b,
            b: 0x3d,
        },
    },
    // Ghibli earthy — terracotta + sand
    Outfit {
        shirt: Rgb {
            r: 0xc9,
            g: 0x7b,
            b: 0x5e,
        },
        pants: Rgb {
            r: 0x6b,
            g: 0x57,
            b: 0x3d,
        },
    },
    // 70s academic — mustard + olive
    Outfit {
        shirt: Rgb {
            r: 0xc9,
            g: 0xa2,
            b: 0x4b,
        },
        pants: Rgb {
            r: 0x4a,
            g: 0x52,
            b: 0x34,
        },
    },
    // Burgundy + warm stone (moody academic)
    Outfit {
        shirt: Rgb {
            r: 0x8a,
            g: 0x2c,
            b: 0x36,
        },
        pants: Rgb {
            r: 0x5a,
            g: 0x4e,
            b: 0x42,
        },
    },
    // Mediterranean — coral + dark navy
    Outfit {
        shirt: Rgb {
            r: 0xd7,
            g: 0x7a,
            b: 0x61,
        },
        pants: Rgb {
            r: 0x27,
            g: 0x33,
            b: 0x4a,
        },
    },
    // Camel + chocolate (luxury minimal)
    Outfit {
        shirt: Rgb {
            r: 0xb8,
            g: 0x99,
            b: 0x68,
        },
        pants: Rgb {
            r: 0x3d,
            g: 0x2a,
            b: 0x1f,
        },
    },
    // Rust + cream (autumn)
    Outfit {
        shirt: Rgb {
            r: 0xa5,
            g: 0x4f,
            b: 0x2c,
        },
        pants: Rgb {
            r: 0xcd,
            g: 0xc0,
            b: 0xa3,
        },
    },
    // Salmon + warm charcoal
    Outfit {
        shirt: Rgb {
            r: 0xe0,
            g: 0x90,
            b: 0x7c,
        },
        pants: Rgb {
            r: 0x3a,
            g: 0x32,
            b: 0x2e,
        },
    },
    // Cool
    // Modern minimal — sage + charcoal
    Outfit {
        shirt: Rgb {
            r: 0xa4,
            g: 0xb5,
            b: 0x95,
        },
        pants: Rgb {
            r: 0x33,
            g: 0x36,
            b: 0x3d,
        },
    },
    // Professional — pale blue + slate
    Outfit {
        shirt: Rgb {
            r: 0x9b,
            g: 0xb5,
            b: 0xc8,
        },
        pants: Rgb {
            r: 0x3c,
            g: 0x44,
            b: 0x52,
        },
    },
    // Soft moody — lavender + espresso
    Outfit {
        shirt: Rgb {
            r: 0xa2,
            g: 0x90,
            b: 0xb0,
        },
        pants: Rgb {
            r: 0x3c,
            g: 0x2a,
            b: 0x1e,
        },
    },
    // Outdoorsy — forest green + khaki
    Outfit {
        shirt: Rgb {
            r: 0x3f,
            g: 0x61,
            b: 0x4c,
        },
        pants: Rgb {
            r: 0x7a,
            g: 0x67,
            b: 0x48,
        },
    },
    // Confident — teal + cream
    Outfit {
        shirt: Rgb {
            r: 0x3e,
            g: 0x7a,
            b: 0x85,
        },
        pants: Rgb {
            r: 0xc7,
            g: 0xb6,
            b: 0x96,
        },
    },
    // Preppy — indigo + warm grey
    Outfit {
        shirt: Rgb {
            r: 0x3f,
            g: 0x4a,
            b: 0x75,
        },
        pants: Rgb {
            r: 0x8a,
            g: 0x84,
            b: 0x7a,
        },
    },
    // Nordic — dusty blue + navy
    Outfit {
        shirt: Rgb {
            r: 0x6b,
            g: 0x84,
            b: 0xa0,
        },
        pants: Rgb {
            r: 0x2a,
            g: 0x33,
            b: 0x4a,
        },
    },
    // Mossy — pine + bone
    Outfit {
        shirt: Rgb {
            r: 0x47,
            g: 0x69,
            b: 0x5a,
        },
        pants: Rgb {
            r: 0xb8,
            g: 0xae,
            b: 0x95,
        },
    },
];

const HAIR_PRESETS: &[Rgb] = &[
    Rgb {
        r: 0x14,
        g: 0x0a,
        b: 0x06,
    }, // jet black
    Rgb {
        r: 0x2a,
        g: 0x1a,
        b: 0x0e,
    }, // near-black brown
    Rgb {
        r: 0x52,
        g: 0x32,
        b: 0x10,
    }, // dark brown
    Rgb {
        r: 0x62,
        g: 0x4e,
        b: 0x3a,
    }, // ash brown
    Rgb {
        r: 0xc7,
        g: 0xa3,
        b: 0x4a,
    }, // blond
    Rgb {
        r: 0xd8,
        g: 0x68,
        b: 0x32,
    }, // ginger
    Rgb {
        r: 0x7a,
        g: 0x32,
        b: 0x10,
    }, // auburn
    Rgb {
        r: 0xa8,
        g: 0xa8,
        b: 0xb0,
    }, // silver-grey
];
const _: () = assert!(!HAIR_PRESETS.is_empty());
/// The inks a subagent's cap comes in, one per team: its lead's id picks it
/// ([`cap_ink`]), so siblings match and a glance groups them. Picked to stand
/// off every [`HAIR_PRESETS`] entry, which the cap sits on, rather than to
/// fill the hue wheel: an orange or red would vanish into ginger or auburn.
const CAP_INKS: &[Rgb] = &[
    Rgb {
        r: 0xec,
        g: 0xec,
        b: 0xec,
    }, // off-white
    Rgb {
        r: 0x2f,
        g: 0x6f,
        b: 0xde,
    }, // blue
    Rgb {
        r: 0x58,
        g: 0xd0,
        b: 0x68,
    }, // green
    Rgb {
        r: 0xf5,
        g: 0xe0,
        b: 0x4a,
    }, // yellow
    Rgb {
        r: 0xe0,
        g: 0x60,
        b: 0xc8,
    }, // magenta
];
const _: () = assert!(!CAP_INKS.is_empty());
const SKIN_PRESETS: &[Rgb] = &[
    Rgb {
        r: 0xf4,
        g: 0xc7,
        b: 0x9a,
    }, // light peach
    Rgb {
        r: 0xe0,
        g: 0xa8,
        b: 0x70,
    }, // medium
    Rgb {
        r: 0xb8,
        g: 0x80,
        b: 0x50,
    }, // tan
    Rgb {
        r: 0x8a,
        g: 0x5a,
        b: 0x36,
    }, // deep brown
    Rgb {
        r: 0xc8,
        g: 0x9a,
        b: 0x64,
    }, // warm tan
];
const _: () = assert!(!SKIN_PRESETS.is_empty());

/// The palette keys a character sprite draws its shirt, hair, skin and pants
/// in: the keys [`agent_overrides`] replaces, so a pack's own sprites take each
/// agent's colors.
pub(crate) const SHIRT_KEY: char = 'B';
/// See [`SHIRT_KEY`].
pub(crate) const HAIR_KEY: char = 'H';
/// See [`SHIRT_KEY`].
pub(crate) const SKIN_KEY: char = 'S';
/// See [`SHIRT_KEY`].
pub(crate) const PANTS_KEY: char = 'P';

/// One agent's colors, as the palette overrides a character frame is
/// recolored with. `Some(glow_tint)` blends the skin toward the monitor glow so
/// a seated agent reads as lit by their screen.
#[deny(
    clippy::cast_possible_truncation,
    reason = "a hash picks through `crate::spread`, alike on every target"
)]
pub(crate) fn agent_overrides(agent: &AgentSlot, glow_tint: Option<Rgb>) -> [(char, Pixel); 4] {
    let id_seed = agent.agent_id.raw();
    let outfit_seed = outfit_seed_for(agent);
    let outfit = OUTFITS[crate::spread(outfit_seed, OUTFITS.len())];
    let hair = HAIR_PRESETS[crate::spread(id_seed / 7, HAIR_PRESETS.len())];
    let skin = SKIN_PRESETS[crate::spread(id_seed / 13, SKIN_PRESETS.len())];
    let final_skin = if let Some(tint) = glow_tint {
        blend_rgb(skin, tint, 0.18)
    } else {
        skin
    };
    [
        (SHIRT_KEY, Some(outfit.shirt)),
        (HAIR_KEY, Some(hair)),
        (SKIN_KEY, Some(final_skin)),
        (PANTS_KEY, Some(outfit.pants)),
    ]
}

/// The monitor glow color for an agent's work, or `None` when the agent is not
/// Running.
pub(crate) fn work_glow_tint(
    agent: &AgentSlot,
    glow: &crate::theme::ToolGlowColors,
) -> Option<Rgb> {
    crate::lighting::screen_work(agent).map(|work| glow.for_work(work))
}

/// The ink of the cap a subagent of `lead`'s team wears.
pub(crate) fn cap_ink(lead: pixtuoid_core::AgentId) -> Rgb {
    CAP_INKS[crate::spread(lead.raw(), CAP_INKS.len())]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::character::test_support::{color_of, make_slot, make_slot_cwd, override_of};
    use pixtuoid_core::state::{ActivityState, ToolKind, ToolUse};
    use std::sync::Arc;

    /// The closest any cap ink comes to any hair, in OKLab: measured off
    /// [`CAP_INKS`] as picked, not a perceptual threshold. A ratchet: an ink
    /// edited nearer a hair the cap sits on fails here first.
    const CAP_HAIR_MIN: f32 = 0.159;

    #[test]
    fn no_cap_ink_comes_nearer_a_hair_than_the_measured_minimum() {
        let nearest = CAP_INKS
            .iter()
            .flat_map(|&ink| HAIR_PRESETS.iter().map(move |&hair| ink.delta_e(hair)))
            .fold(f32::INFINITY, f32::min);
        assert!(nearest >= CAP_HAIR_MIN, "a cap ink {nearest} from a hair");
    }

    /// Hair in the skin's own colour reads as a bald head: the classic draws
    /// nothing else between them.
    #[test]
    fn no_hair_is_a_skin() {
        for hair in HAIR_PRESETS {
            assert!(!SKIN_PRESETS.contains(hair), "{hair:?} is both");
        }
    }

    /// A cap is a graphic ringed in the pack's `[characters] outline` at every
    /// density, so each ink holds the non-text bar against that ring, itself
    /// and in the one shade a cap draws.
    #[test]
    fn every_cap_shade_reads_as_a_graphic_against_its_ring() {
        use crate::effects::look::CAP_SHADE;
        use palette::color_difference::Wcag21RelativeContrast as _;
        let ring = crate::pack::test_office()
            .inner()
            .character_outline()
            .srgb();
        for ink in CAP_INKS {
            for level in [0, CAP_SHADE] {
                let shade = ink.ramp(level).srgb();
                assert!(
                    shade.has_min_contrast_graphics(ring),
                    "{ink:?} at step {level}: {:.2}:1",
                    shade.relative_contrast(ring)
                );
            }
        }
    }

    #[test]
    fn agent_overrides_are_deterministic_per_id() {
        let id = pixtuoid_core::AgentId::from_transcript_path("/a.jsonl");
        let slot = make_slot(id, ActivityState::Idle);
        assert_eq!(agent_overrides(&slot, None), agent_overrides(&slot, None));
    }

    #[test]
    fn agent_overrides_glow_tint_shifts_skin_toward_given_color() {
        let id = pixtuoid_core::AgentId::from_transcript_path("/a.jsonl");
        let slot = make_slot(id, ActivityState::Idle);
        let unlit = agent_overrides(&slot, None);
        let green_glow = agent_overrides(
            &slot,
            Some(Rgb {
                r: 140,
                g: 240,
                b: 170,
            }),
        );
        let blue_glow = agent_overrides(
            &slot,
            Some(Rgb {
                r: 100,
                g: 160,
                b: 255,
            }),
        );
        for key in [SHIRT_KEY, HAIR_KEY, PANTS_KEY] {
            assert_eq!(override_of(&unlit, key), override_of(&green_glow, key));
        }
        let skin = |o: &[(char, Pixel)]| override_of(o, SKIN_KEY).expect("opaque skin");
        let (ug, gg) = (skin(&unlit).g, skin(&green_glow).g);
        assert!(
            gg > ug,
            "green glow should push skin green (lit={gg}, unlit={ug})"
        );
        let (ub, bb) = (skin(&unlit).b, skin(&blue_glow).b);
        assert!(
            bb > ub,
            "blue glow should push skin blue (lit={bb}, unlit={ub})"
        );
    }

    #[test]
    fn kind_derivation_reproduces_the_string_parse_tint_for_representative_displays() {
        use pixtuoid_core::ToolDetail;
        let id = pixtuoid_core::AgentId::from_transcript_path("/g.jsonl");
        let glow = &crate::theme::NORMAL.tool_glow;
        let running = |detail: Option<&ToolDetail>| {
            make_slot(
                id,
                ActivityState::Running {
                    item: Some(ToolUse {
                        tool_use_id: None,
                        detail: detail.map(|d| Arc::from(d.display())),
                        kind: detail.map_or(ToolKind::Other, ToolKind::from_detail),
                    }),
                },
            )
        };
        let generic = |display: &str| ToolDetail::Generic {
            display: display.into(),
        };
        let table: &[(Option<ToolDetail>, Rgb)] = &[
            (Some(ToolDetail::Task), glow.agent),
            (Some(generic("Edit src/main.rs")), glow.edit),
            (Some(generic("Write: src/foo.rs")), glow.edit),
            (Some(generic("MultiEdit lib.rs")), glow.edit),
            (Some(generic("Read: README.md")), glow.read),
            (Some(generic("Bash: cargo test")), glow.bash),
            (Some(generic("Grep: TODO")), glow.grep),
            (Some(generic("Glob **/*.rs")), glow.grep),
            (Some(generic("WebFetch https://x")), glow.default),
            (None, glow.default),
        ];
        for (detail, expected) in table {
            assert_eq!(
                work_glow_tint(&running(detail.as_ref()), glow),
                Some(*expected),
                "display {:?} must keep its pre-ToolKind tint",
                detail.as_ref().map(ToolDetail::display),
            );
        }
        // A Generic tool that merely SPELLS a delegation word is NOT kind Task —
        // impossible from production decoders, which type every dispatch as
        // ToolDetail::Task upstream.
        assert_eq!(
            work_glow_tint(&running(Some(&generic("Delegating imposter"))), glow),
            Some(glow.default)
        );
    }

    #[test]
    fn work_glow_tint_is_none_unless_running() {
        let glow = &crate::theme::NORMAL.tool_glow;
        let id = pixtuoid_core::AgentId::from_transcript_path("/g.jsonl");
        let edit = make_slot(
            id,
            ActivityState::Running {
                item: Some(ToolUse {
                    tool_use_id: None,
                    detail: None,
                    kind: ToolKind::Edit,
                }),
            },
        );
        assert_eq!(work_glow_tint(&edit, glow), Some(glow.edit));
        assert_eq!(
            work_glow_tint(&make_slot(id, ActivityState::Running { item: None }), glow),
            Some(glow.default),
            "an open turn between items glows untinted"
        );
        assert_eq!(
            work_glow_tint(&make_slot(id, ActivityState::Idle), glow),
            None
        );
        assert_eq!(
            work_glow_tint(
                &make_slot(id, ActivityState::RequiresAction { reason: None }),
                glow
            ),
            None
        );
    }

    #[test]
    fn agent_overrides_outfit_is_keyed_by_cwd_basename_not_id() {
        let a = make_slot_cwd("/demo/api/aaaa.jsonl", "/demo/api", false);
        let b = make_slot_cwd("/other/api/bbbb.jsonl", "/other/api", false);
        assert_eq!(
            color_of(&a, SHIRT_KEY),
            color_of(&b, SHIRT_KEY),
            "same basename should share shirt"
        );
        assert_eq!(
            color_of(&a, PANTS_KEY),
            color_of(&b, PANTS_KEY),
            "same basename should share pants"
        );
        assert_ne!(
            (color_of(&a, HAIR_KEY), color_of(&a, SKIN_KEY)),
            (color_of(&b, HAIR_KEY), color_of(&b, SKIN_KEY)),
            "different agents with the same cwd basename must differ in hair/skin"
        );
    }

    #[test]
    fn agent_overrides_unknown_cwd_falls_back_to_id_outfit() {
        let unknown = make_slot_cwd("/x/aaaa.jsonl", "/whatever", true);
        let empty = make_slot_cwd("/x/aaaa.jsonl", "", false);
        assert_eq!(color_of(&unknown, SHIRT_KEY), color_of(&empty, SHIRT_KEY));
        assert_eq!(color_of(&unknown, PANTS_KEY), color_of(&empty, PANTS_KEY));
        let other = make_slot_cwd("/x/zzzz.jsonl", "", false);
        assert_ne!(
            color_of(&other, SHIRT_KEY),
            color_of(&empty, SHIRT_KEY),
            "cwd-less agents keep distinct per-id outfits"
        );
    }

    #[test]
    fn agent_overrides_same_id_different_cwd_basename_changes_outfit() {
        let a = make_slot_cwd("/p/aaaa.jsonl", "/demo/api", false);
        let b = make_slot_cwd("/p/aaaa.jsonl", "/demo/infra", false);
        assert_ne!(
            color_of(&a, SHIRT_KEY),
            color_of(&b, SHIRT_KEY),
            "different cwd basenames should pick different outfits"
        );
        assert_eq!(color_of(&a, HAIR_KEY), color_of(&b, HAIR_KEY));
        assert_eq!(color_of(&a, SKIN_KEY), color_of(&b, SKIN_KEY));
    }

    /// Pins `MAX_RAMP_LEVEL` against the colors a recolor feeds a ramp: every
    /// agent color keeps a shade of its own at every level a pack may declare.
    #[test]
    fn every_agent_color_keeps_a_distinct_shade_at_every_ramp_level() {
        use crate::sprite::MAX_RAMP_LEVEL;
        let outfits = OUTFITS.iter().flat_map(|o| [o.shirt, o.pants]);
        let colors = HAIR_PRESETS
            .iter()
            .chain(SKIN_PRESETS)
            .copied()
            .chain(outfits);
        for c in colors {
            let shades: Vec<Rgb> = (-MAX_RAMP_LEVEL..=MAX_RAMP_LEVEL)
                .map(|n| c.ramp(n))
                .collect();
            assert!(shades.windows(2).all(|w| w[0] != w[1]), "{c:?}: {shades:?}");
        }
    }
}
