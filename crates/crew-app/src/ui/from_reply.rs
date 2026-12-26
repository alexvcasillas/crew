//! Starting a new thread from an agent's reply: its button, its draft, and the card on top of it.

use crew_core::ids::{AgentId, ChannelId, MessageId, ThreadId};
use crew_core::store::{Author, OriginFiles, StoredMessage, StoredThread};
use crew_proto::Request;
use gpui_kit::component::button::Button;
use gpui_kit::component::{Disableable as _, Icon, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde::de::DeserializeOwned;

use super::common::{RING, clock, link};
use super::project_view::BRANCH_SVG;
use super::thread_view::indented;
use super::workspace::{Place, Workspace};
use crate::theme::color;
use crate::theme::scale::{self, code_family, ui_px, weight};

pub(super) const NEW_THREAD: &str = "New thread from here";
pub(super) const NEW_WORKTREE: &str = "Starts in a new worktree";

/// The reply a thread not yet sent starts from. Nothing of it is in crewd.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ReplyDraft {
    pub(super) message: MessageId,
    pub(super) thread: ThreadId,
    pub(super) agent: AgentId,
    pub(super) at: i64,
    pub(super) channel: ChannelId,
}

/// What crewd said about the reply on screen, in a draft or a thread started from it.
pub(super) struct Earlier {
    message: MessageId,
    /// None in a draft.
    thread: Option<ThreadId>,
    messages: Option<Result<Vec<StoredMessage>, String>>,
    /// Asked for in a draft only: a thread keeps its own.
    files: Option<Result<OriginFiles, String>>,
    open: bool,
}

/// Where the files come from, with branch names in backticks, and whether that needs a warning.
pub(super) fn files_line(files: &OriginFiles, main: &str) -> (String, bool) {
    let main = match main {
        "" => "the main branch".to_string(),
        name => format!("`{name}`"),
    };
    match files {
        OriginFiles::Then { changed, gone } => {
            let mut line = "Files as they were then".to_string();
            if *changed > 0 {
                line += &format!(" · {changed} changed");
            }
            if let Some((last, rest)) = gone.split_last() {
                let repos = match rest {
                    [] => last.clone(),
                    _ => format!("{} and {last}", rest.join(", ")),
                };
                line += &format!(". The ones in {repos} are from {main}.");
            }
            (line, !gone.is_empty())
        }
        OriginFiles::Main { lost: true } => (
            format!("Files from {main}. The ones from then are gone."),
            true,
        ),
        OriginFiles::Main { lost: false } => (format!("Files from {main}"), false),
        OriginFiles::Shared => (
            "Files as they are now, shared with the other thread".into(),
            true,
        ),
    }
}

/// What you and the agents said. Notes and approvals stay in the original.
fn said(message: &StoredMessage) -> bool {
    message.approval.is_none() && matches!(message.author, Author::You | Author::Agent(_))
}

impl Workspace {
    /// The message's row with its actions at the end, and under a reply the threads started from it.
    pub(super) fn with_actions(
        &self,
        message: &StoredMessage,
        row: Stateful<Div>,
        undoable: Option<MessageId>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let action = self.message_action(message, undoable, cx);
        let start = self.start_action(message, cx);
        let started = self.render_started(message, cx);
        let row = row.children(action);
        if start.is_none() && started.is_none() {
            return row
                .group(format!("message-{}", message.id))
                .test_support()
                .into_any_element();
        }
        div()
            .group(format!("message-{}", message.id))
            .hover(|s| s.bg(color("surface-100")))
            .child(row.children(start).test_support())
            .children(started)
            .into_any_element()
    }

