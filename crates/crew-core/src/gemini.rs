//! Gemini through `agy -p --output-format stream-json`: its `init`, `step_update` and `result`
//! lines as Crew's events.

use std::collections::HashMap;

use serde_json::{Value, json};

use crate::claude::parse::truncate;
use crate::event::{Event, PlanWindow, Spend, ToolKind};

/// What a refused call is called on its blocked call.
pub const NEEDS_APPROVAL: &str = "Needs approval";

pub const CANT_APPROVE_CALL: &str =
    "Gemini can't approve exactly this call. Ask the agent for another way, or switch it to Auto.";
pub const CANT_APPROVE: &str =
    "Gemini can't approve one exact command. Ask the agent for another way, or switch it to Auto.";

/// The plugin a run's MCP servers come in. agy names each server `<plugin>_<server>`.
pub const PLUGIN: &str = "crew";

/// Crew's own server in that plugin, which agy calls `crew_run`.
pub const CREW_SERVER: &str = "run";

const REFUSED: &str = "permission check failed";

/// Why a stopped call can't be retried on Gemini, or `None`. agy's allow rules match a command
/// by its first words, so one can't allow a command without the longer ones too.
pub fn cant_retry(tool: &str, input: &serde_json::Value) -> Option<&'static str> {
    match tool {
        "Bash" => Some(CANT_APPROVE),
        _ => crate::claude::cant_retry(tool).or_else(|| {
            // agy has no safety check that might let it through, so a call no rule matches
            // exactly is refused again.
            crate::claude::retry_rule(tool, input)
                .is_none()
                .then_some(CANT_APPROVE_CALL)
        }),
    }
}

/// The plan's windows from `agy usage`: one tab-separated row per model group, as
/// `<group>\t<Weekly|5-Hour> Limit Remaining\t<n>%\t<reset time>`. The most used group counts.
pub fn plan_windows(text: &str) -> Vec<PlanWindow> {
    let mut windows: Vec<PlanWindow> = Vec::new();
    for line in text.lines() {
        let cols: Vec<&str> = line.split('\t').map(str::trim).collect();
        let [_, name, left, resets, ..] = cols.as_slice() else {
            continue;
        };
        let name = name.to_ascii_lowercase();
        let minutes = if name.starts_with("weekly") {
            10080
        } else if name.starts_with("5-hour") || name.starts_with("5 hour") {
            300
        } else {
            continue;
        };
        let Some(left) = left.strip_suffix('%').and_then(|n| n.parse::<u8>().ok()) else {
            continue;
        };
        let window = PlanWindow {
            minutes,
            used_percent: 100u8.saturating_sub(left),
            resets_at_ms: chrono::DateTime::parse_from_rfc3339(resets)
                .ok()
                .map(|t| t.timestamp_millis()),
        };
        match windows.iter_mut().find(|w| w.minutes == minutes) {
            Some(w) if w.used_percent < window.used_percent => *w = window,
            Some(_) => {}
            None => windows.push(window),
        }
    }
    windows
}

#[derive(Default)]
pub struct GeminiStream {
    text: HashMap<u64, String>,
    calls: HashMap<u64, (String, Value)>,
    spend: Spend,
}

