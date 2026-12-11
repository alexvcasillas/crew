use crew_core::ids::ThreadId;
use crew_proto::{Request, SuggestedPr};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputState, Textarea, TextareaState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::super::diff_view::without_open_pr;
use super::super::workspace::Workspace;
use super::{DialogKind, field_label, heading, hint};
use crate::theme::scale::ui_px;

const NOTE: &str = "Crew commits what isn't committed yet under this title, pushes the branch and opens the pull request on GitHub.";
const REPOS_NOTE: &str = "A repo with nothing to push is left out.";
const BODY_PLACEHOLDER: &str = "Left empty, it lists the branch's commits.";

pub(super) fn checked(
    thread: ThreadId,
    title: &str,
    body: &str,
    base: &str,
    repos: &[(String, bool)],
) -> Result<Request, String> {
    let (title, body, base) = (title.trim(), body.trim(), base.trim());
    let picked: Vec<String> = repos
        .iter()
        .filter(|(_, on)| *on)
        .map(|(repo, _)| repo.clone())
        .collect();
    if title.is_empty() {
        return Err("Give the PR a title.".into());
    }
    if base.is_empty() {
        return Err("Name the branch to merge into.".into());
    }
    if !repos.is_empty() && picked.is_empty() {
        return Err("Pick at least one repo.".into());
    }
    Ok(Request::OpenPr {
        thread,
        title: title.to_string(),
        base: base.to_string(),
        repos: (!repos.is_empty()).then_some(picked),
        body: (!body.is_empty()).then(|| body.to_string()),
    })
}

