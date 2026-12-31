/// The first line of the codex transcript `uuid`.
pub(crate) fn codex_meta_line(uuid: &str, cwd: &str) -> serde_json::Value {
    serde_json::json!({
        "type": "session_meta",
        "payload": { "id": uuid, "cwd": cwd }
    })
}

/// Decodes to a call's `ToolUseStart`.
pub(crate) fn codex_work_line() -> serde_json::Value {
    serde_json::json!({
        "type": "response_item",
        "payload": { "type": "function_call", "name": "exec_command", "call_id": "c1" }
    })
}