    fn start_action(&self, message: &StoredMessage, cx: &mut Context<Self>) -> Option<AnyElement> {
        let Author::Agent(agent) = message.author else {
            return None;
        };
        let thread = self.state().thread(message.thread)?;
        if self.state().thread_review(thread.id).is_some() {
            return None;
        }
        let draft = ReplyDraft {
            message: message.id,
            thread: thread.id,
            agent,
            at: message.created_at,
            channel: thread.channel,
        };
        Some(
            base::Button::new(format!("message-new-thread-{}", message.id))
                .flex_none()
                .size(ui_px(24.))
                .rounded(ui_px(4.))
                .cursor_pointer()
                .opacity(0.)
                .group_hover(format!("message-{}", message.id), |s| s.opacity(1.))
                .hover(|s| s.bg(color("surface-300")))
                .focus_visible(|s| {
                    s.opacity(1.).shadow(vec![BoxShadow {
                        color: color("accent-blue"),
                        offset: point(px(0.), px(0.)),
                        blur_radius: px(0.),
                        spread_radius: ui_px(RING),
                        inset: false,
                    }])
                })
                .accessibility_label(NEW_THREAD)
                .tooltip(|window, cx| {
                    gpui_kit::component::tooltip::Tooltip::new(NEW_THREAD).build(window, cx)
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open_reply_draft(draft, window, cx);
                }))
                .child(
                    Icon::default()
                        .data(BRANCH_SVG)
                        .size(ui_px(14.))
                        .text_color(color("text-secondary")),
                )
                .into_any_element(),
        )
    }

    fn render_started(&self, message: &StoredMessage, cx: &mut Context<Self>) -> Option<Div> {
        if !matches!(message.author, Author::Agent(_)) {
            return None;
        }
        let state = self.state();
        let channel = state.thread(message.thread)?.channel;
        let threads: Vec<&StoredThread> = state
            .threads_with_archived(channel)
            .into_iter()
            .filter(|t| t.origin.as_ref().is_some_and(|o| o.message == message.id))
            .collect();
        if threads.is_empty() {
            return None;
        }
        let links = threads.into_iter().enumerate().flat_map(|(ix, t)| {
            let id = t.id;
            let dot = (ix > 0).then(|| div().child("·").into_any_element());
            let open = link(format!("started-{id}"))
                .text_color(color("accent-blue"))
                .hover(|s| s.underline())
                .accessibility_label(t.title.clone())
                .child(div().truncate().child(t.title.clone()))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open_place(Place::Thread(id), window, cx);
                }))
                .into_any_element();
            dot.into_iter().chain([open])
        });
        let links: Vec<_> = links.collect();
        Some(
            indented(
                div()
                    .id(format!("message-started-{}", message.id))
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(ui_px(6.))
                    .text_size(scale::text(12.))
                    .line_height(scale::line(20.))
                    .text_color(color("text-tertiary"))
                    .child(Icon::default().data(BRANCH_SVG).size(ui_px(12.)))
                    .child("Started from here:")
                    .children(links)
                    .test_support(),
            )
            .pb(scale::row(8.)),
        )
    }

    /// Also goes back to a draft you left.
    pub(super) fn open_reply_draft(
        &mut self,
        draft: ReplyDraft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.in_main(cx, move |ws, window, cx| {
            ws.open_reply_draft(draft, window, cx)
        }) {
            return;
        }
        self.leave_pages(cx);
        self.stash_draft(cx);
        self.close_thread(cx);
        self.page = None;
        self.nav.drafting = false;
        self.nav.from_reply = true;
        self.reply_draft = Some(draft);
        self.earlier = None;
        self.look_at(Some(draft.channel));
        self.sync_composer_mode(cx);
        self.composer
            .update(cx, |composer, cx| composer.focus(window, cx));
        self.load_draft(window, cx);
        self.sync(cx);
        cx.notify();
    }

    fn discard_reply_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = self.reply_draft.filter(|_| self.creating.is_none()) else {
            return;
        };
        self.composer.update(cx, |composer, cx| {
            composer.set_text("", window, cx);
            super::attach::discard(composer.take_files());
        });
        self.open_place(Place::Thread(draft.thread), window, cx);
    }

    /// The draft on screen.
    pub(super) fn open_draft(&self) -> Option<ReplyDraft> {
        self.reply_draft.filter(|_| self.nav.from_reply)
    }

    pub(super) fn draft_hint(&self) -> Option<String> {
        match &self.earlier.as_ref()?.files {
            Some(Ok(files)) if *files != OriginFiles::Shared => Some(NEW_WORKTREE.into()),
            _ => None,
        }
    }

    pub(super) fn sync_earlier(&mut self, cx: &mut Context<Self>) {
        let wanted = match (self.nav.thread, self.open_draft()) {
            (Some(thread), _) => self
                .state()
                .thread(thread)
                .and_then(|t| t.origin.as_ref())
                .map(|o| (o.message, Some(thread))),
            (None, draft) => draft.map(|d| (d.message, None)),
        };
        let Some((message, thread)) = wanted else {
            self.earlier = None;
            return;
        };
        let key = |e: &Earlier| (e.message, e.thread);
        if self.earlier.as_ref().map(key) == wanted {
            return;
        }
        self.earlier = Some(Earlier {
            message,
            thread,
            messages: None,
            files: None,
            open: false,
        });
        self.ask_earlier(
            Request::EarlierMessages { message, thread },
            |earlier, answer| earlier.messages = Some(answer),
            cx,
        );
        if thread.is_none() {
            self.ask_earlier(
                Request::ReplyFiles { message },
                |earlier, answer| earlier.files = Some(answer),
                cx,
            );
        }
    }

    fn ask_earlier<T: DeserializeOwned + 'static>(
        &mut self,
        request: Request,
        put: impl FnOnce(&mut Earlier, Result<T, String>) + 'static,
        cx: &mut Context<Self>,
    ) {
        let asked = self.earlier.as_ref().map(|e| (e.message, e.thread));
        let answer = self.client.request(request);
        cx.spawn(async move |this, cx| {
            let answer = answer
                .await
                .and_then(|v| serde_json::from_value(v).map_err(|e| e.to_string()));
            this.update(cx, |this, cx| {
                if let Some(earlier) = this.earlier.as_mut()
                    && asked == Some((earlier.message, earlier.thread))
                {
                    put(earlier, answer);
                    this.sync(cx);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// The card, and the earlier messages while they are open.
    pub(super) fn render_origin(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let state = self.state();
        let earlier = self.earlier.as_ref();
        let (from, agent, at, files) = match (self.nav.thread, self.open_draft()) {
            (Some(thread), _) => {
                let Some(o) = state.thread(thread).and_then(|t| t.origin.as_ref()) else {
                    return Vec::new();
                };
                (o.thread, o.agent, o.at, Some(Ok(o.files.clone())))
            }
            (None, Some(d)) => (
                d.thread,
                d.agent,
                d.at,
                earlier.and_then(|e| e.files.clone()),
            ),
            (None, None) => return Vec::new(),
        };
        let original = state.thread(from);
        let title = original
            .map_or("a deleted thread", |t| &t.title)
            .to_string();
        let archived = original.is_some_and(|t| t.archived_at.is_some());
        let whose = state
            .agent(agent)
            .map_or("an agent".into(), |a| a.spec.name.clone());
        let rest = format!(
            "{}, up to {whose}'s reply at {}",
            if archived { " (archived)" } else { "" },
            clock(at)
        );
        let main = state
            .thread_project(from)
            .and_then(|p| state.project(p))
            .map_or("", |p| &p.main_branch);
        let files = files.map(|files| match files {
            Ok(files) => files_line(&files, main),
            Err(e) => (e, true),
        });
        let open = earlier.is_some_and(|e| e.open);
        let messages = earlier.and_then(|e| e.messages.as_ref());
        let card = div()
            .id("origin-card")
            .flex()
            .flex_none()
            .items_start()
            .gap(ui_px(12.))
            .mx(scale::chrome(24.))
            .px(ui_px(16.))
            .py(scale::row(12.))
            .border_1()
            .border_color(color("border-200"))
            .rounded(ui_px(8.))
            .aria_label(format!("From {title}{rest}"))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .h(scale::line(20.))
                    .child(
                        Icon::default()
                            .data(BRANCH_SVG)
                            .size(ui_px(14.))
                            .text_color(color("text-tertiary")),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap(scale::row(2.))
                    .child(
                        div()
                            .flex()
                            .min_w_0()
                            .line_height(scale::line(20.))
                            .whitespace_nowrap()
                            .child(div().flex_none().child("From\u{a0}"))
                            .child(match original {
                                Some(_) => link("origin-thread")
                                    .text_color(color("accent-blue"))
                                    .hover(|s| s.underline())
                                    .accessibility_label(title.clone())
                                    .child(div().truncate().child(title))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.open_place(Place::Thread(from), window, cx);
                                    }))
                                    .into_any_element(),
                                None => title.into_any_element(),
                            })
                            .child(div().flex_none().child(rest.replacen(' ', "\u{a0}", 1))),
                    )
                    .children(files.map(render_files_line)),
            )
            .children(messages.map(|messages| render_toggle(messages, open, cx)))
            .test_support()
            .into_any_element();
        let mut items = vec![card];
        if let (true, Some(Ok(messages))) = (open, messages) {
            let names: Vec<String> = state.agents().iter().map(|a| a.spec.name.clone()).collect();
            items.extend(messages.iter().filter(|m| said(m)).map(|m| {
                div()
                    .opacity(0.5)
                    .child(self.render_message(m, &names, cx).test_support())
                    .into_any_element()
            }));
        }
        items
    }

    pub(super) fn render_reply_draft(
        &self,
        draft: ReplyDraft,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let channel = self
            .state()
            .channel(draft.channel)
            .map_or("", |c| &c.name)
            .to_string();
        div()
            .id("reply-draft")
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(ui_px(10.))
                    .h(scale::row(44.))
                    .pl(scale::chrome(24.))
                    .pr(scale::chrome(16.))
                    .border_b_1()
                    .border_color(color("border-100"))
                    .child(
                        div()
                            .id("reply-draft-title")
                            .flex_none()
                            .text_size(scale::text(14.))
                            .font_weight(weight(FontWeight::SEMIBOLD))
                            .aria_label("New thread")
                            .child("New thread")
                            .test_support(),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(scale::text(12.))
                            .text_color(color("text-tertiary"))
                            .child(format!("Thread in #{channel}")),
                    )
                    .child(
                        Button::new("reply-draft-discard")
                            .outline()
                            .small()
                            .label("Discard")
                            .disabled(self.creating.is_some())
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.discard_reply_draft(window, cx);
                            })),
                    ),
            )
            .child(
                div()
                    .id("reply-draft-messages")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .py(scale::row(12.))
                    .gap(ui_px(12.))
                    .children(self.render_origin(cx)),
            )
            .child(self.render_composer_area(cx))
            .test_support()
            .into_any_element()
    }
}

