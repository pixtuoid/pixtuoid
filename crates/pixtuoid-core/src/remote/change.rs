//! What a connect or disconnect of a source did, a device's
//! [`Ask::Change`](super::Ask::Change) included, and the words shown for it.

use serde::{Deserialize, Deserializer, Serialize};

use super::display_safe_text;
use crate::source::decoder::display_safe;

/// [`display_safe_text`] for text that may be absent.
fn display_safe_some<'de, D: Deserializer<'de>>(text: D) -> Result<Option<String>, D::Error> {
    Option::<String>::deserialize(text).map(|text| text.as_deref().map(display_safe))
}

/// What a connect or disconnect of a source did, a device's
/// [`Ask::Change`](super::Ask::Change) included. A failure's reason stays with
/// the machine that made the change: it can quote another CLI's config.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct Changed {
    #[serde(deserialize_with = "display_safe_text")]
    source: String,
    on: bool,
    outcome: Outcome,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    no_cli: bool,
    /// A [`Outcome::Failed`] the server refused rather than attempted, so the
    /// reason is a verdict it can re-derive and not an error only a re-run
    /// reproduces. [`Self::line`] picks the surface from it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    by_hand: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    hook_off_path: bool,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "display_safe_some"
    )]
    step: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "display_safe_some"
    )]
    plugin_left: Option<String>,
}

impl Changed {
    /// `&'static str`s, as [`SourceRow::new`](super::SourceRow::new) takes: `step`
    /// is what a target still asks of the user after a connect, and `plugin_left`
    /// the CLI a disconnect couldn't reach to deregister its plugin.
    pub fn new(
        source: &'static str,
        on: bool,
        outcome: Outcome,
        hook_off_path: bool,
        step: Option<&'static str>,
        plugin_left: Option<&'static str>,
    ) -> Self {
        Self {
            source: source.to_owned(),
            on,
            outcome,
            no_cli: false,
            by_hand: false,
            hook_off_path,
            step: step.map(str::to_owned),
            plugin_left: plugin_left.map(str::to_owned),
        }
    }

    /// A connect of `source` that did nothing, its CLI not on the server's machine.
    pub fn no_cli(source: &'static str) -> Self {
        Self {
            no_cli: true,
            ..Self::new(source, true, Outcome::NoOp, false, None, None)
        }
    }

    /// A change of `source` that failed; `by_hand` is [`Self::by_hand`]'s.
    pub fn failed(source: &'static str, on: bool, by_hand: bool) -> Self {
        Self {
            by_hand,
            ..Self::new(source, on, Outcome::Failed, false, None, None)
        }
    }

    /// The [`SourceRow::id`](super::SourceRow::id) it changed.
    pub fn source(&self) -> &str {
        &self.source
    }

    /// Whether it was asked to be connected.
    pub fn on(&self) -> bool {
        self.on
    }

    /// What came of it.
    pub fn outcome(&self) -> Outcome {
        self.outcome
    }

    /// The sentence the Sources panel, the onboarding and a paired device show for
    /// it, the source named `display_name`. A failure names no reason: that stays
    /// with the machine that made the change.
    pub fn line(&self, display_name: &str) -> String {
        let Self {
            source,
            on,
            outcome,
            no_cli,
            by_hand,
            hook_off_path: _,
            step: _,
            plugin_left: _,
        } = self;
        let mut line = match outcome {
            Outcome::Connected => format!("\u{2713} {display_name} connected"),
            Outcome::Disconnected => format!("\u{2713} {display_name} disconnected"),
            Outcome::NoOp if *no_cli => not_detected(display_name),
            Outcome::NoOp => nothing_to_do(display_name),
            Outcome::Failed => {
                let op = if *on { "connect" } else { "disconnect" };
                // Each command answers only its own half. A refused change is a
                // verdict `doctor` re-derives, and re-running the op would
                // rewrite its own keys and report success instead. An op that
                // errored is the other way round: it reproduces its reason when
                // it runs again, while `doctor` reads no install for a source
                // the failure left unconnected.
                return if *by_hand {
                    format!(
                        "{display_name}: {op} failed \u{2014} `pixtuoid doctor` on the server says why"
                    )
                } else {
                    format!(
                        "{display_name}: {op} failed \u{2014} `pixtuoid {op} {source}` on the server says why"
                    )
                };
            }
            Outcome::Unknown => format!("{display_name}: done"),
        };
        for note in self.notes() {
            line.push_str(" \u{00b7} ");
            line.push_str(&note);
        }
        line
    }

    /// What it still asks of the user or warns of, each a phrase [`Self::line`]
    /// appends.
    pub fn notes(&self) -> Vec<String> {
        let Self {
            source: _,
            on: _,
            outcome: _,
            no_cli: _,
            by_hand: _,
            hook_off_path,
            step,
            plugin_left,
        } = self;
        [
            hook_off_path.then(|| "\u{26a0} pixtuoid-hook not on PATH".to_owned()),
            step.clone(),
            plugin_left
                .as_deref()
                .map(|cli| format!("\u{26a0} plugin left registered ({cli} not on PATH)")),
        ]
        .into_iter()
        .flatten()
        .collect()
    }
}

