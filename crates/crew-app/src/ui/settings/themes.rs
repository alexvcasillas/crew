use gpui_kit::component::switch::Switch;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::Jump;
use super::theme_preview::{preview, swatch};
use crate::theme::model::{Kind, Theme};
use crate::theme::scale::{self, ui_px, weight};
use crate::theme::{self, color};
use crate::ui::workspace::Workspace;

const LIST_WIDTH: f32 = 320.;

#[derive(Default)]
pub struct ThemesPage {
    /// What the preview shows; the theme in use until you click another.
    pub selected: Option<String>,
}

impl Workspace {
    fn themes_page_mut(&mut self) -> Option<&mut ThemesPage> {
        self.settings.as_mut().map(|s| &mut s.themes)
    }

    fn select_theme(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(page) = self.themes_page_mut() {
            page.selected = Some(id.to_string());
        }
        cx.notify();
    }

    fn click_theme(&mut self, id: String, cx: &mut Context<Self>) {
        self.select_theme(&id, cx);
        theme::click_theme(&id, cx);
    }

    fn pick_for(&mut self, kind: Kind, id: String, cx: &mut Context<Self>) {
        self.select_theme(&id, cx);
        let mut c = theme::choice(cx);
        match kind {
            Kind::Light => c.light = id,
            Kind::Dark => c.dark = id,
        }
        theme::set_choice(c, cx);
    }

    fn previewed(&self, cx: &App) -> Theme {
        self.settings
            .as_ref()
            .and_then(|s| s.themes.selected.as_deref())
            .and_then(|id| theme::find_theme(id, cx))
            .or_else(|| theme::find_theme(&theme::current_theme_id(), cx))
            .unwrap_or_else(|| crate::theme::model::built_ins().swap_remove(0))
    }

