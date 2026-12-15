//! The well opens the kit's picker: hue, saturation and lightness, a hex field, and the
//! other themes' accents as swatches.

use gpui_kit::component::color_picker::{ColorPicker, ColorPickerEvent, ColorPickerState};
use gpui_kit::*;

use crate::theme::model::{parse_hex, to_hex};
use crate::ui::workspace::Workspace;

pub struct ColourWell {
    state: Entity<ColorPickerState>,
    swatches: Vec<Hsla>,
}

impl ColourWell {
    pub fn set(&self, value: Rgba, window: &mut Window, cx: &mut App) {
        self.state
            .update(cx, |s, cx| s.set_value(Hsla::from(value), window, cx));
    }

    pub fn render(&self, label: &str) -> impl IntoElement {
        ColorPicker::new(&self.state)
            .featured_colors(self.swatches.clone())
            .accessibility_label(label.to_string())
    }
}

pub fn colour_well(
    value: Rgba,
    swatches: Vec<Hsla>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
    on_change: impl Fn(&mut Workspace, Rgba, &mut Window, &mut Context<Workspace>) + 'static,
) -> (ColourWell, Subscription) {
    let state = cx.new(|cx| ColorPickerState::new(window, cx).default_value(Hsla::from(value)));
    let subscription = cx.subscribe_in(&state, window, move |this, _, event, window, cx| {
        let ColorPickerEvent::Change(Some(c)) = event else {
            return;
        };
        // Through hex, so a picked colour lands on the same 8-bit value a typed one would.
        if let Some(c) = parse_hex(&to_hex(c.to_rgb())) {
            on_change(this, c, window, cx);
        }
    });
    (ColourWell { state, swatches }, subscription)
}
