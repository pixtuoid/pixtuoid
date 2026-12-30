//! The baseline a New finding is judged against: at each discriminator of the
//! files a source's decoders read, hook payloads aside, the values they dropped,
//! less those [`prune_unread`] leaves out.
//! A hermetic recording writes it into its scenario's provenance ([`Dropped`]);
//! a run that drops such a value its recording did not is New, a type the CLI
//! added that no decoder reads.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::{Profile, Scenario, literals};
use crate::harness::PROVENANCE;
use crate::harness::captures::json_units;
use crate::harness::provenance::{Dropped, Provenance};
use crate::harness::reads::{
    blank_of, child_pointer, is_hook_payloads, string_leaves, strip_units,
};

/// One file's units, raw and as the strip keeps them.
pub(crate) type Pair = (Vec<Value>, Vec<Value>);

impl Dropped {
    /// What `source`'s decoders drop in `files`.
    ///
    /// # Errors
    ///
    /// If a file cannot be read or the decoders cannot be parsed.
    pub fn of_files(source: &str, files: &[PathBuf]) -> std::io::Result<Self> {
        Self::of(source, &pairs(source, files)?)
    }

    fn of(source: &str, pairs: &[Pair]) -> std::io::Result<Self> {
        let named = literals::own_exact(source)?;
        let shown = shown_at(&named, pairs);
        let mut at: BTreeMap<String, BTreeSet<String>> = pairs
            .iter()
            .flat_map(|(_, kept)| kept)
            .flat_map(string_set)
            .filter(|(p, s)| named.contains(s) && !shown.contains(p))
            .map(|(p, _)| (p, BTreeSet::new()))
            .collect();
        for (p, v) in blanked(&named, &at, pairs) {
            at.entry(p).or_default().insert(v);
        }
        Ok(Self { at })
    }

    /// Each `(pointer, value)` [`blanked`] finds in `pairs` at this baseline's
    /// discriminators that it lacks.
    ///
    /// # Errors
    ///
    /// If `source`'s decoders cannot be parsed.
    pub(crate) fn new_in(
        &self,
        source: &str,
        pairs: &[Pair],
    ) -> std::io::Result<BTreeSet<(String, String)>> {
        let named = literals::own_exact(source)?;
        // Judged again on the run, so a baseline recorded before a pointer
        // proved to be text names nothing New there.
        let shown = shown_at(&named, pairs);
        Ok(blanked(&named, &self.at, pairs)
            .into_iter()
            .filter(|(p, v)| {
                !shown.contains(p) && !self.at.get(p).is_some_and(|seen| seen.contains(v))
            })
            .collect())
    }
}

/// Each file of `files` the strip applies to, its hook payloads aside, as a
/// [`Pair`]: a hook payload's unread name already breadcrumbs
/// (`drift::unknown_event`).
///
/// # Errors
///
/// If a file cannot be read.
pub(crate) fn pairs(source: &str, files: &[PathBuf]) -> std::io::Result<Vec<Pair>> {
    let mut out = Vec::new();
    for file in files.iter().filter(|f| !is_hook_payloads(f)) {
        let raw = json_units(source, file)?;
        let mut kept = raw.clone();
        if strip_units(source, file, &mut kept) {
            out.push((raw, kept));
        }
    }
    Ok(out)
}

/// The baseline `s`'s recording wrote; none for a scenario not yet recorded.
///
/// # Errors
///
/// If its provenance cannot be read or does not parse.
pub(crate) fn baseline_of(p: &Profile, s: &Scenario) -> std::io::Result<Option<Dropped>> {
    baseline_at(&s.fixture(p.source))
}

fn baseline_at(fixture: &Path) -> std::io::Result<Option<Dropped>> {
    let path = crate::harness::sources_root()
        .join(fixture)
        .join(PROVENANCE);
    Ok(Provenance::read_if_any(&path)?.map(|p| p.dropped().clone()))
}

/// Each `(pointer, value)` a raw unit holds at one of `at`'s pointers that its
/// kept unit does not: what the strip blanked there, [`prune_unread`] aside.
fn blanked(
    named: &BTreeSet<String>,
    at: &BTreeMap<String, BTreeSet<String>>,
    pairs: &[Pair],
) -> BTreeSet<(String, String)> {
    let mut out = BTreeSet::new();
    for (raw, kept) in pairs {
        for (r, k) in raw.iter().zip(kept) {
            let kept = string_set(k);
            let mut judged = r.clone();
            prune_unread(named, at, &mut judged, k, "");
            out.extend(
                string_set(&judged)
                    .into_iter()
                    .filter(|leaf| at.contains_key(&leaf.0) && !kept.contains(leaf)),
            );
        }
    }
    out
}

