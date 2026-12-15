use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{Disableable as _, Sizable as _};
use gpui_kit::*;

use super::colour_picker::{ColourWell, colour_well};
use super::themes::FileAsk;
use crate::prefs::ThemeChoice;
use crate::theme::model::{Base, Kind, Theme, contrast, parse_hex, to_hex};
use crate::theme::scale::{self, ui_px, weight};
use crate::theme::store::{export, unique_name};
use crate::theme::{self, color};
use crate::ui::workspace::Workspace;

pub const READABLE: f32 = 4.5;

pub struct ThemeEditor {
    pub draft: Theme,
    /// Not in My themes until Save.
    pub is_new: bool,
    pub name_error: Option<String>,
    pub menu_open: bool,
    name: Entity<InputState>,
    colours: Vec<(Base, Entity<InputState>, ColourWell)>,
    _subscriptions: Vec<Subscription>,
}

/// `"{name} copy"`, made unique; a new id; never built in.
pub fn copy_of(theme: &Theme, cx: &App) -> Theme {
    let taken: Vec<String> = theme::all_themes(cx).into_iter().map(|t| t.name).collect();
    Theme {
        id: uuid::Uuid::new_v4().to_string(),
        name: unique_name(&format!("{} copy", theme.name), &taken),
        built_in: false,
        ..theme.clone()
    }
}

fn name_error(name: &str, id: &str, cx: &App) -> Option<String> {
    let name = name.trim();
    if name.is_empty() {
        return Some("A theme needs a name".into());
    }
    theme::all_themes(cx)
        .into_iter()
        .find(|t| t.id != id && t.name.eq_ignore_ascii_case(name))
        .map(|t| format!("A theme is already called {}", t.name))
}

impl Workspace {
    fn editor(&self) -> Option<&ThemeEditor> {
        self.settings.as_ref()?.themes.editor.as_ref()
    }

    fn editor_mut(&mut self) -> Option<&mut ThemeEditor> {
        self.settings.as_mut()?.themes.editor.as_mut()
    }

    pub(crate) fn theme_draft(&self) -> Option<Theme> {
        self.editor().map(|e| e.draft.clone())
    }

    pub(super) fn edit_theme(
        &mut self,
        draft: Theme,
        is_new: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = cx.new(|cx| InputState::new(window, cx).default_value(draft.name.clone()));
        let mut subscriptions = vec![cx.subscribe(&name, |this, input, event, cx| {
            if matches!(event, InputEvent::Change) {
                let value = input.read(cx).value().to_string();
                this.theme_name_changed(value, cx);
            }
        })];
        let swatches: Vec<Hsla> = theme::all_themes(cx)
            .iter()
            .filter(|t| t.id != draft.id)
            .map(|t| t.colors.accent.into())
            .collect();
        let mut colours = Vec::new();
        for base in Base::ALL {
            let value = draft.colors.get(base);
            let hex = cx.new(|cx| InputState::new(window, cx).default_value(to_hex(value)));
            subscriptions.push(cx.subscribe_in(
                &hex,
                window,
                move |this, input, event, window, cx| {
                    if matches!(event, InputEvent::Change)
                        && let Some(c) = parse_hex(input.read(cx).value().trim())
                    {
                        this.theme_colour_changed(base, c, false, window, cx);
                    }
                },
            ));
            let (well, subscription) = colour_well(
                value,
                swatches.clone(),
                window,
                cx,
                move |this: &mut Workspace, c, window, cx| {
                    this.theme_colour_changed(base, c, true, window, cx);
                },
            );
            subscriptions.push(subscription);
            colours.push((base, hex, well));
        }
        let id = draft.id.clone();
        if let Some(page) = self.settings.as_mut().map(|s| &mut s.themes) {
            page.selected = Some(id);
            page.import = None;
            page.editor = Some(ThemeEditor {
                draft,
                is_new,
                name_error: None,
                menu_open: false,
                name,
                colours,
                _subscriptions: subscriptions,
            });
        }
        cx.notify();
    }