impl GeminiStream {
    /// Events for one line. A line Crew doesn't know gives `Raw`, for the caller to note.
    pub fn parse(&mut self, line: &str) -> Vec<Event> {
        if line.trim().is_empty() {
            return Vec::new();
        }
        let raw = || {
            vec![Event::Raw {
                line: line.to_string(),
            }]
        };
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            return raw();
        };
        match v.get("event").and_then(Value::as_str).unwrap_or("") {
            "init" => {
                let id = str_at(&v, "/conversation_id");
                if id.is_empty() {
                    return Vec::new();
                }
                vec![Event::SessionStarted {
                    session_id: id.to_string(),
                    model: str_at(&v, "/init/model").to_string(),
                    cwd: str_at(&v, "/init/cwd").to_string(),
                }]
            }
            "step_update" => match v.get("step_update") {
                Some(step) => self.step(step).unwrap_or_else(raw),
                None => raw(),
            },
            "result" => match v.get("result") {
                Some(result) => self.result(result),
                None => raw(),
            },
            _ => raw(),
        }
    }

    /// `None` for a step type Crew doesn't know.
    fn step(&mut self, step: &Value) -> Option<Vec<Event>> {
        let index = step.get("step_index").and_then(Value::as_u64).unwrap_or(0);
        let state = str_at(step, "/state");
        let mut events = Vec::new();
        if let Some(usage) = step.get("usage") {
            let spend = spend_of(usage);
            self.spend.add(&spend);
            events.push(Event::Usage {
                context_tokens: spend.input_total(),
                context_window: None,
                cache_ttl: None,
                at: None,
            });
        }
        match str_at(step, "/step_type") {
            "agent_response" => {
                let text = self.text.entry(index).or_default();
                text.push_str(str_at(step, "/text_delta"));
                if state != "ACTIVE" {
                    let text = self.text.remove(&index).unwrap_or_default();
                    let text = text.trim_end();
                    if !text.is_empty() {
                        events.insert(
                            0,
                            Event::Message {
                                text: text.to_string(),
                            },
                        );
                    }
                }
            }
            "tool" => {
                let id = index.to_string();
                let info = step.get("tool_info").cloned().unwrap_or(Value::Null);
                match state {
                    "ACTIVE" => {
                        let (name, input) = claude_tool(&info);
                        let target = ["file_path", "pattern", "command", "url"]
                            .iter()
                            .find_map(|k| input.get(*k).and_then(Value::as_str))
                            .map(str::to_string);
                        self.calls.insert(index, (name.clone(), input.clone()));
                        events.push(Event::ToolCall {
                            id,
                            kind: ToolKind::from_tool_name(&name),
                            name,
                            target,
                            input,
                        });
                    }
                    "ERROR" => {
                        let message = str_at(&info, "/error/message");
                        if message.contains(REFUSED) {
                            events.push(Event::ToolResult {
                                id,
                                is_error: true,
                                output: NEEDS_APPROVAL.to_string(),
                            });
                            if let Some((tool, input)) = self.calls.get(&index).cloned() {
                                events.push(Event::PermissionDenied {
                                    tool,
                                    input,
                                    reason: Some(NEEDS_APPROVAL.to_string()),
                                });
                            }
                        } else {
                            events.push(Event::ToolResult {
                                id,
                                is_error: true,
                                output: truncate(message.to_string()),
                            });
                        }
                    }
                    _ => events.push(Event::ToolResult {
                        id,
                        is_error: false,
                        output: truncate(str_at(&info, "/output").to_string()),
                    }),
                }
            }
            "user_input" | "system_message" => {}
            _ => return None,
        }
        Some(events)
    }

    fn result(&mut self, result: &Value) -> Vec<Event> {
        let mut events = Vec::new();
        // On a resumed conversation `usage` counts the earlier runs too, so the steps' own add up.
        let spend = if self.spend.is_empty() {
            result.get("usage").map(spend_of).unwrap_or_default()
        } else {
            self.spend
        };
        if !spend.is_empty() {
            events.push(Event::Spend { spend });
        }
        let ok = str_at(result, "/status") == "SUCCESS";
        let error = str_at(result, "/error");
        if !ok && !error.is_empty() {
            events.push(Event::Error {
                message: error.to_string(),
            });
        }
        let seconds = result
            .get("duration_seconds")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        events.push(Event::TurnEnd {
            ok,
            summary: str_at(result, "/response").trim_end().to_string(),
            duration_ms: (seconds * 1000.0).round() as u64,
            num_turns: result
                .get("num_turns")
                .and_then(Value::as_u64)
                .map_or(0, |n| u32::try_from(n).unwrap_or(u32::MAX)),
        });
        events
    }
}

fn str_at<'a>(v: &'a Value, pointer: &str) -> &'a str {
    v.pointer(pointer).and_then(Value::as_str).unwrap_or("")
}

/// agy's `input_tokens` leave out what it read from cache.
fn spend_of(usage: &Value) -> Spend {
    let n = |k: &str| usage.get(k).and_then(Value::as_u64).unwrap_or(0);
    Spend {
        input_tokens: n("input_tokens"),
        output_tokens: n("output_tokens") + n("thinking_tokens"),
        cache_read_tokens: n("cache_read_tokens"),
        cache_write_tokens: 0,
        cost_micros: None,
    }
}

