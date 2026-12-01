// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
//! What the user actually typed in a Codex user message (`CodexRolloutReducer.userVisiblePromptSegment`): Codex, and especially the
//! desktop app, wraps prompts in context blocks, attachment lists and plugin lists that are not the prompt. The rollout reader (in
//! `waitplay-hooks`) and the session records (`CodexSessionMetadata::sanitized_prompts`) both go through it.

use serde_json::Value;

/// The part of `t` that is the user's own prompt; `None` when `t` is only context.
pub fn user_visible_prompt_segment(t: &str) -> Option<String> {
    let trimmed = t.trim();
    if trimmed.is_empty() {
        return None;
    }
    // the request after the last marker
    let marker = ["## My request for Codex:", "## My request:"].iter().filter_map(|m| trimmed.rfind(m).map(|i| (i, m.len()))).max_by_key(|(i, _)| *i);
    if let Some((i, len)) = marker {
        let request = trimmed[i + len..].trim();
        return if request.is_empty() { None } else { Some(request.to_string()) };
    }
    // Desktop context messages are transport metadata. If a context block and a real prompt share one text item, keep the prompt after it.
    if trimmed.starts_with("<external_codex_apps_") || trimmed.starts_with("<in-app-browser-context") {
        if let Some(open_end) = trimmed.find('>') {
            let tag = trimmed[1..open_end].split_whitespace().next().unwrap_or("");
            if let Some(end) = trimmed.find(&format!("</{}>", tag)) {
                return user_visible_prompt_segment(&trimmed[end + tag.len() + 3..]);
            }
        }
    }
    let reply_tag = "send_user_message_question_reply";
    if trimmed.starts_with(&format!("<{}>", reply_tag)) {
        if let Some(end) = trimmed.find(&format!("</{}>", reply_tag)) {
            let start = reply_tag.len() + 2;
            if start <= end {
                if let Ok(Value::Array(replies)) = serde_json::from_str::<Value>(&trimmed[start..end]) {
                    let answers: Vec<String> = replies
                        .iter()
                        .filter_map(|r| r.get("answer").and_then(Value::as_str))
                        .map(|a| a.trim().to_string())
                        .filter(|a| !a.is_empty())
                        .collect();
                    return if answers.is_empty() { None } else { Some(answers.join("; ")) };
                }
            }
        }
    }
    if is_injected_prompt_block(trimmed) {
        None
    } else {
        Some(trimmed.to_string())
    }
}

pub fn is_injected_prompt_block(t: &str) -> bool {
    let t = t.trim();
    t.starts_with("<recommended_plugins>")
        || t.starts_with("<external_codex_apps_")
        || t.starts_with("<in-app-browser-context")
        || t.starts_with("<send_user_message_question_reply>")
        || t.starts_with("# AGENTS.md instructions")
        || t.starts_with("# Files mentioned by the user:")
        || t.starts_with("# Chrome tabs:")
        || t.starts_with("## Referenced chats with Codex:")
        || t.starts_with("<image name=")
        || t == "</image>"
        || t.starts_with("<environment_context>")
        || t.starts_with("<permissions instructions>")
        || t.starts_with("<collaboration_mode>")
        || t.starts_with("<skills_instructions>")
}