    fn theme_name_changed(&mut self, value: String, cx: &mut Context<Self>) {
        let Some(id) = self.editor().map(|e| e.draft.id.clone()) else {
            return;
        };
        let error = name_error(&value, &id, cx);
        if let Some(e) = self.editor_mut() {
            e.draft.name = value.trim().to_string();
            e.name_error = error;
        }
        cx.notify();
    }

    fn theme_colour_changed(
        &mut self,
        base: Base,
        value: Rgba,
        from_well: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(e) = self.editor_mut() else {
            return;
        };
        if to_hex(e.draft.colors.get(base)) == to_hex(value) {
            return;
        }
        e.draft.set_base(base, value);
        let Some((_, hex, well)) = e.colours.iter().find(|(b, _, _)| *b == base) else {
            return;
        };
        if from_well {
            hex.update(cx, |h, cx| h.set_value(to_hex(value), window, cx));
        } else {
            well.set(value, window, cx);
        }
        cx.notify();
    }

    fn close_editor(&mut self, cx: &mut Context<Self>) {
        if let Some(page) = self.settings.as_mut().map(|s| &mut s.themes) {
            page.editor = None;
        }
        cx.notify();
    }

    fn save_edited_theme(&mut self, cx: &mut Context<Self>) {
        let Some(e) = self.editor() else {
            return;
        };
        if e.name_error.is_some() {
            return;
        }
        let draft = e.draft.clone();
        self.close_editor(cx);
        theme::save_theme(draft, cx);
    }

    fn delete_edited_theme(&mut self, cx: &mut Context<Self>) {
        let Some(e) = self.editor() else {
            return;
        };
        let (id, is_new) = (e.draft.id.clone(), e.is_new);
        self.close_editor(cx);
        if let Some(page) = self.settings.as_mut().map(|s| &mut s.themes) {
            page.selected = None;
        }
        if !is_new {
            theme::delete_theme(&id, cx);
        }
    }

    fn duplicate_edited_theme(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = self.theme_draft() else {
            return;
        };
        let copy = copy_of(&draft, cx);
        self.edit_theme(copy, true, window, cx);
    }

    fn export_edited_theme(&mut self, cx: &mut Context<Self>) {
        let Some(draft) = self.theme_draft() else {
            return;
        };
        if let Some(e) = self.editor_mut() {
            e.menu_open = false;
        }
        let asked = (self.theme_files)(FileAsk::Save(format!("{}.crewtheme", draft.name)), cx);
        cx.spawn(async move |_, cx| {
            let Some(path) = asked.await else {
                return;
            };
            let written = cx
                .background_executor()
                .spawn(async move { export(&draft, &path) })
                .await;
            if let Err(e) = written {
                eprintln!("crew: theme not exported: {e}");
            }
        })
        .detach();
        cx.notify();
    }

