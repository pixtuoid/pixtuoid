//! Each profiled CLI's [`Profile`](super::Profile), in a file named as its
//! `source/` module, and what more than one of them reads.

use std::borrow::Cow;

use serde_json::Value;

pub(super) mod antigravity;
pub(super) mod claude_code;
pub(super) mod codewhale;
pub(super) mod codex;
pub(super) mod copilot;
pub(super) mod dsh;
pub(super) mod grok;
pub(super) mod hermes;
pub(super) mod jcode;
pub(super) mod kimi;
pub(super) mod omp;
pub(super) mod openclaw;
pub(super) mod opencode;
pub(super) mod reasonix;

/// The scripted model's `/v1` base, as a profile's env or config spells it.
const AIMOCK_V1: &str = "http://127.0.0.1:{port}/v1";

/// The prompt a TUI's second turn types: its script tells the turns apart by
/// it.
const SECOND_TURN: &str = "Second turn: read NOTE.txt again.";

fn hook_event_name(v: &Value) -> Option<Cow<'_, str>> {
    v.get("hook_event_name")?.as_str().map(Cow::Borrowed)
}

fn type_field(v: &Value) -> Option<Cow<'_, str>> {
    v.get("type")?.as_str().map(Cow::Borrowed)
}

fn event_field(v: &Value) -> Option<Cow<'_, str>> {
    v.get("event")?.as_str().map(Cow::Borrowed)
}

#[cfg(test)]
mod tests {
    use super::AIMOCK_V1;
    use crate::harness::hermetic::{PROFILES, PROVIDER, Surface};
    use crate::harness::plan::Placeholder;

    // A `&'static str` template can't splice the const, so each copy is a
    // literal this pins.
    #[test]
    fn every_url_on_the_scripted_models_port_is_aimock_v1_or_its_origin() {
        let origin = AIMOCK_V1
            .match_indices('/')
            .nth(2)
            .map_or(AIMOCK_V1, |(path_start, _)| &AIMOCK_V1[..path_start]);
        let edge = |c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ',');
        for p in PROFILES {
            let texts = p
                .env
                .iter()
                .map(|(_, v)| *v)
                .chain(p.config.iter().map(|c| c.template));
            for text in texts {
                for (at, _) in text.match_indices(Placeholder::Port.as_str()) {
                    let (before, after) = text.split_at(at);
                    let head = before.rsplit_once(edge).map_or(before, |(_, head)| head);
                    let tail = after.split_once(edge).map_or(after, |(tail, _)| tail);
                    let url = format!("{head}{tail}");
                    assert!(
                        !url.contains("://") || url == AIMOCK_V1 || url == origin,
                        "{}: {url} is neither {AIMOCK_V1} nor {origin}",
                        p.source
                    );
                }
            }
        }
    }

    // A literal copy can drift from the word that selects it, as jcode's
    // `--provider-profile` selects its config's `[providers.*]` table.
    #[test]
    fn every_profile_names_the_scripted_models_provider_through_its_placeholder() {
        for p in PROFILES {
            let daemon = p.daemon.iter().flat_map(|d| {
                d.start
                    .iter()
                    .chain(d.ready)
                    .copied()
                    .chain(d.env.iter().map(|(_, v)| *v))
            });
            let turns = p.scenarios.iter().flat_map(|s| {
                let row = match s.surface {
                    Surface::Tui { row } => row.args(),
                    Surface::Headless => &[],
                };
                s.turn.args.iter().chain(row).copied()
            });
            let texts = p
                .invocation
                .iter()
                .chain(p.second_turn.into_iter().flatten())
                .chain(p.server_stop.into_iter().flatten())
                .copied()
                .chain(p.env.iter().map(|(_, v)| *v))
                .chain(p.config.iter().map(|c| c.template))
                .chain(daemon)
                .chain(turns);
            for text in texts {
                assert!(
                    !text.contains(PROVIDER),
                    "{}: {text:?} spells {PROVIDER}, not {}",
                    p.source,
                    Placeholder::Provider.as_str()
                );
            }
        }
    }
}
