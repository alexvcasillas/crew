//! Pictures an agent attached to its run, under its reply, and a viewer.

use std::path::PathBuf;

use crew_core::event::Event;
use crew_core::ids::RunId;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{Disableable as _, Icon, IconName, Sizable as _, WindowExt as _};
use gpui_kit::*;

use super::workspace::Workspace;
use crate::model::LoggedEvent;
use crate::theme::color;
use crate::theme::scale::{self, ui_px, weight};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Picture {
    pub path: String,
    pub caption: String,
}

pub(super) fn pictures_of(events: &[LoggedEvent], run: RunId) -> Vec<Picture> {
    events
        .iter()
        .filter(|e| e.run == run)
        .filter_map(|e| match &e.event {
            Event::Image { path, caption } => Some(Picture {
                path: path.clone(),
                caption: caption.clone(),
            }),
            _ => None,
        })
        .collect()
}

/// The viewer's picture box, inside its 920 px dialog.
const VIEWER_W: f32 = 860.;

impl Workspace {
    pub(super) fn render_pictures(
        &self,
        run: RunId,
        pictures: Vec<Picture>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let n = pictures.len();
        let label = format!(
            "Checked by eye · {n} screenshot{}",
            if n == 1 { "" } else { "s" }
        );
        let thumbs = pictures.iter().enumerate().map(|(i, p)| {
            let all = pictures.clone();
            div()
                .id(SharedString::from(format!("run-image-{run}-{i}")))
                .flex()
                .flex_col()
                .gap(ui_px(6.))
                .w(ui_px(200.))
                .flex_none()
                .cursor_pointer()
                .aria_label(p.caption.clone())
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open_pictures(all.clone(), i, window, cx)
                }))
                .child(
                    div()
                        .h(ui_px(125.))
                        .rounded(ui_px(6.))
                        .border_1()
                        .border_color(color("border-200"))
                        .bg(color("surface-100"))
                        .overflow_hidden()
                        .hover(|d| d.border_color(color("text-tertiary")))
                        .child(
                            img(PathBuf::from(&p.path))
                                .w(ui_px(198.))
                                .h(ui_px(123.))
                                // Else the box takes the picture's own shape and crops it.
                                .aspect_ratio(198. / 123.)
                                .object_fit(ObjectFit::Contain),
                        ),
                )
                .child(
                    div()
                        .text_size(scale::text(12.))
                        .text_color(color("text-secondary"))
                        .truncate()
                        .child(p.caption.clone()),
                )
                .test_support()
        });
        div()
            .id(SharedString::from(format!("run-images-{run}")))
            .flex()
            .flex_col()
            .gap(scale::row(8.))
            .mt(scale::row(4.))
            .mb(scale::row(8.))
            .aria_label(label.clone())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(ui_px(6.))
                    .text_size(scale::text(12.))
                    .text_color(color("text-secondary"))
                    .child(Icon::new(IconName::Eye).size(ui_px(13.)))
                    .child(label),
            )
            .child(div().flex().flex_wrap().gap(ui_px(10.)).children(thumbs))
            .test_support()
            .into_any_element()
    }

    pub(super) fn open_pictures(
        &mut self,
        pictures: Vec<Picture>,
        at: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pictures = Some((pictures, at));
        let this = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _, cx| {
            let closed = this.clone();
            let dialog = dialog.w(ui_px(920.)).on_close(move |_, _, cx| {
                closed.update(cx, |ws, _| ws.pictures = None).ok();
            });
            let Some(ws) = this.upgrade() else {
                return dialog;
            };
            let Some((pictures, at)) = ws.read(cx).pictures.clone() else {
                return dialog;
            };
            let Some(shown) = pictures.get(at).cloned() else {
                return dialog;
            };
            let caption = format!("{} · {} of {}", shown.caption, at + 1, pictures.len());
            let step = |id: &'static str, icon: IconName, to: Option<usize>| {
                let this = this.clone();
                Button::new(id)
                    .ghost()
                    .small()
                    .icon(icon)
                    .disabled(to.is_none())
                    .on_click(move |_, _, cx| {
                        if let Some(to) = to {
                            this.update(cx, |ws, cx| {
                                if let Some((_, at)) = ws.pictures.as_mut() {
                                    *at = to;
                                }
                                cx.notify();
                            })
                            .ok();
                        }
                    })
            };
            let path = shown.path.clone();
            dialog.child(
                div()
                    .id("image-viewer")
                    .flex()
                    .flex_col()
                    .gap(scale::row(12.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(ui_px(8.))
                            // Clear of the dialog's close button.
                            .pr(ui_px(28.))
                            .child(
                                div()
                                    .id("image-viewer-caption")
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .font_weight(weight(FontWeight::MEDIUM))
                                    .aria_label(caption.clone())
                                    .child(caption)
                                    .test_support(),
                            )
                            .child(step(
                                "image-viewer-prev",
                                IconName::ChevronLeft,
                                at.checked_sub(1),
                            ))
                            .child(step(
                                "image-viewer-next",
                                IconName::ChevronRight,
                                (at + 1 < pictures.len()).then_some(at + 1),
                            ))
                            .child(
                                Button::new("image-viewer-open")
                                    .outline()
                                    .small()
                                    .label("Open in Preview")
                                    .on_click(move |_, _, cx| {
                                        cx.open_with_system(std::path::Path::new(&path))
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .w(ui_px(VIEWER_W))
                            .h(ui_px(540.))
                            .mx_auto()
                            .rounded(ui_px(8.))
                            .border_1()
                            .border_color(color("border-200"))
                            .bg(color("surface-100"))
                            .overflow_hidden()
                            .child(
                                img(PathBuf::from(&shown.path))
                                    .w(ui_px(VIEWER_W - 2.))
                                    .h(ui_px(538.))
                                    .aspect_ratio((VIEWER_W - 2.) / 538.)
                                    .object_fit(ObjectFit::Contain),
                            ),
                    )
                    .test_support(),
            )
        });
        cx.notify();
    }
}
