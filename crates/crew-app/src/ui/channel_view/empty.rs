use crew_core::ids::ChannelId;
use gpui_kit::component::button::Button;
use gpui_kit::component::{Disableable as _, IconName, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::super::common::{monogram, runtime_badge};
use super::super::library::Tab;
use super::super::settings::Page;
use super::super::workspace::Workspace;
use crate::theme::color;
use crate::theme::scale::{self, ui_px, weight};

const COLUMN_MAX: f32 = 680.;
const IN_CHANNEL: &str = "In this channel";
pub const NEED_SOMEONE: &str = "Need someone else?";
const NEED_SOMEONE_BODY: &str =
    "Add an agent or a whole team from Crew's library. Added agents join this channel.";

impl Workspace {
    pub(super) fn render_channel_empty(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let channel = self.nav.channel;
        let own = channel
            .map(|c| self.state().channel_members(c))
            .unwrap_or_default();
        let agents: Vec<_> = own
            .iter()
            .filter_map(|id| self.state().agent(*id))
            .collect();
        let in_channel = match channel.and_then(|c| self.channel_team(c)) {
            Some(team) => format!("{IN_CHANNEL} · {}", team.name),
            None => IN_CHANNEL.to_string(),
        };
        let chips: Vec<AnyElement> = agents
            .iter()
            .map(|agent| {
                let name = agent.spec.name.clone();
                let label = format!("@{name}");
                div()
                    .id(SharedString::from(format!("bring-in-{}", agent.id)))
                    .flex()
                    .items_center()
                    .gap(ui_px(10.))
                    .min_w_0()
                    .px(ui_px(12.))
                    .py(scale::row(10.))
                    .border_1()
                    .border_color(color("border-100"))
                    .rounded(ui_px(8.))
                    .bg(color("bg-100"))
                    .cursor_pointer()
                    .hover(|chip| {
                        chip.bg(color("surface-100"))
                            .border_color(color("border-200"))
                    })
                    .role(Role::Button)
                    .aria_label(label.clone())
                    .child(monogram(&name, 28.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .child(div().font_weight(weight(FontWeight::MEDIUM)).child(label))
                            .child(
                                div()
                                    .truncate()
                                    .text_size(scale::text(12.))
                                    .text_color(color("text-secondary"))
                                    .child(agent.spec.role.clone()),
                            ),
                    )
                    .child(runtime_badge(&agent.spec))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.composer
                            .update(cx, |composer, cx| composer.add_mention(&name, window, cx));
                    }))
                    .test_support()
                    .into_any_element()
            })
            .collect();
        let mut chips = chips.into_iter();
        let mut rows: Vec<AnyElement> = Vec::new();
        while let Some(first) = chips.next() {
            let cell = |chip: Option<AnyElement>| {
                div()
                    .flex_1()
                    .flex_basis(ui_px(0.))
                    .min_w_0()
                    .children(chip)
            };
            rows.push(
                div()
                    .flex()
                    .gap(ui_px(8.))
                    .child(cell(Some(first)))
                    .child(cell(chips.next()))
                    .into_any_element(),
            );
        }
        let has_agents = !rows.is_empty();
        div()
            .id("channel-empty")
            .flex_1()
            .min_h_0()
            .flex()
            .items_center()
            .justify_center()
            .px(scale::chrome(24.))
            .py(ui_px(32.))
            .child(
                div()
                    .w_full()
                    .max_w(ui_px(COLUMN_MAX))
                    .flex()
                    .flex_col()
                    .gap(ui_px(20.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(ui_px(4.))
                            .child(
                                div()
                                    .id("channel-empty-title")
                                    .text_size(scale::text(20.))
                                    .line_height(scale::line(28.))
                                    .font_weight(weight(FontWeight::SEMIBOLD))
                                    .aria_label("No threads yet")
                                    .child("No threads yet")
                                    .test_support(),
                            )
                            .child(div().text_color(color("text-secondary")).child(
                                "Each message you send here starts a thread. Agents you mention work in their own copy of the repo.",
                            )),
                    )
                    .child(self.composer.clone())
                    .children(has_agents.then(|| {
                        div()
                            .id("bring-in")
                            .flex()
                            .flex_col()
                            .gap(ui_px(8.))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(ui_px(8.))
                                    .text_size(scale::text(12.))
                                    .child(
                                        div()
                                            .font_weight(weight(FontWeight::MEDIUM))
                                            .text_color(color("text-secondary"))
                                            .child("Bring in"),
                                    )
                                    .child(
                                        div()
                                            .id("bring-in-label")
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_color(color("text-tertiary"))
                                            .aria_label(in_channel.clone())
                                            .child(in_channel.clone())
                                            .test_support(),
                                    )
                                    .children(channel.map(|channel| {
                                        div()
                                            .id("bring-in-settings")
                                            .text_color(color("text-secondary"))
                                            .cursor_pointer()
                                            .hover(|l| l.text_color(color("text-primary")))
                                            .role(Role::Link)
                                            .aria_label("Channel settings")
                                            .child("Channel settings")
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.open_channel_settings_dialog(
                                                    channel, window, cx,
                                                );
                                            }))
                                            .test_support()
                                    })),
                            )
                            .children(rows)
                            .child(
                                div()
                                    .text_size(scale::text(12.))
                                    .text_color(color("text-tertiary"))
                                    .child("Picking one adds the @mention to your message. You can @mention any agent in your crew."),
                            )
                            .test_support()
                    }))
                    .children(channel.map(|c| self.need_someone(c, cx))),
            )
            .test_support()
    }

    /// Board 2: the way to the library from an empty channel.
    fn need_someone(&self, channel: ChannelId, cx: &mut Context<Self>) -> AnyElement {
        let join = self.team_join.as_ref().filter(|j| j.channel == channel);
        let adding = join.filter(|j| j.error.is_none()).map(|j| j.slug.clone());
        let chips: Vec<AnyElement> = self
            .teams_to_add(channel)
            .into_iter()
            .map(|t| {
                let slug = t.slug.clone();
                let busy = adding.as_deref() == Some(t.slug.as_str());
                Button::new(SharedString::from(format!("add-team-{}", t.slug)))
                    .outline()
                    .small()
                    .icon(IconName::Plus)
                    .label(t.name.clone())
                    .loading(busy)
                    .disabled(adding.is_some())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.add_team_to_channel(channel, slug.clone(), cx);
                    }))
                    .into_any_element()
            })
            .collect();
        let error = join.and_then(|j| j.error.clone());
        div()
            .id("need-someone")
            .flex()
            .items_start()
            .gap(ui_px(16.))
            .p(ui_px(16.))
            .rounded(ui_px(8.))
            .border_1()
            .border_color(color("border-100"))
            .bg(color("bg-100"))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap(ui_px(4.))
                    .child(
                        div()
                            .id("need-someone-title")
                            .font_weight(weight(FontWeight::SEMIBOLD))
                            .aria_label(NEED_SOMEONE)
                            .child(NEED_SOMEONE)
                            .test_support(),
                    )
                    .child(
                        div()
                            .text_size(scale::text(12.))
                            .text_color(color("text-secondary"))
                            .child(NEED_SOMEONE_BODY),
                    )
                    .when(!chips.is_empty(), |col| {
                        col.child(
                            div()
                                .id("add-team")
                                .mt(ui_px(8.))
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap(ui_px(6.))
                                .child(
                                    div()
                                        .text_size(scale::text(12.))
                                        .text_color(color("text-tertiary"))
                                        .child("Add a team:"),
                                )
                                .children(chips)
                                .test_support(),
                        )
                    })
                    .children(error.map(|error| {
                        div()
                            .id("add-team-error")
                            .text_size(scale::text(12.))
                            .text_color(color("danger"))
                            .aria_label(error.clone())
                            .child(error)
                            .test_support()
                    })),
            )
            .child(
                Button::new("need-someone-browse")
                    .outline()
                    .label("Browse library")
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_settings(Page::Agents, window, cx);
                        this.open_library(window, cx);
                        this.library_tab(Tab::Agents, cx);
                        if let Some(lib) = this.library.as_mut() {
                            lib.for_channel = Some(channel);
                        }
                    })),
            )
            .test_support()
            .into_any_element()
    }
}