impl Workspace {
    pub(crate) fn open_pr_dialog(
        &mut self,
        thread: ThreadId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let state = self.state();
        let Some(stored) = state.thread(thread) else {
            return;
        };
        let Some(worktree) = &stored.worktree else {
            return;
        };
        let current = stored.title.clone();
        let main = state
            .channel(stored.channel)
            .and_then(|c| state.project(c.project))
            .map(|p| p.main_branch.clone())
            .unwrap_or_default();
        let repos = match worktree.repos.is_empty() {
            true => Vec::new(),
            false => without_open_pr(worktree, state.thread_prs(thread))
                .into_iter()
                .map(|repo| (repo, true))
                .collect(),
        };
        let title = cx.new(|cx| InputState::new(window, cx).default_value(current.clone()));
        let body = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(5)
                .placeholder(BODY_PLACEHOLDER)
        });
        let base = cx.new(|cx| InputState::new(window, cx).default_value(main));
        self.show_dialog(
            DialogKind::OpenPr {
                thread,
                title: title.clone(),
                seed: current.clone(),
                body,
                base,
                repos,
                suggesting: None,
            },
            window,
            cx,
        );
        self.ask_pr_suggestion(thread, window, cx);
        // After the dialog took focus.
        title.update(cx, |input, cx| {
            input.set_selected_range(0..current.len(), cx);
            input.focus(window, cx);
        });
    }

    fn ask_pr_suggestion(&mut self, thread: ThreadId, window: &mut Window, cx: &mut Context<Self>) {
        let answer = self.client.request(Request::SuggestPr { thread });
        let handle = window.window_handle();
        let task = cx.spawn(async move |this, cx| {
            let Some(pr) = answer
                .await
                .ok()
                .and_then(|v| serde_json::from_value::<Option<SuggestedPr>>(v).ok())
                .flatten()
            else {
                return;
            };
            cx.update_window(handle, |_, window, cx| {
                this.update(cx, |this, cx| {
                    this.take_pr_suggestion(thread, pr, window, cx)
                })
            })
            .ok();
        });
        if let Some(open) = &mut self.dialog
            && let DialogKind::OpenPr { suggesting, .. } = &mut open.kind
        {
            *suggesting = Some(task);
        }
    }

    /// Fills only what you haven't changed: the title while it is the one it opened with, the description while empty.
    fn take_pr_suggestion(
        &mut self,
        thread: ThreadId,
        pr: SuggestedPr,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(open) = &mut self.dialog else {
            return;
        };
        let DialogKind::OpenPr {
            thread: shown,
            title,
            seed,
            body,
            ..
        } = &mut open.kind
        else {
            return;
        };
        if *shown != thread {
            return;
        }
        if !pr.title.is_empty() && title.read(cx).value().as_ref() == seed.as_str() {
            let value = pr.title.clone();
            title.update(cx, |input, cx| input.set_value(value, window, cx));
            *seed = pr.title;
        }
        if !pr.body.is_empty() && body.read(cx).value().is_empty() {
            body.update(cx, |input, cx| input.set_value(pr.body, window, cx));
        }
        cx.notify();
    }

    fn toggle_pr_repo(&mut self, repo: &str, cx: &mut Context<Self>) {
        if let Some(open) = &mut self.dialog
            && let DialogKind::OpenPr { repos, .. } = &mut open.kind
            && let Some((_, on)) = repos.iter_mut().find(|(r, _)| r == repo)
        {
            *on = !*on;
            cx.notify();
        }
    }

    pub(super) fn open_pr_body(
        &self,
        title: &Entity<InputState>,
        body: &Entity<TextareaState>,
        base: &Entity<InputState>,
        repos: &[(String, bool)],
        this: WeakEntity<Self>,
        cx: &App,
    ) -> AnyElement {
        let description = body.clone();
        let field = |id: &'static str, label: &'static str, input: &Entity<InputState>| {
            // The id sits on the input alone, so a click there lands in it.
            div()
                .flex()
                .flex_col()
                .gap(ui_px(6.))
                .child(field_label(label))
                .child(
                    div()
                        .id(id)
                        .aria_label(input.read(cx).value().to_string())
                        .child(Input::new(input).aria_label(label))
                        .test_support(),
                )
        };
        div()
            .id("open-pr-dialog")
            .flex()
            .flex_col()
            .gap(ui_px(14.))
            .child(heading(
                "open-pr-heading",
                "Open pull request".into(),
                None,
                "Open pull request".into(),
            ))
            .child(field("open-pr-title", "Title", title))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(ui_px(6.))
                    .child(field_label("Description"))
                    .child(
                        div()
                            .id("open-pr-body")
                            .aria_label(body.read(cx).value().to_string())
                            .child(Textarea::new(body).aria_label("Description"))
                            .on_click(move |_, window, cx| {
                                description.update(cx, |input, cx| input.focus(window, cx));
                            })
                            .test_support(),
                    ),
            )
            .child(field("open-pr-base", "Merge into", base))
            .when(!repos.is_empty(), |body| {
                body.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(ui_px(8.))
                        .child(field_label("Repos"))
                        .children(repos.iter().map(|(repo, on)| {
                            let (this, name) = (this.clone(), repo.clone());
                            Checkbox::new(SharedString::from(format!("open-pr-repo-{repo}")))
                                .label(repo.clone())
                                .checked(*on)
                                .on_click(move |_, _, cx| {
                                    this.update(cx, |this, cx| this.toggle_pr_repo(&name, cx))
                                        .ok();
                                })
                        }))
                        .child(hint().child(REPOS_NOTE)),
                )
            })
            .child(hint().child(NOTE))
            .test_support()
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::checked;
    use crew_core::ids::ThreadId;
    use crew_proto::Request;

    #[test]
    fn the_dialog_checks_what_it_sends() {
        let t = ThreadId::new();
        assert_eq!(
            checked(t, "  ", "", "main", &[]),
            Err("Give the PR a title.".to_string())
        );
        assert_eq!(
            checked(t, "Fix", "", " ", &[]),
            Err("Name the branch to merge into.".to_string())
        );
        let repos = [("api".to_string(), false), ("web".to_string(), false)];
        assert_eq!(
            checked(t, "Fix", "", "main", &repos),
            Err("Pick at least one repo.".to_string())
        );
        // One repo: crewd is not told which.
        assert_eq!(
            checked(t, " Fix ", "  ", " main ", &[]),
            Ok(Request::OpenPr {
                thread: t,
                title: "Fix".into(),
                base: "main".into(),
                repos: None,
                body: None,
            })
        );
        let repos = [("api".to_string(), true), ("web".to_string(), false)];
        assert_eq!(
            checked(t, "Fix", " Why. ", "main", &repos),
            Ok(Request::OpenPr {
                thread: t,
                title: "Fix".into(),
                base: "main".into(),
                repos: Some(vec!["api".into()]),
                body: Some("Why.".into()),
            })
        );
    }
}