/// An agy tool call as Claude Code's tool and input keys, so Crew shows and allows it the same way.
fn claude_tool(info: &Value) -> (String, Value) {
    let name = str_at(info, "/name");
    let params = info.get("parameters").cloned().unwrap_or(json!({}));
    let param = |k: &str| params.get(k).cloned();
    let path = [
        "AbsolutePath",
        "TargetFile",
        "File",
        "DirectoryPath",
        "SearchPath",
        "SearchDirectory",
    ]
    .iter()
    .find_map(|k| params.get(*k).and_then(Value::as_str))
    .map(str::to_string);
    let with = |key: &str, value: Option<Value>| {
        let mut input = params.clone();
        if let (Some(value), Some(map)) = (value, input.as_object_mut()) {
            map.entry(key).or_insert(value);
        }
        input
    };
    let path_input = || with("file_path", path.clone().map(Value::from));
    match name {
        "run_command" => ("Bash".into(), with("command", param("CommandLine"))),
        "view_file" => ("Read".into(), path_input()),
        "write_to_file" => ("Write".into(), path_input()),
        "replace_file_content" | "multi_replace_file_content" | "sed_file" => {
            ("Edit".into(), path_input())
        }
        "grep_search" => ("Grep".into(), with("pattern", param("Query"))),
        "find_by_name" => ("Glob".into(), with("pattern", param("Pattern"))),
        "list_dir" => ("LS".into(), path_input()),
        "read_url_content" => ("WebFetch".into(), with("url", param("Url"))),
        "search_web" => ("WebSearch".into(), with("query", param("Query"))),
        "call_mcp_tool" => {
            let server = str_at(&params, "/ServerName");
            let tool = str_at(&params, "/ToolName");
            let args = params.get("Arguments").cloned().unwrap_or(json!({}));
            (format!("mcp__{}__{tool}", server_name(server)), args)
        }
        _ => (name.to_string(), params),
    }
}

