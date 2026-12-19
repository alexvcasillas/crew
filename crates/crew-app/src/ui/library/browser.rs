//! Board 3's left column: breadcrumb, tabs, search, division chips, rows and footer.

use crew_library::{IndexEntry, Kind, format_tokens};
use gpui_kit::component::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::Input;
use gpui_kit::component::{Icon, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{LibraryState, Load, Tab};
use crate::theme::color;
use crate::theme::scale::{self, ui_px, weight};
use crate::ui::common::{link, monogram, now_ms};
use crate::ui::motion::{fade_slide, slide_between};
use crate::ui::workspace::Workspace;

pub const LIST_WIDTH: f32 = 400.;
pub const CANT_REACH: &str = "Can't reach the library";
pub const NOTHING_MATCHES: &str = "Nothing matches";
pub const PREVIEW_FADE: std::time::Duration = std::time::Duration::from_millis(160);
pub const HIGHLIGHT: std::time::Duration = std::time::Duration::from_millis(140);
pub const BADGE_FADE: std::time::Duration = std::time::Duration::from_millis(180);
const ROW_GAP: f32 = 2.;
pub const PICK_ONE: &str = "Pick an item to see everything in it before you add it.";

/// The item's emoji on a 32 px tile, or its monogram.
pub fn tile(entry: &IndexEntry, size: f32) -> AnyElement {
    match &entry.emoji {
        Some(emoji) => div()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(ui_px(size))
            .rounded(ui_px(size / 4.))
            .bg(color("surface-200"))
            .border_1()
            .border_color(color("border-100"))
            .text_size(scale::text(size * 0.5))
            .child(emoji.clone())
            .into_any_element(),
        None => monogram(&entry.name, size).into_any_element(),
    }
}

pub fn added_badge(id: impl Into<SharedString>, word: &'static str) -> Stateful<Div> {
    div()
        .id(ElementId::Name(id.into()))
        .flex()
        .flex_none()
        .items_center()
        .gap(ui_px(3.))
        .text_size(scale::text(11.))
        .text_color(color("success"))
        .aria_label(word)
        .child(Icon::new(IconName::Check).size(ui_px(11.)))
        .child(word)
}

pub fn runs_code_tag(id: impl Into<SharedString>) -> Stateful<Div> {
    div()
        .id(ElementId::Name(id.into()))
        .flex()
        .flex_none()
        .items_center()
        .gap(ui_px(3.))
        .px(ui_px(5.))
        .rounded(ui_px(3.))
        .border_1()
        .border_color(color("warning"))
        .text_size(scale::text(10.))
        .text_color(color("warning"))
        .aria_label("Runs code")
        .child("<>")
        .child("Runs code")
}

impl Workspace {
    pub(crate) fn render_library(&self, lib: &LibraryState, cx: &mut Context<Self>) -> AnyElement {
        if let Some(e) = lib.selected_entry().filter(|e| e.kind == Kind::Skill) {
            return self.render_skill_page(lib, e, cx);
        }
        div()
            .id("library")
            .flex()
            .size_full()
            .child(self.render_library_list(lib, cx))
            .child(div().flex().flex_col().flex_1().min_w_0().h_full().child({
                let run = lib
                    .selected
                    .as_ref()
                    .map_or_else(|| "none".to_string(), |(_, s)| s.clone());
                fade_slide(
                    SharedString::from(format!("library-preview-run-{run}")),
                    "library-preview-fade",
                    div()
                        .id("library-preview-fade")
                        .flex()
                        .flex_col()
                        .size_full()
                        .child(self.render_library_preview(lib, cx))
                        .test_support(),
                    8.,
                    PREVIEW_FADE,
                )
            }))
            .into_any_element()
    }

    fn render_library_list(&self, lib: &LibraryState, cx: &mut Context<Self>) -> impl IntoElement {
        let counts = lib.tab_counts();
        let listed = lib.index.ready().is_some();
        let tabs = Tab::ALL
            .into_iter()
            .zip(counts)
            .map(|(tab, n)| {
                let on = lib.tab == tab;
                div()
                    .id(SharedString::from(format!("library-tab-{}", tab.key())))
                    .flex()
                    .items_center()
                    .gap(ui_px(6.))
                    .pb(ui_px(8.))
                    .cursor_pointer()
                    .border_b_2()
                    .border_color(if on {
                        color("text-primary")
                    } else {
                        gpui_kit::transparent_black()
                    })
                    .role(Role::Tab)
                    .aria_label(format!("{} {n}", tab.label()))
                    .child(
                        div()
                            .text_color(color(if on { "text-primary" } else { "text-secondary" }))
                            .font_weight(weight(if on {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::NORMAL
                            }))
                            .child(tab.label()),
                    )
                    .when(listed, |t| {
                        t.child(
                            div()
                                .px(ui_px(6.))
                                .rounded(ui_px(8.))
                                .bg(color("surface-200"))
                                .text_size(scale::text(11.))
                                .text_color(color("text-secondary"))
                                .child(self.roll_text(
                                    format!("library-tab-count-{}", tab.key()),
                                    &n.to_string(),
                                    cx,
                                )),
                        )
                    })
                    .on_click(cx.listener(move |this, _, _, cx| this.library_tab(tab, cx)))
                    .test_support()
            })
            .collect::<Vec<_>>();
        let chips = std::iter::once(None)
            .chain(lib.divisions().into_iter().map(Some))
            .map(|division| {
                let on = lib.division == division;
                let key = division.as_deref().unwrap_or("all").to_lowercase();
                let label = division.clone().unwrap_or_else(|| "All".into());
                div()
                    .id(SharedString::from(format!("library-chip-{key}")))
                    .flex_none()
                    .px(ui_px(8.))
                    .h(scale::row(22.))
                    .flex()
                    .items_center()
                    .rounded(ui_px(11.))
                    .border_1()
                    .border_color(color(if on { "text-secondary" } else { "border-200" }))
                    .when(on, |c| c.bg(color("surface-300")))
                    .text_size(scale::text(12.))
                    .cursor_pointer()
                    .aria_label(label.clone())
                    .child(label)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.library_division(division.clone(), cx);
                    }))
                    .test_support()
            })
            .collect::<Vec<_>>();
        let body: AnyElement = match &lib.index {
            Load::Idle | Load::Loading => div()
                .p(ui_px(16.))
                .child(crate::ui::settings::help("Reading the library…"))
                .into_any_element(),
            Load::Failed(_) => div()
                .id("library-offline")
                .flex()
                .flex_col()
                .gap(ui_px(8.))
                .p(ui_px(16.))
                .aria_label(CANT_REACH)
                .child(
                    div()
                        .font_weight(weight(FontWeight::MEDIUM))
                        .child(CANT_REACH),
                )
                .child(crate::ui::settings::help(
                    "Crew reads the library from GitHub. Check your connection and try again.",
                ))
                .child(
                    div().flex().child(
                        Button::new("library-retry")
                            .outline()
                            .small()
                            .label("Try again")
                            .on_click(cx.listener(|this, _, _, cx| this.load_library(true, cx))),
                    ),
                )
                .test_support()
                .into_any_element(),
            Load::Ready(_) => {
                let items = lib.visible_items();
                if items.is_empty() {
                    div()
                        .id("library-empty")
                        .flex()
                        .flex_col()
                        .gap(ui_px(6.))
                        .p(ui_px(16.))
                        .aria_label(NOTHING_MATCHES)
                        .child(NOTHING_MATCHES)
                        .child(
                            link("library-search-clear")
                                .child("Clear the search")
                                .text_color(color("accent-blue"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.clear_library_search(window, cx);
                                    this.library_division(None, cx);
                                })),
                        )
                        .test_support()
                        .into_any_element()
                } else {
                    {
                        let row = scale::row(48.).as_f32() + ui_px(ROW_GAP).as_f32();
                        let bar = lib.selected_row().map(|to| {
                            let from = lib.select_from.unwrap_or(to);
                            let run = lib.selected.as_ref().map_or("", |(_, s)| s.as_str());
                            slide_between(
                                SharedString::from(format!("library-select-run-{run}")),
                                "library-select-bar",
                                div()
                                    .id("library-select-bar")
                                    .absolute()
                                    .left_0()
                                    .right_0()
                                    .h(scale::row(48.))
                                    .rounded(ui_px(6.))
                                    .bg(color("surface-300"))
                                    .test_support(),
                                from as f32 * row,
                                to as f32 * row,
                                HIGHLIGHT,
                            )
                        });
                        div()
                            .relative()
                            .flex()
                            .flex_col()
                            .gap(ui_px(ROW_GAP))
                            .children(bar)
                            .children(
                                items
                                    .into_iter()
                                    .map(|e| self.render_library_row(lib, e, cx)),
                            )
                    }
                    .into_any_element()
                }
            }
        };
        let footer = lib.footer(now_ms());
        div()
            .id("library-list")
            .flex()
            .flex_col()
            .flex_none()
            .w(ui_px(LIST_WIDTH))
            .h_full()
            .border_r_1()
            .border_color(color("border-100"))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(ui_px(12.))
                    .px(ui_px(16.))
                    .pt(scale::row(16.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(ui_px(6.))
                            .text_size(scale::text(12.))
                            .child(
                                link("library-back")
                                    .text_color(color("text-secondary"))
                                    .child("Agents")
                                    .on_click(cx.listener(|this, _, _, cx| this.close_library(cx))),
                            )
                            .child(div().text_color(color("text-tertiary")).child("›"))
                            .child(div().child("Add from library")),
                    )
                    .child(
                        div()
                            .id("library-title")
                            .text_size(scale::text(20.))
                            .font_weight(weight(FontWeight::SEMIBOLD))
                            .aria_label("Add from library")
                            .child("Add from library")
                            .test_support(),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(ui_px(20.))
                            .border_b_1()
                            .border_color(color("border-100"))
                            .children(tabs),
                    )
                    .child(
                        div()
                            .id("library-search")
                            .child(
                                Input::new(&lib.search)
                                    .small()
                                    .aria_label("Search the library")
                                    .prefix(
                                        Icon::new(IconName::Search)
                                            .size(ui_px(13.))
                                            .text_color(color("text-tertiary")),
                                    ),
                            )
                            .test_support(),
                    )
                    .when(lib.index.ready().is_some(), |col| {
                        col.child(div().flex().flex_wrap().gap(ui_px(6.)).children(chips))
                    }),
            )
            .child(
                div()
                    .id("library-rows")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px(ui_px(8.))
                    .py(scale::row(8.))
                    .child(body),
            )
            .when_some(footer, |col, footer| {
                col.child(
                    div()
                        .flex()
                        .items_center()
                        .px(ui_px(16.))
                        .h(scale::row(40.))
                        .border_t_1()
                        .border_color(color("border-100"))
                        .child(
                            div()
                                .id("library-footer")
                                .flex_1()
                                .text_size(scale::text(12.))
                                .text_color(color("text-secondary"))
                                .aria_label(footer.clone())
                                .child(footer)
                                .test_support(),
                        )
                        .child(
                            Button::new("library-refresh")
                                .ghost()
                                .xsmall()
                                .icon(IconName::RefreshCw)
                                .tooltip("Check the library again")
                                .on_click(
                                    cx.listener(|this, _, _, cx| this.load_library(true, cx)),
                                ),
                        ),
                )
            })
            .test_support()
    }

    fn render_library_row(
        &self,
        lib: &LibraryState,
        e: &IndexEntry,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let slug = e.slug.clone();
        let kind = e.kind;

        let added = match kind {
            Kind::Agent => lib.added.contains_key(&slug),
            Kind::Team => lib.team_added(e),
            Kind::Skill => false,
        };
        let installed = lib.installed.get(&slug);
        let right: AnyElement = if added && lib.just_added.contains(&slug) {
            fade_slide(
                SharedString::from(format!("library-badge-run-{slug}")),
                format!("library-badge-fade-{slug}"),
                added_badge(format!("library-row-{slug}-added"), "Added").test_support(),
                0.,
                BADGE_FADE,
            )
            .into_any_element()
        } else if let Some(done) = installed {
            added_badge(format!("library-row-{slug}-installed"), "Installed")
                .aria_label(super::skill::installed_label(done))
                .test_support()
                .into_any_element()
        } else if added {
            added_badge(format!("library-row-{slug}-added"), "Added")
                .test_support()
                .into_any_element()
        } else if kind == Kind::Team {
            div()
                .flex()
                .flex_none()
                .children(
                    lib.members(e)
                        .into_iter()
                        .enumerate()
                        .map(|(i, m)| div().when(i > 0, |d| d.ml(ui_px(-6.))).child(tile(m, 20.))),
                )
                .into_any_element()
        } else {
            div()
                .text_size(scale::text(11.))
                .text_color(color("text-tertiary"))
                .child(self.roll_text(
                    format!("library-row-tokens-{slug}"),
                    &format_tokens(e.tokens),
                    cx,
                ))
                .into_any_element()
        };
        div()
            .id(SharedString::from(format!("library-row-{slug}")))
            .flex()
            .items_center()
            .gap(ui_px(10.))
            .px(ui_px(8.))
            .h(scale::row(48.))
            .rounded(ui_px(6.))
            .cursor_pointer()
            .relative()
            .hover(|r| r.bg(color("surface-200")))
            .aria_label(e.name.clone())
            .child(tile(e, 32.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(ui_px(6.))
                            .child(
                                div()
                                    .truncate()
                                    .font_weight(weight(FontWeight::MEDIUM))
                                    .child(e.name.clone()),
                            )
                            .when(lib.runs_code(e), |r| {
                                r.child(
                                    runs_code_tag(format!("library-row-{slug}-runs"))
                                        .test_support(),
                                )
                            }),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(scale::text(12.))
                            .text_color(color("text-secondary"))
                            .child(e.description.clone()),
                    ),
            )
            .child(right)
            .on_click(cx.listener(move |this, _, window, cx| {
                this.select_library_item(kind, slug.clone(), window, cx);
            }))
            .test_support()
            .into_any_element()
    }

    pub(crate) fn render_library_preview(
        &self,
        lib: &LibraryState,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match lib.selected_entry() {
            None => div()
                .p(ui_px(32.))
                .child(crate::ui::settings::help(PICK_ONE))
                .into_any_element(),
            Some(e) if e.kind == Kind::Agent => {
                let contents = lib.contents.get(&(Kind::Agent, e.slug.clone()));
                let form = lib.add.as_ref().filter(|f| f.slug == e.slug);
                self.render_agent_preview(e, contents, form, cx)
            }
            Some(e) if e.kind == Kind::Team => self.render_team_preview(lib, e, cx),
            Some(e) => div()
                .id("library-preview")
                .p(ui_px(32.))
                .child(e.name.clone())
                .test_support()
                .into_any_element(),
        }
    }
}
