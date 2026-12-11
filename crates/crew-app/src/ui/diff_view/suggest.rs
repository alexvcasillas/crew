use crew_proto::SuggestedMessage;

use super::*;

const NO_TITLE: &str = "Say what changed and why.";

/// What crewd suggested for a thread's commits, per repo.
#[derive(Default)]
pub(in crate::ui) struct CommitSuggestions {
    /// The changes they were asked for: other changes ask again.
    asked: String,
    messages: Vec<SuggestedMessage>,
    _task: Option<Task<()>>,
}

fn changes_key(changes: &ThreadChanges) -> String {
    changes
        .repos
        .iter()
        .map(|r| r.diff.patch.as_str())
        .collect()
}

pub(super) fn caption(input: &Entity<TextareaState>, draft: &str, cx: &App) -> String {
    match !draft.is_empty() && input.read(cx).value().as_ref() == draft {
        true => "Commit message · suggested".to_string(),
        false => "Commit message".to_string(),
    }
}

/// A newer suggestion replaces the text only while it is empty or still the one before.
fn follow(
    input: &Entity<TextareaState>,
    draft: &mut String,
    new: String,
    window: &mut Window,
    cx: &mut App,
) {
    if new == *draft {
        return;
    }
    let text = input.read(cx).value().to_string();
    if text.is_empty() || text == *draft {
        let value = new.clone();
        input.update(cx, |input, cx| input.set_value(value, window, cx));
    }
    *draft = new;
}

impl Workspace {
    /// Empty when there is none for `repo`.
    pub(super) fn suggestion(&self, thread: ThreadId, repo: &str) -> String {
        self.commit_suggestions
            .get(&thread)
            .and_then(|s| s.messages.iter().find(|m| m.repo == repo))
            .map(|m| m.text.clone())
            .unwrap_or_default()
    }

    pub(super) fn message_placeholder(&self, thread: ThreadId) -> String {
        self.state()
            .thread(thread)
            .map(|t| t.title.trim().to_string())
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| NO_TITLE.to_string())
    }

    pub(super) fn ask_commit_suggestions(
        &mut self,
        thread: ThreadId,
        changes: &ThreadChanges,
        cx: &mut Context<Self>,
    ) {
        let key = changes_key(changes);
        if changes.review.is_some()
            || key.is_empty()
            || self
                .commit_suggestions
                .get(&thread)
                .is_some_and(|s| s.asked == key)
        {
            return;
        }
        let answer = self
            .client
            .request(Request::SuggestCommitMessage { thread });
        let task = cx.spawn(async move |this, cx| {
            let messages: Vec<SuggestedMessage> = answer
                .await
                .ok()
                .and_then(|v| serde_json::from_value(v).ok())
                .unwrap_or_default();
            let window = this
                .update(cx, |this, _| {
                    if let Some(s) = this.commit_suggestions.get_mut(&thread) {
                        s.messages = messages;
                    }
                    this.review
                        .as_ref()
                        .filter(|r| r.thread == thread)
                        .map(|r| r.window)
                })
                .ok()
                .flatten();
            if let Some(window) = window {
                cx.update_window(window, |_, window, cx| {
                    this.update(cx, |this, cx| this.apply_suggestions(window, cx))
                })
                .ok();
            }
        });
        let entry = self.commit_suggestions.entry(thread).or_default();
        entry.asked = key;
        entry._task = Some(task);
    }

    fn apply_suggestions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(thread) = self.review.as_ref().map(|r| r.thread) else {
            return;
        };
        let main = self.suggestion(thread, "");
        let repos: Vec<String> = self
            .review
            .iter()
            .flat_map(|r| r.folder.iter().flat_map(|f| &f.messages))
            .map(|m| self.suggestion(thread, &m.repo))
            .collect();
        let Some(review) = self.review.as_mut() else {
            return;
        };
        follow(&review.message, &mut review.draft, main, window, cx);
        let messages = review.folder.iter_mut().flat_map(|f| &mut f.messages);
        for (message, new) in messages.zip(repos) {
            follow(&message.input, &mut message.draft, new, window, cx);
        }
        cx.notify();
    }
}

#[cfg(test)]
impl Workspace {
    pub(in crate::ui) fn review_placeholder(&self, cx: &App) -> Option<String> {
        let review = self.review.as_ref()?;
        Some(
            review
                .message
                .read(cx)
                .presentation()
                .placeholder()
                .to_string(),
        )
    }
}

#[cfg(test)]
impl Workspace {
    pub(in crate::ui) fn has_commit_suggestion(&self, thread: ThreadId) -> bool {
        self.commit_suggestions
            .get(&thread)
            .is_some_and(|s| !s.messages.is_empty())
    }
}