fn render_files_line((line, warns): (String, bool)) -> impl IntoElement {
    // Every other part was in backticks.
    let parts: Vec<_> = line
        .split('`')
        .enumerate()
        .map(|(ix, part)| {
            div()
                .whitespace_nowrap()
                .when(ix % 2 == 1, |d| {
                    d.font_family(code_family()).text_size(scale::mono(12.))
                })
                .child(part.replace(' ', "\u{a0}"))
        })
        .collect();
    div()
        .id("origin-files")
        .flex()
        .flex_wrap()
        .items_baseline()
        .text_size(scale::text(12.))
        .line_height(scale::line(18.))
        .text_color(color(if warns { "warning" } else { "text-tertiary" }))
        .aria_label(line.replace('`', ""))
        .children(parts)
        .test_support()
}

fn render_toggle(
    messages: &Result<Vec<StoredMessage>, String>,
    open: bool,
    cx: &mut Context<Workspace>,
) -> AnyElement {
    let text = match messages {
        Err(_) => {
            let failed = "Couldn't load the earlier messages";
            return div()
                .id("earlier-failed")
                .flex_none()
                .text_size(scale::text(12.))
                .line_height(scale::line(20.))
                .text_color(color("danger"))
                .aria_label(failed)
                .child(failed)
                .test_support()
                .into_any_element();
        }
        Ok(_) if open => "Hide".to_string(),
        Ok(messages) => match messages.iter().filter(|m| said(m)).count() {
            0 => return div().into_any_element(),
            1 => "Show 1 message".into(),
            n => format!("Show {n} messages"),
        },
    };
    link("earlier-toggle")
        .flex_none()
        .text_size(scale::text(12.))
        .line_height(scale::line(20.))
        .text_color(color("text-tertiary"))
        .hover(|s| s.text_color(color("text-secondary")))
        .role(Role::Button)
        .aria_expanded(open)
        .accessibility_label(text.clone())
        .child(text)
        .on_click(cx.listener(|this, _, _, cx| {
            if let Some(earlier) = this.earlier.as_mut() {
                earlier.open = !earlier.open;
            }
            cx.notify();
        }))
        .into_any_element()
}
