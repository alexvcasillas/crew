//! Background tasks still running when a Claude run's turn ended. They
//! stop with the run.

use serde_json::Value;

#[derive(Default)]
pub(crate) struct Background {
    /// Id and description.
    running: Vec<(String, String)>,
    /// Running at the last turn end, less any that finished by themselves.
    at_end: Vec<(String, String)>,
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
                        let what = what.filter(|d| !d.trim().is_empty()).unwrap_or(&id);
                        Some((id.clone(), what.to_string()))
                    })
                    .collect();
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

    pub(crate) fn turn_ended(&mut self) {
        self.at_end = self.running.clone();
    }

    pub(crate) fn note(&self, name: &str) -> Option<String> {
        let names = self
            .at_end
            .iter()
            .map(|(_, what)| what.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        match self.at_end.len() {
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

#[cfg(test)]
mod tests {
    use super::*;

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