    pub(super) fn render_theme_editor(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let e = self.editor()?;
        let ratio = contrast(e.draft.colors.text, e.draft.colors.background);
        let header = div()
            .flex()
            .items_center()
            .gap(ui_px(8.))
            .child(
                div()
                    .id("theme-name")
                    .flex_1()
                    .min_w_0()
                    .child(Input::new(&e.name))
                    .test_support(),
            )
            .child(
                Button::new("theme-menu")
                    .ghost()
                    .label("…")
                    .accessibility_label("More")
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(e) = this.editor_mut() {
                            e.menu_open = !e.menu_open;
                        }
                        cx.notify();
                    })),
            );
        let menu = e.menu_open.then(|| {
            div()
                .flex()
                .flex_col()
                .p(ui_px(4.))
                .rounded(ui_px(8.))
                .border_1()
                .border_color(color("border-200"))
                .bg(color("surface-raised"))
                .child(
                    menu_item("theme-duplicate", "Duplicate", false)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.duplicate_edited_theme(window, cx);
                        }))
                        .test_support(),
                )
                .child(
                    menu_item("theme-export", "Export…", false)
                        .on_click(cx.listener(|this, _, _, cx| this.export_edited_theme(cx)))
                        .test_support(),
                )
                .child(
                    menu_item("theme-delete", "Delete", true)
                        .on_click(cx.listener(|this, _, _, cx| this.delete_edited_theme(cx)))
                        .test_support(),
                )
        });
        let rows = e.colours.iter().map(|(base, hex, well)| {
            div()
                .flex()
                .items_center()
                .gap(ui_px(10.))
                .child(div().flex_1().child(base.label()))
                .child(
                    div()
                        .id(SharedString::from(format!("theme-colour-{}", base.key())))
                        .flex_none()
                        .child(well.render(&format!("{} colour", base.label())))
                        .test_support(),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("theme-hex-{}", base.key())))
                        .w(ui_px(110.))
                        .flex_none()
                        .child(Input::new(hex).small())
                        .test_support(),
                )
        });
        let warning = (ratio < READABLE).then(|| {
            let text = format!("Text is hard to read on Background ({ratio:.1} : 1)");
            div()
                .id("theme-contrast-warning")
                .text_size(scale::text(12.))
                .text_color(color("warning"))
                .aria_label(text.clone())
                .child(text)
                .test_support()
        });
        let kind_note = kind_note(&e.draft, &theme::choice(cx)).map(|text| {
            div()
                .id("theme-kind-note")
                .text_size(scale::text(12.))
                .text_color(color("warning"))
                .aria_label(text)
                .child(text)
                .test_support()
        });
        let name_error = e.name_error.clone().map(|text| {
            div()
                .id("theme-name-error")
                .text_size(scale::text(12.))
                .text_color(color("danger"))
                .aria_label(text.clone())
                .child(text)
                .test_support()
        });
        Some(
            div()
                .id("theme-editor")
                .flex()
                .flex_col()
                .gap(ui_px(12.))
                .child(
                    div()
                        .text_size(scale::text(12.))
                        .font_weight(weight(FontWeight::MEDIUM))
                        .text_color(color("text-secondary"))
                        .child(if e.is_new { "New theme" } else { "Edit theme" }),
                )
                .child(header)
                .children(menu)
                .children(name_error)
                .child(div().flex().flex_col().gap(ui_px(8.)).children(rows))
                .children(warning)
                .children(kind_note)
                .child(
                    div()
                        .flex()
                        .justify_end()
                        .gap(ui_px(8.))
                        .child(
                            Button::new("theme-cancel")
                                .ghost()
                                .label("Cancel")
                                .on_click(cx.listener(|this, _, _, cx| this.close_editor(cx))),
                        )
                        .child(
                            Button::new("theme-save")
                                .primary()
                                .label("Save")
                                .disabled(e.name_error.is_some())
                                .on_click(cx.listener(|this, _, _, cx| this.save_edited_theme(cx))),
                        ),
                )
                .test_support()
                .into_any_element(),
        )
    }
}

/// When the theme is a Match the system pick but no longer of that pick's kind.
fn kind_note(draft: &Theme, choice: &ThemeChoice) -> Option<&'static str> {
    match draft.kind() {
        Kind::Light if choice.dark == draft.id => {
            Some("This theme is now light, so it can't be your dark-mode theme")
        }
        Kind::Dark if choice.light == draft.id => {
            Some("This theme is now dark, so it can't be your light-mode theme")
        }
        _ => None,
    }
}

fn menu_item(id: &'static str, label: &'static str, danger: bool) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .h(scale::row(28.))
        .px(ui_px(8.))
        .rounded(ui_px(6.))
        .cursor_pointer()
        .hover(|row| row.bg(color("surface-200")))
        .text_color(color(if danger { "danger" } else { "text-primary" }))
        .role(Role::Button)
        .aria_label(label)
        .child(label)
}