/// Take out of `v` each container no decoder reads for its enclosing object's
/// discriminators: none holds a value a decoder names, and `kept`, `v` as the
/// strip keeps it, holds nothing there. Only those discriminators are judged:
/// Claude Code's `api-request-blob` can hold a copy of a `user` line's
/// `tool_result`. codex's `session_meta`, a type its decoders never name, holds
/// a `payload` they read.
fn prune_unread(
    named: &BTreeSet<String>,
    at: &BTreeMap<String, BTreeSet<String>>,
    v: &mut Value,
    kept: &Value,
    here: &str,
) {
    match v {
        Value::Object(m) => {
            let discriminators: Vec<&str> = m
                .iter()
                .filter(|(k, _)| at.contains_key(&child_pointer(here, k)))
                .filter_map(|(_, x)| x.as_str())
                .collect();
            if !discriminators.is_empty() && !discriminators.iter().any(|d| named.contains(*d)) {
                m.retain(|k, x| {
                    !(x.is_object() || x.is_array()) || kept.get(k).and_then(blank_of).is_some()
                });
            }
            for (k, x) in m {
                let kept = kept.get(k).unwrap_or(&Value::Null);
                prune_unread(named, at, x, kept, &child_pointer(here, k));
            }
        }
        Value::Array(a) => {
            for (i, x) in a.iter_mut().enumerate() {
                let kept = kept.get(i).unwrap_or(&Value::Null);
                prune_unread(named, at, x, kept, &format!("{here}/*"));
            }
        }
        _ => {}
    }
}

/// Each pointer where `pairs` keep a string no decoder names: text a decoder
/// shows, not a type it dispatches on, so no discriminator.
fn shown_at(named: &BTreeSet<String>, pairs: &[Pair]) -> BTreeSet<String> {
    pairs
        .iter()
        .flat_map(|(_, kept)| kept)
        .flat_map(string_set)
        .filter(|(_, s)| !s.is_empty() && !named.contains(s))
        .map(|(p, _)| p)
        .collect()
}

