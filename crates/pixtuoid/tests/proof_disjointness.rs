//! The §3 proof panel and the statusline's agent-activity ticker are two
//! agent-narration surfaces sharing one viewport on the amenities floor: a reused file name or
//! task phrase would read as the same event narrated twice.
//!
//! Runtime read of `site/...`, NOT `include_str!`: a published `.crate` tarball
//! has no sibling `site/` tree.

use std::path::PathBuf;

use pixtuoid_core::harness::repo_root;
use pixtuoid_core::source::AgentEvent;
use pixtuoid_core::source::claude_code::{SOURCE_NAME, decode_cc_line};

const STATUSLINE_PATH: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../site/src/components/Statusline.astro"
);

/// The session the proof clip types, as `gen-media.py`'s manifest names it.
fn proof_session() -> PathBuf {
    let root = repo_root();
    let manifest =
        std::fs::read_to_string(root.join("scripts/media.json")).expect("read media.json");
    let jobs: serde_json::Value = serde_json::from_str(&manifest).expect("media.json is JSON");
    let job = (jobs.as_array().expect("media.json is an array").iter())
        .find(|job| job["kind"] == "proof")
        .expect("media.json renders the proof clip");
    root.join(job["session"].as_str().expect("the proof job's session"))
}

/// What the proof panel types of the session: each prompt, and each call's
/// target as the decoder reads it.
fn session_visible_strings() -> Vec<String> {
    let path = proof_session();
    let transcript =
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));

    let mut out = Vec::new();
    for line in transcript.lines().filter(|l| !l.trim().is_empty()) {
        let v: serde_json::Value = serde_json::from_str(line)
            .unwrap_or_else(|e| panic!("bad json in {}: {e}", path.display()));
        if v["type"] == "user"
            && let Some(text) = v["message"]["content"].as_str()
        {
            out.push(text.to_string());
        }
        for ev in decode_cc_line(&path.to_string_lossy(), SOURCE_NAME, v) {
            if let AgentEvent::ToolUseStart {
                detail: Some(detail),
                ..
            } = ev
            {
                out.extend(detail.target().map(str::to_owned));
            }
        }
    }
    out
}

fn ticker_task_phrases() -> Vec<String> {
    let src = std::fs::read_to_string(STATUSLINE_PATH)
        .unwrap_or_else(|e| panic!("read {STATUSLINE_PATH}: {e}"));
    let start = src
        .find("const FALLBACK = [")
        .expect("Statusline.astro's `const FALLBACK = [` array moved or was renamed");
    let end = src[start..]
        .find("];")
        .expect("Statusline.astro's FALLBACK array has no closing `];`")
        + start;
    let block = &src[start..end];

    let mut out = Vec::new();
    let needle = "what: '";
    let mut cursor = 0;
    while let Some(rel) = block[cursor..].find(needle) {
        let after = cursor + rel + needle.len();
        let close = block[after..]
            .find('\'')
            .expect("unterminated FALLBACK `what` string literal");
        out.push(block[after..after + close].to_string());
        cursor = after + close;
    }
    out
}

#[test]
fn proof_session_story_is_disjoint_from_the_statusline_ticker_corpus() {
    let session_strings = session_visible_strings();
    assert!(
        session_strings.len() >= 4,
        "expected the task prompt + 3 tool targets, got {}: {session_strings:?} — \
         the proof session's shape changed",
        session_strings.len()
    );

    let ticker_phrases = ticker_task_phrases();
    assert!(
        ticker_phrases.len() >= 6,
        "expected at least 6 FALLBACK task phrases, parsed {}: {ticker_phrases:?} — \
         the extraction may have drifted from Statusline.astro's shape",
        ticker_phrases.len()
    );

    for session_str in &session_strings {
        for phrase in &ticker_phrases {
            assert!(
                !session_str.contains(phrase.as_str()) && !phrase.contains(session_str.as_str()),
                "proof session string {session_str:?} collides with the statusline \
                 ticker's FALLBACK phrase {phrase:?} — the two share a viewport on the amenities floor and must \
                 read as distinct events (STATUSLINE-COLLISION handoff, pick different session \
                 content)"
            );
        }
    }
}
