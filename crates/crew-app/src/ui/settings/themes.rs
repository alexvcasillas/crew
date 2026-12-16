use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui_kit::component::Sizable as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::switch::Switch;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::Jump;
use super::theme_editor::{ThemeEditor, copy_of};
use super::theme_preview::{preview, swatch};
use crate::theme::model::{Base, Kind, Theme, to_hex};
use crate::theme::scale::{self, ui_px, weight};
use crate::theme::store::{self, pick_for, unique_name};
use crate::theme::{self, color};
use crate::ui::workspace::Workspace;

const LIST_WIDTH: f32 = 320.;

pub enum FileAsk {
    Open,
    /// With the file name to suggest.
    Save(String),
}

pub type ThemeFiles = Rc<dyn Fn(FileAsk, &mut App) -> Task<Option<PathBuf>>>;

pub fn native_theme_files() -> ThemeFiles {
    Rc::new(|ask, cx: &mut App| {
        let asked = match ask {
            FileAsk::Open => cx.prompt_for_paths(PathPromptOptions {
                files: true,
                directories: false,
                multiple: false,
                prompt: Some("Import".into()),
            }),
            FileAsk::Save(name) => {
                let dir = std::env::var_os("HOME").map_or_else(PathBuf::new, PathBuf::from);
                let saved = cx.prompt_for_new_path(&dir, Some(&name));
                return cx.spawn(async move |_| saved.await.ok().and_then(Result::ok).flatten());
            }
        };
        cx.spawn(async move |_| {
            asked
                .await
                .ok()
                .and_then(Result::ok)
                .flatten()
                .and_then(|p| p.into_iter().next())
        })
    })
}

#[derive(Default)]
pub struct ThemesPage {
    /// What the preview shows; the theme in use until you click another.
    pub selected: Option<String>,
    pub editor: Option<ThemeEditor>,
    pub import: Option<ImportSheet>,
}

pub struct ImportSheet {
    pub theme: Result<Theme, String>,
    /// The name in the file, when it was taken and the theme got another.
    pub renamed_from: Option<String>,
}

impl Workspace {
    #[cfg(test)]
    pub(crate) fn previewed_theme(&self, cx: &App) -> Theme {
        self.previewed(cx)
    }

