//! What differs between the agents that run `memoryos hook`. Claude Code, Codex, OpenCode's plugin,
//! Pi and AgentOS send Claude Code's stdin JSON and read its output, so for them nothing here changes the
//! text. agy (Antigravity CLI) sends camelCase fields and reads JSON only, so its input is rewritten
//! into Claude Code's form before the hook runs and its output after, and the hook logic in
//! [`crate::hook`] stays the same for every agent.
//!
//! agy's forms, from the hooks guide built into agy 1.5.18: every event sends `conversationId`,
//! `workspacePaths`, `cwd`, `transcriptPath` and `lastUserInput`, and Stop adds `fullyIdle` and
//! `continuationActive`. SessionStart and PreInvocation add text with
//! `{"injectSteps":[{"systemMessage":{"systemMessage":"..."}}]}` (the inner object is required),
//! and Stop continues the turn with `{"decision":"continue","reason"}`.

use std::fs;

use serde::Deserialize;
use serde_json::{json, Value};

use crate::capture::Transcript;
use crate::config::{self, Env};
use crate::files::write_atomic;
use crate::install::Agent;
use crate::turns::hashed;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Event {
    SessionStart,
    Prompt,
    Stop,
    Capture,
}

/// The transcript format the agent's `transcript_path` points at.
pub(crate) fn transcript(agent: Agent) -> Transcript {
    match agent {
        Agent::Codex => Transcript::Codex,
        Agent::Agy => Transcript::Agy,
        Agent::ClaudeCode | Agent::Opencode | Agent::Pi | Agent::Agentos => Transcript::Claude,
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AgyInput {
    conversation_id: Option<String>,
    cwd: Option<String>,
    #[serde(default)]
    workspace_paths: Vec<String>,
    transcript_path: Option<String>,
    last_user_input: Option<String>,
    fully_idle: Option<bool>,
    /// Documented as true while the agent does work a Stop hook asked for in this turn, but agy
    /// 1.5.18 sends false then too. `executionNum` counts those continuations, so either one marks
    /// a turn the stop hook already continued.
    #[serde(default)]
    continuation_active: bool,
    #[serde(default)]
    execution_num: u64,
}

/// The hook's stdin in Claude Code's form, or `None` when the hook has nothing to do for this
/// event.
pub(crate) fn input(
    agent: Agent,
    event: Event,
    raw: &str,
    env: Env<'_>,
) -> Result<Option<String>, String> {
    if agent != Agent::Agy {
        return Ok(Some(raw.to_owned()));
    }
    let host: AgyInput = if raw.trim().is_empty() {
        AgyInput::default()
    } else {
        serde_json::from_str(raw).map_err(|e| format!("stdin is not agy's hook JSON: {e}"))?
    };
    // Stop also fires while subagents or background tasks still run. Only the end of the turn
    // counts.
    if event == Event::Stop && host.fully_idle == Some(false) {
        return Ok(None);
    }
    let prompt = host.last_user_input.as_deref().map(user_request);
    // PreInvocation runs before every model call of a turn, with the same last input each time.
    if event == Event::Prompt {
        let Some(session) = host.conversation_id.as_deref().filter(|id| !id.is_empty()) else {
            return Ok(Some(claude_form(&host, prompt)));
        };
        if !new_prompt(env, session, prompt.as_deref().unwrap_or_default())? {
            return Ok(None);
        }
    }
    Ok(Some(claude_form(&host, prompt)))
}

fn claude_form(host: &AgyInput, prompt: Option<String>) -> String {
    json!({
        "session_id": host.conversation_id,
        "cwd": host
            .cwd
            .as_deref()
            .filter(|cwd| !cwd.is_empty())
            .or(host.workspace_paths.first().map(String::as_str)),
        "transcript_path": host.transcript_path,
        "prompt": prompt,
        "stop_hook_active": host.continuation_active || host.execution_num > 0,
    })
    .to_string()
}

/// True the first time this conversation's hook sees `prompt`, which it then remembers.
fn new_prompt(env: Env<'_>, session: &str, prompt: &str) -> Result<bool, String> {
    let dir = config::state_dir(env)?;
    let file = dir.join(format!("{}.agy-prompt", hashed(session)));
    let digest = hashed(prompt);
    if fs::read_to_string(&file).is_ok_and(|seen| seen == digest) {
        return Ok(false);
    }
    write_atomic(&file, digest.as_bytes(), None)?;
    Ok(true)
}

/// agy wraps what the user typed in `<USER_REQUEST>` and appends metadata blocks after it.
pub(crate) fn user_request(text: &str) -> String {
    const OPEN: &str = "<USER_REQUEST>";
    const CLOSE: &str = "</USER_REQUEST>";
    match text.find(OPEN) {
        Some(start) => {
            let body = &text[start + OPEN.len()..];
            body[..body.find(CLOSE).unwrap_or(body.len())]
                .trim()
                .to_owned()
        }
        None => text.trim().to_owned(),
    }
}

/// The hook's output in the agent's form. Empty output stays empty.
pub(crate) fn output(agent: Agent, event: Event, text: Option<String>) -> Option<String> {
    let text = text.filter(|text| !text.trim().is_empty())?;
    if agent != Agent::Agy {
        return Some(text);
    }
    match event {
        Event::SessionStart | Event::Prompt => Some(format!(
            "{}\n",
            json!({"injectSteps": [{"systemMessage": {"systemMessage": text}}]})
        )),
        Event::Stop => {
            let decision: Value = serde_json::from_str(&text).ok()?;
            let reason = decision.get("reason")?.as_str()?;
            Some(format!(
                "{}\n",
                json!({"decision": "continue", "reason": reason})
            ))
        }
        Event::Capture => None,
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    fn env_at(home: &Path) -> impl Fn(&str) -> Option<String> {
        let home = home.display().to_string();
        move |name| (name == "HOME").then(|| home.clone())
    }

    fn agy(fields: Value) -> String {
        fields.to_string()
    }

    #[test]
    fn other_agents_pass_through_unchanged() {
        let dir = tempfile::tempdir().expect("dir");
        let env = env_at(dir.path());
        for agent in [
            Agent::ClaudeCode,
            Agent::Codex,
            Agent::Opencode,
            Agent::Pi,
            Agent::Agentos,
        ] {
            let raw = r#"{"session_id":"s","prompt":"hi"}"#;
            assert_eq!(
                input(agent, Event::Prompt, raw, &env).expect("ok"),
                Some(raw.to_owned())
            );
            assert_eq!(
                output(agent, Event::Stop, Some("text".into())),
                Some("text".to_owned())
            );
        }
    }

    #[test]
    fn agy_input_becomes_claude_form() {
        let dir = tempfile::tempdir().expect("dir");
        let raw = agy(json!({
            "conversationId": "c1",
            "workspacePaths": ["/w", "/other"],
            "transcriptPath": "/t.jsonl",
            "lastUserInput": "<USER_REQUEST>\nmy name is Ada\n</USER_REQUEST>\n<ADDITIONAL_METADATA>x</ADDITIONAL_METADATA>",
        }));
        let out = input(Agent::Agy, Event::SessionStart, &raw, &env_at(dir.path()))
            .expect("ok")
            .expect("some");
        let value: Value = serde_json::from_str(&out).expect("json");
        assert_eq!(
            value,
            json!({
                "session_id": "c1",
                "cwd": "/w",
                "transcript_path": "/t.jsonl",
                "prompt": "my name is Ada",
                "stop_hook_active": false,
            })
        );
    }

    #[test]
    fn agy_cwd_wins_over_workspace_and_continuation_is_the_stop_flag() {
        let dir = tempfile::tempdir().expect("dir");
        let raw = agy(json!({
            "conversationId": "c",
            "cwd": "/here",
            "workspacePaths": ["/w"],
            "fullyIdle": true,
            "continuationActive": true,
        }));
        let out = input(Agent::Agy, Event::Stop, &raw, &env_at(dir.path()))
            .expect("ok")
            .expect("some");
        let value: Value = serde_json::from_str(&out).expect("json");
        assert_eq!(value["cwd"], "/here");
        assert_eq!(value["stop_hook_active"], true);
    }

    #[test]
    fn agy_stop_after_a_continuation_is_active_even_when_the_flag_says_not() {
        let dir = tempfile::tempdir().expect("dir");
        let env = env_at(dir.path());
        let flag = |raw: Value| {
            let out = input(Agent::Agy, Event::Stop, &raw.to_string(), &env)
                .expect("ok")
                .expect("some");
            serde_json::from_str::<Value>(&out).expect("json")["stop_hook_active"].clone()
        };
        // What agy 1.5.18 sent on the stop after a continued turn.
        let continued = json!({"conversationId": "c", "fullyIdle": true,
            "continuationActive": false, "executionNum": 1});
        assert_eq!(flag(continued), true);
        let first = json!({"conversationId": "c", "fullyIdle": true,
            "continuationActive": false, "executionNum": 0});
        assert_eq!(flag(first), false);
    }

    #[test]
    fn agy_prompt_runs_once_per_user_input() {
        let dir = tempfile::tempdir().expect("dir");
        let env = env_at(dir.path());
        let first = agy(json!({"conversationId": "c", "lastUserInput": "one two three"}));
        let second = agy(json!({"conversationId": "c", "lastUserInput": "four five six"}));
        assert!(input(Agent::Agy, Event::Prompt, &first, &env)
            .expect("ok")
            .is_some());
        assert!(input(Agent::Agy, Event::Prompt, &first, &env)
            .expect("ok")
            .is_none());
        assert!(input(Agent::Agy, Event::Prompt, &second, &env)
            .expect("ok")
            .is_some());
        let other = agy(json!({"conversationId": "d", "lastUserInput": "one two three"}));
        assert!(input(Agent::Agy, Event::Prompt, &other, &env)
            .expect("ok")
            .is_some());
    }

    #[test]
    fn agy_stop_waits_for_fully_idle() {
        let dir = tempfile::tempdir().expect("dir");
        let env = env_at(dir.path());
        let busy = agy(json!({"conversationId": "c", "fullyIdle": false}));
        let idle = agy(json!({"conversationId": "c", "fullyIdle": true}));
        assert!(input(Agent::Agy, Event::Stop, &busy, &env)
            .expect("ok")
            .is_none());
        assert!(input(Agent::Agy, Event::Stop, &idle, &env)
            .expect("ok")
            .is_some());
    }

    #[test]
    fn agy_rejects_input_that_is_not_json() {
        let dir = tempfile::tempdir().expect("dir");
        assert!(input(Agent::Agy, Event::Prompt, "nope", &env_at(dir.path())).is_err());
    }

    #[test]
    fn agy_output_is_json() {
        let start = output(Agent::Agy, Event::SessionStart, Some("memories".into())).expect("some");
        assert_eq!(
            serde_json::from_str::<Value>(&start).expect("json"),
            json!({"injectSteps": [{"systemMessage": {"systemMessage": "memories"}}]})
        );
        let stop = output(
            Agent::Agy,
            Event::Stop,
            Some(r#"{"decision":"block","reason":"save now"}"#.into()),
        )
        .expect("some");
        assert_eq!(
            serde_json::from_str::<Value>(&stop).expect("json"),
            json!({"decision": "continue", "reason": "save now"})
        );
        assert_eq!(output(Agent::Agy, Event::Prompt, Some("  \n".into())), None);
        assert_eq!(output(Agent::Agy, Event::Prompt, None), None);
    }

    #[test]
    fn user_request_without_wrapper_is_the_text() {
        assert_eq!(user_request("  plain  "), "plain");
        assert_eq!(user_request("<USER_REQUEST>open"), "open");
    }
}
