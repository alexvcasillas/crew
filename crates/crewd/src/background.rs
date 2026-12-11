//! Background tasks still running when a Claude run's turn ended. They
//! stop with the run. Monitor watches are left out: they are meant to run
//! until the session ends.

use std::collections::{HashMap, HashSet};

use serde_json::Value;

#[derive(Default)]
pub(crate) struct Background {
    /// Id and description.
    running: Vec<(String, String)>,
    /// Running at the last turn end, less any that finished by themselves.
    at_end: Vec<(String, String)>,
    /// Task id to the id of the tool call that started it.
    started_by: HashMap<String, String>,
    monitor_calls: HashSet<String>,
}

impl Background {
    pub(crate) fn line(&mut self, line: &str) {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            return;
        };
        if v.get("type").and_then(Value::as_str) != Some("system") {
            return;
        }
        match v.get("subtype").and_then(Value::as_str) {
            Some("background_tasks_changed") => {
                let tasks = v.get("tasks").and_then(Value::as_array);
                self.running = tasks
                    .into_iter()
                    .flatten()
                    .filter_map(|t| {
                        let id = t.get("task_id")?.as_str()?.to_string();
                        let what = t.get("description").and_then(Value::as_str);
                        let what = what.map(short).filter(|d| !d.is_empty());
                        Some((id.clone(), what.unwrap_or(id)))
                    })
                    .collect();
            }
            Some("task_started") => {
                if let (Some(task), Some(call)) = (
                    v.get("task_id").and_then(Value::as_str),
                    v.get("tool_use_id").and_then(Value::as_str),
                ) {
                    self.started_by.insert(task.to_string(), call.to_string());
                }
            }
            // "stopped" is the run ending it.
            Some("task_notification")
                if !matches!(
                    v.get("status").and_then(Value::as_str),
                    Some("stopped" | "killed")
                ) =>
            {
                let id = v.get("task_id").and_then(Value::as_str);
                self.at_end.retain(|(t, _)| Some(t.as_str()) != id);
            }
            _ => {}
        }
    }

    pub(crate) fn tool_call(&mut self, id: &str, name: &str) {
        if name == "Monitor" {
            self.monitor_calls.insert(id.to_string());
        }
    }

    pub(crate) fn turn_ended(&mut self) {
        self.at_end = self.running.clone();
    }

    pub(crate) fn note(&self, name: &str) -> Option<String> {
        let left: Vec<&str> = self
            .at_end
            .iter()
            .filter(|(task, _)| {
                !self
                    .started_by
                    .get(task)
                    .is_some_and(|call| self.monitor_calls.contains(call))
            })
            .map(|(_, what)| what.as_str())
            .collect();
        let names = left.join(", ");
        match left.len() {
            0 => None,
            1 => Some(format!(
                "{name} ended with 1 background task still running: {names}. It stopped with the run."
            )),
            n => Some(format!(
                "{name} ended with {n} background tasks still running: {names}. They stopped with the run."
            )),
        }
    }
}

/// A Bash call without a description is described by its whole command.
const MAX_DESCRIPTION: usize = 80;