/// How a change of the source named `display_name` that had nothing to do reads.
pub fn nothing_to_do(display_name: &str) -> String {
    format!("nothing to do for {display_name}")
}

/// How the source named `display_name` reads when its CLI isn't on the machine
/// to connect.
pub fn not_detected(display_name: &str) -> String {
    format!("{display_name} not detected on this machine")
}

/// What a change came to, as the binary's `--json` tokens spell it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// Now connected.
    Connected,
    /// Now disconnected.
    Disconnected,
    /// Nothing to change: already so, or a CLI not on the machine to connect.
    NoOp,
    /// It failed; the server keeps why.
    Failed,
    /// An outcome from a newer server.
    #[serde(other, skip_serializing)]
    Unknown,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::Answer;
    use crate::source::decoder::MAX_DECODED_FIELD_CHARS;

    #[test]
    fn a_change_reads_back_through_its_accessors() {
        let changed = Changed::new("codex", true, Outcome::Failed, false, None, None);
        assert_eq!(changed.source(), "codex");
        assert!(changed.on());
        assert_eq!(changed.outcome(), Outcome::Failed);
    }

    #[test]
    fn what_a_change_did_reads_as_one_sentence() {
        let line = |changed: Changed| changed.line("Codex");
        let connected = |hook_off_path, step| {
            Changed::new("codex", true, Outcome::Connected, hook_off_path, step, None)
        };
        assert_eq!(line(connected(false, None)), "\u{2713} Codex connected");
        assert_eq!(
            line(connected(true, Some("restart it"))),
            "\u{2713} Codex connected \u{b7} \u{26a0} pixtuoid-hook not on PATH \u{b7} restart it"
        );
        let disconnected = |plugin_left| {
            Changed::new(
                "codex",
                false,
                Outcome::Disconnected,
                false,
                None,
                plugin_left,
            )
        };
        assert_eq!(line(disconnected(None)), "\u{2713} Codex disconnected");
        assert_eq!(
            line(disconnected(Some("codex"))),
            "\u{2713} Codex disconnected \u{b7} \u{26a0} plugin left registered (codex not on PATH)"
        );
        assert_eq!(
            line(Changed::new(
                "codex",
                true,
                Outcome::NoOp,
                false,
                None,
                None
            )),
            "nothing to do for Codex"
        );
        assert_eq!(
            line(Changed::no_cli("codex")),
            "Codex not detected on this machine"
        );
        // Exact: "disconnect failed" holds "connect failed".
        for (on, op) in [(true, "connect"), (false, "disconnect")] {
            assert_eq!(
                line(Changed::failed("codex", on, false)),
                format!("Codex: {op} failed \u{2014} `pixtuoid {op} codex` on the server says why")
            );
            assert_eq!(
                line(Changed::failed("codex", on, true)),
                format!("Codex: {op} failed \u{2014} `pixtuoid doctor` on the server says why")
            );
        }
    }

    #[test]
    fn what_a_change_still_asks_reads_as_its_notes() {
        let warned = Changed::new(
            "openclaw",
            true,
            Outcome::Connected,
            true,
            Some("restart it"),
            None,
        );
        assert_eq!(
            warned.notes(),
            ["\u{26a0} pixtuoid-hook not on PATH", "restart it"]
        );
        let stranded = Changed::new(
            "codex",
            false,
            Outcome::Disconnected,
            false,
            None,
            Some("codex"),
        );
        assert_eq!(
            stranded.notes(),
            ["\u{26a0} plugin left registered (codex not on PATH)"]
        );
        let plain = Changed::new("codex", true, Outcome::Connected, false, None, None);
        assert!(plain.notes().is_empty());
    }

    #[test]
    fn a_newer_servers_outcome_is_unknown_and_a_hostile_change_is_stripped() {
        let dirty = format!(
            "x\u{1b}[2J\u{202e}{}",
            "y".repeat(MAX_DECODED_FIELD_CHARS * 2)
        );
        let line = serde_json::json!({
            "answer": "changed", "source": dirty, "on": true, "outcome": "from_the_future",
            "step": dirty, "plugin_left": dirty,
        })
        .to_string();
        let Some(Answer::Changed(changed)) = Answer::from_line(line.as_bytes()) else {
            panic!("an answer");
        };
        assert_eq!(changed.outcome(), Outcome::Unknown);
        let Changed {
            source,
            step,
            plugin_left,
            ..
        } = changed;
        for text in [source, step.unwrap(), plugin_left.unwrap()] {
            assert!(!text.contains(['\u{1b}', '\u{202e}']), "{text}");
            assert!(
                text.chars().count() <= MAX_DECODED_FIELD_CHARS + 1,
                "{text}"
            );
        }
    }
}