fn string_set(v: &Value) -> BTreeSet<(String, String)> {
    let mut out = BTreeSet::new();
    string_leaves(v, "", &mut out);
    out
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// copilot dispatches on `/type`: `tool.execution_start` is a literal of
    /// its decoder, and `assistant.turn_start` one it drops.
    fn copilot_run() -> Pair {
        let raw = vec![
            json!({"type": "tool.execution_start", "data": {"toolName": "zz-custom"}}),
            json!({"type": "assistant.turn_start", "data": {"turnId": "t1"}}),
        ];
        let kept = vec![
            json!({"type": "tool.execution_start", "data": {"toolName": "zz-custom"}}),
            json!({}),
        ];
        (raw, kept)
    }

    #[test]
    fn a_type_the_strip_blanked_at_a_named_pointer_is_dropped() {
        let d = Dropped::of("copilot", &[copilot_run()]).expect("parse");
        assert_eq!(
            d.at.get("/type"),
            Some(&BTreeSet::from(["assistant.turn_start".to_owned()]))
        );
        assert!(
            !d.at.contains_key("/data/toolName"),
            "a pointer holding only values no decoder names is no discriminator: {d:?}"
        );
    }

    #[test]
    fn a_type_kept_blank_for_another_field_is_dropped_too() {
        let raw = vec![
            json!({"type": "tool.execution_start"}),
            json!({"type": "assistant.turn_start", "cwd": "/w"}),
        ];
        let kept = vec![
            json!({"type": "tool.execution_start"}),
            json!({"type": "", "cwd": "/w"}),
        ];
        let d = Dropped::of("copilot", &[(raw, kept)]).expect("parse");
        assert!(d.at["/type"].contains("assistant.turn_start"), "{d:?}");
    }

    /// claude-code decides on each content block's `type`
    /// (`claude_code.rs`' `tool_use` check), an array element's field.
    #[test]
    fn a_discriminator_inside_an_array_element_counts() {
        let raw =
            vec![json!({"message": {"content": [{"type": "tool_use"}, {"type": "thinking"}]}})];
        let kept = vec![json!({"message": {"content": [{"type": "tool_use"}, {"type": ""}]}})];
        let d = Dropped::of("claude-code", &[(raw, kept)]).expect("parse");
        assert!(
            d.at["/message/content/*/type"].contains("thinking"),
            "{d:?}"
        );
    }

    /// A pointer that holds a tool's name, `spawn_subagent` a literal of grok's
    /// decoder, and display text: text it shows, not a type it dispatches on.
    #[test]
    fn a_pointer_that_keeps_text_no_decoder_names_is_no_discriminator() {
        let titled = |title| json!({"params": {"update": {"title": title}}});
        let raw = vec![
            titled("spawn_subagent"),
            titled("read_file"),
            titled("Read `NOTE.txt`"),
        ];
        let kept = vec![titled("spawn_subagent"), titled("read_file"), titled("")];
        let pairs = [(raw, kept)];
        let d = Dropped::of("grok", &pairs).expect("parse");
        assert!(!d.at.contains_key("/params/update/title"), "{d:?}");
        let recorded = Dropped {
            at: BTreeMap::from([("/params/update/title".to_owned(), BTreeSet::new())]),
        };
        assert_eq!(
            recorded.new_in("grok", &pairs).expect("parse"),
            BTreeSet::new()
        );
    }

    #[test]
    fn a_run_is_new_only_where_its_recording_did_not_drop_the_value() {
        let d = Dropped::of("copilot", &[copilot_run()]).expect("parse");
        assert!(
            d.new_in("copilot", &[copilot_run()])
                .expect("parse")
                .is_empty()
        );
        let run = (
            vec![
                json!({"type": "assistant.reasoning_start"}),
                json!({"type": "x", "data": {"turnId": "t"}}),
            ],
            vec![json!({}), json!({})],
        );
        assert_eq!(
            d.new_in("copilot", &[run]).expect("parse"),
            BTreeSet::from([
                ("/type".to_owned(), "assistant.reasoning_start".to_owned()),
                ("/type".to_owned(), "x".to_owned()),
            ]),
            "only at the baseline's pointers: `/data/turnId` is none"
        );
    }

    /// `raw` pruned against `kept`, with omp's discriminators and two of its
    /// decoder's names.
    fn pruned(mut raw: Value, kept: Value) -> Value {
        let named = BTreeSet::from(["message", "assistant"].map(str::to_owned));
        let at = ["/type", "/customType", "/message/role", "/message/*/role"]
            .map(|p| (p.to_owned(), BTreeSet::new()));
        prune_unread(&named, &BTreeMap::from(at), &mut raw, &kept, "");
        raw
    }

    #[test]
    fn a_named_type_is_judged_inside_whatever_another_beside_it_holds() {
        let read = json!({"type": "message", "customType": "zz", "message": {"id": "m"}});
        assert_eq!(pruned(read.clone(), Value::Null), read);
        assert_eq!(
            pruned(
                json!({"type": "yy", "customType": "zz", "message": {"id": "m"}}),
                Value::Null
            ),
            json!({"type": "yy", "customType": "zz"})
        );
        let untyped = json!({"message": {"id": "m"}});
        assert_eq!(pruned(untyped.clone(), Value::Null), untyped);
    }

    #[test]
    fn an_unnamed_type_is_pruned_at_any_depth() {
        let line = |message| json!({"type": "message", "message": message});
        let message = |role| json!({"role": role, "content": [{"type": "zz"}]});
        let bare = json!({"role": "user"});
        assert_eq!(
            pruned(line(message("user")), Value::Null),
            line(bare.clone())
        );
        let assistant = line(message("assistant"));
        assert_eq!(pruned(assistant.clone(), Value::Null), assistant);
        assert_eq!(
            pruned(line(json!([message("user")])), Value::Null),
            line(json!([bare]))
        );
    }

    /// A read found anywhere in a branch keeps it judged, below an array too.
    #[test]
    fn a_branch_the_strip_kept_is_judged_whatever_its_objects_type() {
        let raw = json!({"type": "session_meta", "payload": {"cwd": "/w", "x": [{"y": "z"}]}});
        assert_eq!(
            pruned(raw.clone(), json!({"type": "", "payload": {"cwd": "/w"}})),
            raw
        );
        assert_eq!(
            pruned(raw, json!({"type": "", "payload": {}})),
            json!({"type": "session_meta"})
        );
        let user = json!({"type": "message", "message": [{"role": "user", "content": ["c"]}]});
        assert_eq!(pruned(user.clone(), user.clone()), user);
    }

    #[test]
    fn a_scenario_not_yet_recorded_has_no_baseline() {
        assert_eq!(
            baseline_at(Path::new("copilot/fixtures/never-recorded-hermetic"))
                .expect("a missing record is no error"),
            None
        );
    }
}