/// A server of Crew's plugin by the name Crew knows it by.
fn server_name(server: &str) -> &str {
    let crew = server
        .strip_prefix(PLUGIN)
        .and_then(|rest| rest.strip_prefix('_'));
    match crew {
        Some(CREW_SERVER) => "crew_run",
        Some(kept) => kept,
        None => server,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn events(lines: &[&str]) -> Vec<Event> {
        let mut p = GeminiStream::default();
        lines.iter().flat_map(|l| p.parse(l)).collect()
    }

    fn step(v: Value) -> String {
        json!({"event": "step_update", "step_update": v}).to_string()
    }

    #[test]
    fn text_deltas_make_one_message() {
        let got = events(&[
            &step(
                json!({"step_index":1,"state":"ACTIVE","step_type":"agent_response","text_delta":"The "}),
            ),
            &step(
                json!({"step_index":1,"state":"DONE","step_type":"agent_response","text_delta":"end\n"}),
            ),
        ]);
        assert_eq!(
            got,
            [Event::Message {
                text: "The end".into()
            }]
        );
    }

    #[test]
    fn tools_become_claudes() {
        let call = |name: &str, params: Value| {
            let got = events(&[&step(
                json!({"step_index":2,"state":"ACTIVE","step_type":"tool","tool_info":{"name":name,"parameters":params}}),
            )]);
            match &got[0] {
                Event::ToolCall {
                    name,
                    target,
                    input,
                    ..
                } => (name.clone(), target.clone(), input.clone()),
                other => panic!("{other:?}"),
            }
        };
        let (name, target, _) = call("run_command", json!({"CommandLine":"ls -la"}));
        assert_eq!((name.as_str(), target.as_deref()), ("Bash", Some("ls -la")));
        let (name, target, _) = call("view_file", json!({"AbsolutePath":"/w/a.txt"}));
        assert_eq!(
            (name.as_str(), target.as_deref()),
            ("Read", Some("/w/a.txt"))
        );
        let (name, _, input) = call(
            "call_mcp_tool",
            json!({"ServerName":"crew_run","ToolName":"report","Arguments":{"text":"done"}}),
        );
        assert_eq!(name, "mcp__crew_run__report");
        assert_eq!(input, json!({"text":"done"}));
        let (name, ..) = call(
            "call_mcp_tool",
            json!({"ServerName":"crew_linear","ToolName":"list","Arguments":{}}),
        );
        assert_eq!(name, "mcp__linear__list");
        let (name, ..) = call("generate_image", json!({}));
        assert_eq!(name, "generate_image");
    }

    #[test]
    fn a_refusal_is_a_blocked_call() {
        let got = events(&[
            &step(
                json!({"step_index":2,"state":"ACTIVE","step_type":"tool","tool_info":{"name":"run_command","parameters":{"CommandLine":"ls -la"}}}),
            ),
            &step(
                json!({"step_index":2,"state":"ERROR","step_type":"tool","tool_info":{"name":"run_command","parameters":{"CommandLine":"ls -la"},"error":{"message":"permission check failed for unsandboxed \"ls -la\": user denied permission"}}}),
            ),
        ]);
        assert_eq!(
            got[1..],
            [
                Event::ToolResult {
                    id: "2".into(),
                    is_error: true,
                    output: NEEDS_APPROVAL.into()
                },
                Event::PermissionDenied {
                    tool: "Bash".into(),
                    input: json!({"CommandLine":"ls -la","command":"ls -la"}),
                    reason: Some(NEEDS_APPROVAL.into()),
                }
            ]
        );
    }

    #[test]
    fn spend_adds_up_the_steps() {
        let got = events(&[
            &step(
                json!({"step_index":1,"state":"DONE","step_type":"agent_response","usage":{"input_tokens":10,"output_tokens":2,"thinking_tokens":1,"cache_read_tokens":5}}),
            ),
            &step(
                json!({"step_index":3,"state":"DONE","step_type":"agent_response","usage":{"input_tokens":20,"output_tokens":3,"cache_read_tokens":0}}),
            ),
            &json!({"event":"result","result":{"status":"SUCCESS","response":"ok","duration_seconds":1.5,"num_turns":2,"usage":{"input_tokens":999}}}).to_string(),
        ]);
        let spend = got.iter().find_map(|e| match e {
            Event::Spend { spend } => Some(*spend),
            _ => None,
        });
        assert_eq!(
            spend,
            Some(Spend {
                input_tokens: 30,
                output_tokens: 6,
                cache_read_tokens: 5,
                ..Spend::default()
            })
        );
        assert_eq!(
            got.last(),
            Some(&Event::TurnEnd {
                ok: true,
                summary: "ok".into(),
                duration_ms: 1500,
                num_turns: 2
            })
        );
    }

    #[test]
    fn an_unknown_line_is_raw() {
        let got = events(&[
            r#"{"event":"surprise"}"#,
            &step(json!({"step_type":"planner"})),
        ]);
        assert!(got.iter().all(|e| matches!(e, Event::Raw { .. })));
        assert_eq!(got.len(), 2);
    }

    #[test]
    fn plan_windows_read_agy_usage() {
        let text = "Gemini Models\tWeekly Limit Remaining\t98%\t2026-12-24T08:42:55Z\n\
                    Other Models\tWeekly Limit Remaining\t40%\t2026-12-24T08:42:55Z\n\
                    Gemini Models\t5-Hour Limit Remaining\t100%\t2026-12-17T23:00:00Z\n\
                    not a row\n";
        assert_eq!(
            plan_windows(text),
            [
                PlanWindow {
                    minutes: 10080,
                    used_percent: 60,
                    resets_at_ms: Some(1_798_101_775_000),
                },
                PlanWindow {
                    minutes: 300,
                    used_percent: 0,
                    resets_at_ms: Some(1_797_548_400_000),
                },
            ]
        );
        assert!(plan_windows("").is_empty());
    }

    #[test]
    fn only_shell_commands_cant_be_retried() {
        assert_eq!(
            cant_retry("Bash", &json!({"command": "ls"})),
            Some(CANT_APPROVE)
        );
        assert_eq!(cant_retry("Edit", &json!({"file_path": "a.rs"})), None);
    }
}
