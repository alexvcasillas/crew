use crew_core::ids::ChannelId;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::super::project_view::{Look, page_button};
use super::super::workspace::Workspace;
use super::{DialogKind, field_label, heading, hint};
use crate::theme::color;
use crate::theme::scale::{self, code_family, ui_px, weight};

pub(crate) const LAST_CHANNEL: &str = "A project needs at least one channel";

pub(crate) fn archive_channel_text(name: &str) -> String {
    format!(
        "Archive #{name}? Its threads are archived too. Worktrees with nothing uncommitted are freed; ones with uncommitted work are kept. Branches and files on disk stay. You can restore it from Archived channels."
    )
}

pub(crate) fn working_text(runs: usize) -> String {
    match runs {
        1 => "1 run is still working here. Stop them and archive?".into(),
        n => format!("{n} runs are still working here. Stop them and archive?"),
    }
}

pub(crate) fn archive_label(runs: usize) -> &'static str {
    if runs > 0 {
        "Stop and archive"
    } else {
        "Archive"
    }
}

impl Workspace {
    pub(crate) fn open_channel_settings_dialog(
        &mut self,
        channel: ChannelId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((name_now, description_now)) = self
            .state()
            .channel(channel)
            .map(|c| (c.name.clone(), c.description.clone()))
        else {
            return;
        };
        let name = cx.new(|cx| InputState::new(window, cx).default_value(name_now));
        let description = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("What goes here")
                .default_value(description_now)
        });
        let focus = if description.read(cx).value().is_empty() {
            description.clone()
        } else {
            name.clone()
        };
        self.show_dialog(
            DialogKind::ChannelSettings {
                channel,
                name,
                description,
            },
            window,
            cx,
        );
        // After the dialog, and the button that opened it, took focus.
        cx.defer_in(window, move |_, window, cx| {
            focus.update(cx, |input, cx| input.focus(window, cx));
        });
    }

    fn open_archive_channel_dialog(
        &mut self,
        channel: ChannelId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.may_archive(channel) {
            return;
        }
        // The settings dialog gives way to the confirm.
        self.dialog = None;
        window.close_dialog(cx);
        self.show_dialog(DialogKind::ArchiveChannel { channel }, window, cx);
    }

    fn may_archive(&self, channel: ChannelId) -> bool {
        let state = self.state();
        state
            .channel(channel)
            .is_some_and(|c| state.channels(c.project).len() > 1)
    }

    pub(super) fn archive_channel_body(&self, channel: ChannelId) -> AnyElement {
        let state = self.state();
        let name = state
            .channel(channel)
            .map(|c| c.name.clone())
            .unwrap_or_default();
        let runs = state.live_runs_in(channel);
        let text = archive_channel_text(&name);
        div()
            .flex()
            .flex_col()
            .gap(ui_px(12.))
            .child(heading(
                "archive-channel-heading",
                "Archive channel".into(),
                None,
                "Archive channel".into(),
            ))
            .child(
                div()
                    .id("archive-channel-body")
                    .text_size(scale::text(13.))
                    .line_height(scale::line(20.))
                    .text_color(color("text-secondary"))
                    .aria_label(text.clone())
                    .child(text)
                    .test_support(),
            )
            .when(runs > 0, |d| {
                let text = working_text(runs);
                d.child(
                    div()
                        .id("archive-channel-working")
                        .text_size(scale::text(13.))
                        .line_height(scale::line(20.))
                        .text_color(color("warning"))
                        .aria_label(text.clone())
                        .child(text)
                        .test_support(),
                )
            })
            .into_any_element()
    }

    fn render_archive_channel(&self, channel: ChannelId, this: WeakEntity<Self>) -> AnyElement {
        let allowed = self.may_archive(channel);
        let note = if allowed {
            "Its threads are archived too. You can restore it from the project page."
        } else {
            LAST_CHANNEL
        };
        div()
            .id("channel-archive-card")
            .flex()
            .items_center()
            .gap(ui_px(12.))
            .px(ui_px(16.))
            .py(scale::row(12.))
            .border_1()
            .border_color(color("danger-card-border"))
            .rounded(ui_px(8.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .font_weight(weight(FontWeight::SEMIBOLD))
                            .text_color(color("danger"))
                            .child("Archive channel"),
                    )
                    .child(
                        div()
                            .id("channel-archive-note")
                            .text_size(scale::text(12.))
                            .line_height(scale::line(18.))
                            .text_color(color("text-tertiary"))
                            .aria_label(note)
                            .child(note)
                            .test_support(),
                    ),
            )
            .child(
                page_button("channel-archive", "Archive channel".into(), Look::Danger)
                    .when(!allowed, |b| b.opacity(0.5).cursor_default())
                    .on_click(move |_, window, cx| {
                        this.update(cx, |ws, cx| {
                            ws.open_archive_channel_dialog(channel, window, cx)
                        })
                        .ok();
                    })
                    .test_support(),
            )
            .into_any_element()
    }

    pub(super) fn channel_settings_body(
        &self,
        channel: ChannelId,
        name: &Entity<InputState>,
        description: &Entity<InputState>,
        this: WeakEntity<Self>,
    ) -> AnyElement {
        div()
            .flex()
            .flex_col()
            .gap(ui_px(14.))
            .child(heading(
                "channel-settings-heading",
                "Channel settings".into(),
                None,
                "Channel settings".into(),
            ))
            .child(
                div()
                    .id("channel-settings-name")
                    .flex()
                    .flex_col()
                    .gap(ui_px(6.))
                    .child(field_label("Name"))
                    .child(
                        Input::new(name).aria_label("Name").prefix(
                            div()
                                .font_family(code_family())
                                .text_color(color("text-tertiary"))
                                .child("#"),
                        ),
                    )
                    .child(
                        hint().child(
                            "Lowercase, no spaces. Agents see the channel name in their brief.",
                        ),
                    )
                    .test_support(),
            )
            .child(
                div()
                    .id("channel-settings-description")
                    .flex()
                    .flex_col()
                    .gap(ui_px(6.))
                    .child(
                        div()
                            .flex()
                            .gap(ui_px(4.))
                            .child(field_label("Description"))
                            .child(
                                div()
                                    .text_size(scale::text(12.))
                                    .text_color(color("text-tertiary"))
                                    .child("· optional"),
                            ),
                    )
                    .child(Input::new(description).aria_label("Description"))
                    .test_support(),
            )
            .child(self.render_archive_channel(channel, this))
            .into_any_element()
    }
}