    pub(super) fn render_themes_page(&self, cx: &mut Context<Self>) -> AnyElement {
        let jump = self.jump(cx);
        let shown = self.previewed(cx);
        let all = theme::all_themes(cx);
        let choice = theme::choice(cx);
        let in_use = theme::current_theme_id();
        let rows = |built_in: bool, cx: &mut Context<Self>| -> Vec<AnyElement> {
            all.iter()
                .filter(|t| t.built_in == built_in)
                .map(|t| self.theme_row(t, t.id == shown.id, t.id == in_use, cx))
                .collect()
        };
        let built_ins = rows(true, cx);
        let mine = rows(false, cx);
        let list = div()
            .id("themes-list")
            .flex()
            .flex_col()
            .flex_none()
            .w(ui_px(LIST_WIDTH))
            .h_full()
            .overflow_y_scroll()
            .track_scroll(jump.scroll())
            .px(ui_px(24.))
            .py(ui_px(24.))
            .gap(ui_px(20.))
            .child(
                div()
                    .text_size(scale::text(24.))
                    .line_height(scale::line(32.))
                    .font_weight(weight(FontWeight::SEMIBOLD))
                    .child("Themes"),
            )
            .child(section(
                &jump,
                "field-themes-match-system",
                div()
                    .flex()
                    .flex_col()
                    .gap(ui_px(12.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(ui_px(12.))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .font_weight(weight(FontWeight::MEDIUM))
                                            .child("Match the system"),
                                    )
                                    .child(help("Switch with macOS between light and dark.")),
                            )
                            .child(
                                div().flex_none().child(
                                    Switch::new("themes-match-system")
                                        .checked(choice.match_system)
                                        .accessibility_label("Match the system")
                                        .on_click(|on, _, cx| theme::set_match_system(*on, cx)),
                                ),
                            ),
                    )
                    .when(choice.match_system, |col| {
                        col.child(self.picker(Kind::Light, &all, &choice.light, cx))
                            .child(self.picker(Kind::Dark, &all, &choice.dark, cx))
                    }),
            ))
            .child(section(
                &jump,
                "field-themes-theme",
                div()
                    .flex()
                    .flex_col()
                    .gap(ui_px(16.))
                    .child(group("Built in", built_ins))
                    .child(group("My themes", mine)),
            ))
            .test_support();
        div()
            .id("settings-themes")
            .flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(list)
            .child(
                div()
                    .id("themes-preview-pane")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .overflow_y_scroll()
                    .p(ui_px(24.))
                    .border_l_1()
                    .border_color(color("border-100"))
                    .child(preview(&shown)),
            )
            .test_support()
            .into_any_element()
    }

    fn theme_row(
        &self,
        t: &Theme,
        selected: bool,
        in_use: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = t.id.clone();
        div()
            .id(SharedString::from(format!("themes-row-{}", t.id)))
            .flex()
            .items_center()
            .gap(ui_px(10.))
            .h(scale::row(34.))
            .px(ui_px(8.))
            .rounded(ui_px(6.))
            .cursor_pointer()
            .when(selected, |row| row.bg(color("surface-300")))
            .hover(|row| row.bg(color("surface-200")))
            .role(Role::Button)
            .aria_label(t.name.clone())
            .child(swatch(t))
            .child(div().flex_1().min_w_0().truncate().child(t.name.clone()))
            .when(in_use, |row| {
                row.child(
                    div()
                        .text_size(scale::text(12.))
                        .text_color(color("text-tertiary"))
                        .child("In use"),
                )
            })
            .on_click(cx.listener(move |this, _, _, cx| this.click_theme(id.clone(), cx)))
            .test_support()
            .into_any_element()
    }

    fn picker(
        &self,
        kind: Kind,
        all: &[Theme],
        picked: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (key, title) = match kind {
            Kind::Light => ("light", "Light mode"),
            Kind::Dark => ("dark", "Dark mode"),
        };
        let chips = all.iter().filter(|t| t.kind() == kind).map(|t| {
            let id = t.id.clone();
            let chosen = t.id == picked;
            div()
                .id(SharedString::from(format!("themes-pick-{key}-{}", t.id)))
                .flex()
                .items_center()
                .gap(ui_px(6.))
                .h(scale::row(28.))
                .pl(ui_px(4.))
                .pr(ui_px(8.))
                .rounded(ui_px(6.))
                .border_1()
                .border_color(color(if chosen { "accent-blue" } else { "border-200" }))
                .cursor_pointer()
                .hover(|chip| chip.bg(color("surface-200")))
                .role(Role::Button)
                .aria_label(if chosen {
                    format!("{} (selected)", t.name)
                } else {
                    t.name.clone()
                })
                .child(swatch(t))
                .child(div().text_size(scale::text(12.)).child(t.name.clone()))
                .on_click(cx.listener(move |this, _, _, cx| this.pick_for(kind, id.clone(), cx)))
                .test_support()
        });
        div()
            .id(SharedString::from(format!("themes-pick-{key}")))
            .flex()
            .flex_col()
            .gap(ui_px(6.))
            .child(
                div()
                    .text_size(scale::text(12.))
                    .text_color(color("text-secondary"))
                    .child(title),
            )
            .child(div().flex().flex_wrap().gap(ui_px(6.)).children(chips))
            .test_support()
            .into_any_element()
    }
}

fn section(jump: &Jump, id: &'static str, content: impl IntoElement) -> impl IntoElement {
    div()
        .id(id)
        .relative()
        .children(jump.mark(id))
        .pt(scale::row(12.))
        .border_t_1()
        .border_color(color("border-100"))
        .child(content)
        .test_support()
}

fn group(title: &'static str, rows: Vec<AnyElement>) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(ui_px(2.))
        .child(
            div()
                .pb(ui_px(4.))
                .text_size(scale::text(12.))
                .font_weight(weight(FontWeight::MEDIUM))
                .text_color(color("text-secondary"))
                .child(title),
        )
        .when(rows.is_empty(), |g| g.child(help("None yet.")))
        .children(rows)
}

fn help(text: &'static str) -> Div {
    div()
        .text_size(scale::text(12.))
        .text_color(color("text-tertiary"))
        .child(text)
}