/// The first line of `what`, cut on a word to [`MAX_DESCRIPTION`] chars.
fn short(what: &str) -> String {
    let line = what.lines().map(str::trim).find(|l| !l.is_empty());
    let line = line.unwrap_or_default();
    if line.chars().count() <= MAX_DESCRIPTION {
        return line.to_string();
    }
    let (end, next) = line.char_indices().nth(MAX_DESCRIPTION).unwrap_or_default();
    // A space right after the limit keeps the word before it whole.
    let head = &line[..end + next.len_utf8()];
    let cut = match head.rfind(' ') {
        Some(space) if space > 0 => &line[..space],
        _ => &line[..end],
    };
    format!("{}…", cut.trim_end())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cut_never_splits_a_character() {
        let what = "é".repeat(100);
        assert_eq!(short(&what), format!("{}…", "é".repeat(80)));
        let spaced = format!("{} {}", "日".repeat(80), "本".repeat(5));
        assert_eq!(short(&spaced), format!("{}…", "日".repeat(80)));
    }

    fn changed(tasks: &[(&str, &str)]) -> String {
        let tasks: Vec<Value> = tasks
            .iter()
            .map(|(id, what)| serde_json::json!({"task_id": id, "description": what}))
            .collect();
        serde_json::json!({"type": "system", "subtype": "background_tasks_changed", "tasks": tasks})
            .to_string()
    }

    fn finished(id: &str, status: &str) -> String {
        serde_json::json!({"type": "system", "subtype": "task_notification", "task_id": id, "status": status})
            .to_string()
    }

    fn started(task: &str, tool_use: &str) -> String {
        serde_json::json!({"type": "system", "subtype": "task_started", "task_id": task, "tool_use_id": tool_use, "is_backgrounded": true})
            .to_string()
    }

    #[test]
    fn a_monitor_watch_is_left_out_but_background_bash_and_agents_are_not() {
        let mut b = Background::default();
        b.tool_call("toolu_m", "Monitor");
        b.tool_call("toolu_b", "Bash");
        b.tool_call("toolu_a", "Agent");
        b.line(&started("m1", "toolu_m"));
        b.line(&started("b1", "toolu_b"));
        b.line(&started("a1", "toolu_a"));
        b.line(&changed(&[
            ("m1", "Telegram messages from Alex"),
            ("b1", "Run clippy"),
            ("a1", "Review the diff"),
        ]));
        b.turn_ended();
        assert_eq!(
            b.note("Sentinel").as_deref(),
            Some(
                "Sentinel ended with 2 background tasks still running: Run clippy, Review the diff. They stopped with the run."
            )
        );
    }

    #[test]
    fn only_monitor_watches_running_says_nothing() {
        let mut b = Background::default();
        b.line(&started("m1", "toolu_m"));
        b.line(&changed(&[("m1", "Telegram messages from Alex")]));
        b.tool_call("toolu_m", "Monitor");
        b.turn_ended();
        assert_eq!(b.note("Sentinel"), None);
    }

    #[test]
    fn a_long_command_shows_its_first_line_cut_on_a_word() {
        let mut b = Background::default();
        b.line(&changed(&[
            (
                "b1",
                "python3 - <<'EOF'\nimport json\nprint(json.dumps({}))\nEOF",
            ),
            (
                "b2",
                "until grep -q 'Finished release profile' target/build.log; do sleep 5; done && cargo test --workspace",
            ),
            ("b3", "averyveryveryveryveryveryveryveryveryveryveryveryveryveryveryveryveryverylongwordthatneverbreaks"),
        ]));
        b.turn_ended();
        assert_eq!(
            b.note("Forge").as_deref(),
            Some(
                "Forge ended with 3 background tasks still running: python3 - <<'EOF', until grep -q 'Finished release profile' target/build.log; do sleep 5; done &&…, averyveryveryveryveryveryveryveryveryveryveryveryveryveryveryveryveryverylongwor…. They stopped with the run."
            )
        );
    }

    #[test]
    fn nothing_running_at_the_end_says_nothing() {
        let mut b = Background::default();
        b.line(&changed(&[("b1", "Run clippy")]));
        b.line(&changed(&[]));
        b.turn_ended();
        assert_eq!(b.note("Sentinel"), None);
    }

    #[test]
    fn the_list_when_the_turn_ended_counts_not_the_one_after() {
        let mut b = Background::default();
        b.line(&changed(&[("b1", "Run clippy")]));
        b.turn_ended();
        b.line(&finished("b1", "stopped"));
        b.line(&changed(&[]));
        assert_eq!(
            b.note("Sentinel").as_deref(),
            Some(
                "Sentinel ended with 1 background task still running: Run clippy. It stopped with the run."
            )
        );
    }

    #[test]
    fn a_task_that_finished_by_itself_after_the_turn_is_left_out() {
        let mut b = Background::default();
        b.line(&changed(&[("b1", "Run clippy"), ("b2", "Run the tests")]));
        b.turn_ended();
        b.line(&finished("b1", "completed"));
        assert_eq!(
            b.note("Sentinel").as_deref(),
            Some(
                "Sentinel ended with 1 background task still running: Run the tests. It stopped with the run."
            )
        );
    }

    #[test]
    fn a_task_with_no_description_goes_by_its_id() {
        let mut b = Background::default();
        b.line(&changed(&[("b1", " ")]));
        b.line("not json");
        b.turn_ended();
        assert!(b.note("Forge").unwrap().contains("running: b1."));
    }
}