    #[cfg(test)]
    pub(crate) fn set_theme_files(&mut self, files: ThemeFiles) {
        self.theme_files = files;
    }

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
        if let Some(draft) = self.theme_draft() {
            return draft;
        }
        self.settings
            .as_ref()
            .and_then(|s| s.themes.selected.as_deref())
            .and_then(|id| theme::find_theme(id, cx))
            .or_else(|| theme::find_theme(&theme::current_theme_id(), cx))
            .unwrap_or_else(|| crate::theme::model::built_ins().swap_remove(0))
    }

    fn new_theme(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let copy = copy_of(&self.previewed(cx), cx);
        self.edit_theme(copy, true, window, cx);
    }

    fn edit_mine(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(t) = theme::find_theme(&id, cx).filter(|t| !t.built_in) {
            self.edit_theme(t, false, window, cx);
        }
    }

    fn import_theme(&mut self, cx: &mut Context<Self>) {
        let asked = (self.theme_files)(FileAsk::Open, cx);
        cx.spawn(async move |this, cx| {
            if let Some(path) = asked.await {
                this.update(cx, |this, cx| this.import_theme_file(&path, cx))
                    .ok();
            }
        })
        .detach();
    }

    /// Ignored while a theme is being edited, so its edits aren't lost.
    pub(crate) fn theme_file_dropped(&mut self, path: &Path, cx: &mut Context<Self>) {
        if self.theme_draft().is_none() {
            self.import_theme_file(path, cx);
        }
    }

    fn import_theme_file(&mut self, path: &Path, cx: &mut Context<Self>) {
        let taken: Vec<String> = theme::all_themes(cx).into_iter().map(|t| t.name).collect();
        let sheet = match store::import(path, &[]) {
            Ok(mut t) => {
                let original = t.name.clone();
                t.name = unique_name(&original, &taken);
                ImportSheet {
                    renamed_from: (t.name != original).then_some(original),
                    theme: Ok(t),
                }
            }
            Err(reason) => ImportSheet {
                theme: Err(reason),
                renamed_from: None,
            },
        };
        if let Some(page) = self.settings.as_mut().map(|s| &mut s.themes) {
            page.editor = None;
            page.import = Some(sheet);
        }
        cx.notify();
    }

    fn close_import(&mut self, cx: &mut Context<Self>) {
        if let Some(page) = self.settings.as_mut().map(|s| &mut s.themes) {
            page.import = None;
        }
        cx.notify();
    }

    fn add_imported(&mut self, cx: &mut Context<Self>) {
        let Some(theme) = self
            .settings
            .as_mut()
            .and_then(|s| s.themes.import.take())
            .and_then(|sheet| sheet.theme.ok())
        else {
            return;
        };
        self.select_theme(&theme.id, cx);
        theme::save_theme(theme, cx);
    }

    fn render_import_sheet(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let sheet = self.settings.as_ref()?.themes.import.as_ref()?;
        let close = Button::new("import-cancel")
            .ghost()
            .label("Cancel")
            .on_click(cx.listener(|this, _, _, cx| this.close_import(cx)));
        let frame = div()
            .id("import-sheet")
            .flex()
            .flex_col()
            .gap(ui_px(10.))
            .p(ui_px(12.))
            .rounded(ui_px(8.))
            .border_1()
            .border_color(color("border-200"))
            .bg(color("surface-raised"));
        let body = match &sheet.theme {
            Err(reason) => {
                let text = format!("Crew can't use this file. {reason}");
                frame
                    .aria_label("Import")
                    .child(
                        div()
                            .id("import-error")
                            .text_color(color("danger"))
                            .aria_label(text.clone())
                            .child(text)
                            .test_support(),
                    )
                    .child(div().flex().justify_end().child(close))
            }
            Ok(t) => frame
                .aria_label(format!("Import {}", t.name))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(ui_px(10.))
                        .child(swatch(t))
                        .child(
                            div()
                                .font_weight(weight(FontWeight::SEMIBOLD))
                                .child(t.name.clone()),
                        ),
                )
                .when_some(sheet.renamed_from.as_ref(), |f, was| {
                    f.child(help_text(format!(
                        "A theme is already called {was}, so this one is {}.",
                        t.name
                    )))
                })
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(ui_px(4.))
                        .children(Base::ALL.iter().map(|&b| {
                            let c = t.colors.get(b);
                            div()
                                .flex()
                                .items_center()
                                .gap(ui_px(8.))
                                .text_size(scale::text(12.))
                                .child(
                                    div()
                                        .size(ui_px(12.))
                                        .rounded(ui_px(3.))
                                        .border_1()
                                        .border_color(color("border-200"))
                                        .bg(c),
                                )
                                .child(div().flex_1().child(b.label()))
                                .child(div().text_color(color("text-secondary")).child(to_hex(c)))
                        })),
                )
                .child(
                    div()
                        .flex()
                        .justify_end()
                        .gap(ui_px(8.))
                        .child(close)
                        .child(
                            Button::new("import-add")
                                .primary()
                                .label("Add to My themes")
                                .on_click(cx.listener(|this, _, _, cx| this.add_imported(cx))),
                        ),
                ),
        };
        Some(body.test_support().into_any_element())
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
        let editor = self.render_theme_editor(cx);
        let editing = editor.is_some();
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
            .children(self.render_import_sheet(cx))
            .children(editor)
            .when(!editing, |list| {
                list.child(section(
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
                            col.child(self.picker(
                                Kind::Light,
                                &all,
                                &pick_for(&choice, Kind::Light, &all),
                                cx,
                            ))
                            .child(self.picker(
                                Kind::Dark,
                                &all,
                                &pick_for(&choice, Kind::Dark, &all),
                                cx,
                            ))
                        }),
                ))
            })
            .when(!editing, |list| {
                list.child(section(
                    &jump,
                    "field-themes-theme",
                    div()
                        .flex()
                        .flex_col()
                        .gap(ui_px(16.))
                        .child(group("Built in", built_ins))
                        .child(group("My themes", mine))
                        .child(
                            div()
                                .flex()
                                .gap(ui_px(8.))
                                .child(
                                    Button::new("themes-new")
                                        .ghost()
                                        .label("New theme")
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.new_theme(window, cx);
                                        })),
                                )
                                .child(
                                    Button::new("themes-import")
                                        .ghost()
                                        .label("Import…")
                                        .on_click(
                                            cx.listener(|this, _, _, cx| this.import_theme(cx)),
                                        ),
                                ),
                        ),
                ))
            })
            .test_support();
        div()
            .id("settings-themes")
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                if let Some(path) = paths.paths().first() {
                    this.theme_file_dropped(path, cx);
                }
            }))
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
        let row = div()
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
            .test_support();
        if t.built_in {
            return row.into_any_element();
        }
        let id = t.id.clone();
        div()
            .flex()
            .items_center()
            .gap(ui_px(4.))
            .child(div().flex_1().min_w_0().child(row))
            .child(
                Button::new(SharedString::from(format!("themes-edit-{}", t.id)))
                    .ghost()
                    .small()
                    .label("Edit")
                    .accessibility_label(format!("Edit {}", t.name))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.edit_mine(id.clone(), window, cx);
                    })),
            )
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

fn help_text(text: String) -> Div {
    div()
        .max_w(ui_px(super::general::PAGE_WIDTH))
        .text_size(scale::text(12.))
        .text_color(color("text-tertiary"))
        .child(text)
}

fn help(text: &'static str) -> Div {
    div()
        .max_w(ui_px(super::general::PAGE_WIDTH))
        .text_size(scale::text(12.))
        .text_color(color("text-tertiary"))
        .child(text)
}
