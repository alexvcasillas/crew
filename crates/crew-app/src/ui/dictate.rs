//! Speaking into the message box, and the words Hex likely misheard.

use std::cell::Cell;
use std::ops::Range;
use std::rc::Rc;

use gpui_kit::component::button::{Button, ButtonCustomVariant, ButtonVariants as _};
use gpui_kit::component::input::TextareaState;
use gpui_kit::component::{Icon, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::composer::{Composer, FOOTER_BUTTON, mentioned};
use super::mention_menu::{MENU_GAP, mention_at, opens_below};
use super::slash_menu::slash_at;
use super::voice::{Mic, Voice, level_bars, recorded_time};
use crate::theme::color;
use crate::theme::scale::{self, code_family, ui_px};
use crate::voice::names::{self, Known, Mark};
use crate::voice::talk::Trouble;

actions!(
    dictate,
    [
        /// Stop recording and forget it.
        CancelDictation,
    ]
);

pub(super) const DICTATING_CONTEXT: &str = "Dictating";
const MIC: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="9" y="2" width="6" height="12" rx="3"/><path d="M5 11a7 7 0 0 0 14 0"/><path d="M12 18v4"/></svg>"#;
/// Until Hex records.
pub(super) const GETTING_READY: &str = "Getting ready";
const MARK_MENU_WIDTH: f32 = 240.;
const MARK_ROW: f32 = 28.;

pub(crate) fn bindings() -> Vec<KeyBinding> {
    // With ⌃, which is down while you hold ⌃V.
    ["escape", "ctrl-escape"]
        .into_iter()
        .flat_map(|key| {
            ["Dictating", "Dictating > Input"]
                .map(|context| KeyBinding::new(key, CancelDictation, Some(context)))
        })
        .collect()
}

pub(super) fn mic_icon() -> Icon {
    Icon::default().data(MIC).size(ui_px(14.))
}

/// A button that is on, also under the pointer.
pub(super) fn lit(cx: &App) -> ButtonCustomVariant {
    ButtonCustomVariant::new(cx)
        .color(color("info-subtle"))
        .foreground(color("accent-blue"))
        .hover(color("info-subtle"))
        .active(color("info-subtle"))
}

/// Why it can't listen, and the button that helps.
pub(super) fn trouble_says(why: Trouble, opening: bool) -> (&'static str, &'static str) {
    match why {
        Trouble::NoHex => (
            "Speaking to Crew needs Hex, a free app that turns speech into text on your Mac.",
            "Get Hex",
        ),
        Trouble::NotRunning if opening => ("Opening Hex…", "Try again"),
        Trouble::NotRunning => ("Hex isn't running.", "Open Hex"),
        Trouble::Busy => ("Hex is busy with another dictation.", "Try again"),
        Trouble::Failed => ("Hex couldn't listen.", "Try again"),
        Trouble::Nothing => ("Didn't hear anything.", "Try again"),
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct MenuSpot {
    left: Pixels,
    /// From the top of the text's area, or from its bottom when it opens above the word.
    from_top: Option<Pixels>,
    from_bottom: Pixels,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct MarkMenu {
    /// Where its mark starts.
    at: usize,
    /// "Keep" is highlighted, not "Use".
    keep: bool,
}

pub(super) struct Speech {
    voice: Option<Entity<Voice>>,
    mic: Mic,
    focus: FocusHandle,
    marks: Vec<Mark>,
    /// The text `marks` are in.
    marked: String,
    menu: Option<MarkMenu>,
    cursor: usize,
    spot: Rc<Cell<Option<MenuSpot>>>,
    /// What is written was spoken, at least in part.
    dictated: bool,
    _subscriptions: Vec<Subscription>,
}

impl Speech {
    pub(super) fn new(
        input: &Entity<TextareaState>,
        window: &mut Window,
        cx: &mut Context<Composer>,
    ) -> Self {
        let focus = cx.focus_handle();
        let lost = cx.on_focus_out(&focus, window, |this, _, _, cx| this.let_go(cx));
        let moved = cx.observe(input, |this, _, cx| this.cursor_moved(cx));
        Self {
            voice: None,
            mic: Mic::Off,
            focus,
            marks: Vec::new(),
            marked: String::new(),
            menu: None,
            cursor: 0,
            spot: Rc::default(),
            dictated: false,
            _subscriptions: vec![lost, moved],
        }
    }

    pub(super) fn forget(&mut self) {
        self.marks.clear();
        self.marked.clear();
        self.menu = None;
        self.dictated = false;
    }
}

impl Composer {
    pub(super) fn set_voice(
        &mut self,
        voice: Entity<Voice>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let changed = cx.observe_in(&voice, window, |this, voice, window, cx| {
            let mic = voice.read(cx).mic(cx.entity_id());
            let was = std::mem::replace(&mut this.speech.mic, mic);
            let active = |mic| matches!(mic, Mic::Listening { .. } | Mic::Finishing);
            if active(mic) && !active(was) {
                this.speech.menu = None;
                this.speech.focus.focus(window, cx);
            } else if active(was) && !active(mic) && this.speech.focus.is_focused(window) {
                this.focus(window, cx);
            }
            cx.notify();
        });
        self.speech._subscriptions.push(changed);
        self.speech.voice = Some(voice);
    }

    fn voice<R>(
        &self,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut Voice, &mut Context<Voice>) -> R,
    ) -> Option<R> {
        let voice = self.speech.voice.clone()?;
        Some(voice.update(cx, f))
    }

    /// Whether the microphone is on, or what it heard is on its way.
    pub(super) fn speaking(&self) -> bool {
        matches!(self.speech.mic, Mic::Listening { .. } | Mic::Finishing)
    }

    pub(super) fn can_dictate(&self, cx: &App) -> bool {
        let on = |v: &Entity<Voice>| v.read(cx).prefs().speak;
        self.speech.voice.as_ref().is_some_and(on) && !self.reviewing() && !self.busy()
    }

    /// Starts recording; while it records, finishes it.
    pub(super) fn dictate(&mut self, held: bool, window: &Window, cx: &mut Context<Self>) {
        if self.can_dictate(cx) {
            let (place, window) = (cx.entity_id(), window.window_handle().window_id());
            self.voice(cx, |v, cx| v.dictate(place, held, window, cx));
        }
    }

    pub(super) fn let_go(&mut self, cx: &mut Context<Self>) {
        let place = cx.entity_id();
        self.voice(cx, |v, cx| v.let_go(place, cx));
    }

    pub(super) fn cancel_dictation(&mut self, cx: &mut Context<Self>) {
        let place = cx.entity_id();
        self.voice(cx, |v, cx| v.cancel(place, cx));
    }

    /// Puts what was said at the cursor, as text to edit.
    pub(super) fn heard(
        &mut self,
        said: &str,
        known: &Known,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = self.input.read(cx);
        let old = input.value().to_string();
        let at = input.selected_range().end;
        let names_one = !mentioned(&self.agents, &old).is_empty();
        let draft = names::draft(said, known, !names_one);
        if draft.text.is_empty() {
            return;
        }
        let (before, after) = old.split_at(at);
        let mut text = String::new();
        if before
            .chars()
            .next_back()
            .is_some_and(|c| !c.is_whitespace())
        {
            text.push(' ');
        }
        let start = at + text.len();
        text.push_str(&draft.text);
        let so_far = format!("{before}{text}");
        let runs_on = after.chars().next().is_some_and(char::is_alphanumeric);
        // A space keeps the mention and skill menus closed.
        let opens_menu = mention_at(&so_far, so_far.len()).is_some()
            || slash_at(&so_far, so_far.len()).is_some();
        if runs_on || (opens_menu && !after.starts_with(char::is_whitespace)) {
            text.push(' ');
        }
        self.input.update(cx, |input, cx| {
            input.set_selected_range(at..at, cx);
            input.replace(text, window, cx);
        });
        self.close_menu(cx);
        let new = self.input.read(cx).value().to_string();
        let mut marks = names::follow(std::mem::take(&mut self.speech.marks), &old, &new);
        let first = draft.marks.first().map(|m| m.range.start + start);
        marks.extend(draft.marks.into_iter().map(|mark| Mark {
            range: mark.range.start + start..mark.range.end + start,
            ..mark
        }));
        marks.sort_by_key(|m| m.range.start);
        self.speech.marks = marks;
        self.speech.marked = new;
        self.speech.dictated = true;
        self.speech.cursor = self.input.read(cx).cursor();
        self.open_mark_menu(first);
        cx.notify();
    }

    fn open_mark_menu(&mut self, at: Option<usize>) {
        self.speech.spot.set(None);
        self.speech.menu = at.map(|at| MarkMenu { at, keep: false });
    }

    pub(super) fn mark_menu_open(&self) -> bool {
        self.speech.menu.is_some()
    }

    /// The text changed: the marks move with their words, or go with them.
    pub(super) fn follow_marks(&mut self, cx: &mut Context<Self>) {
        let input = self.input.read(cx);
        let now = input.value();
        if now.is_empty() {
            self.speech.forget();
        }
        if self.speech.marks.is_empty() || *now == *self.speech.marked {
            return;
        }
        let now = now.to_string();
        let marks = std::mem::take(&mut self.speech.marks);
        self.speech.marks = names::follow(marks, &self.speech.marked, &now);
        self.speech.marked = now;
        self.speech.menu = None;
        self.speech.cursor = self.input.read(cx).cursor();
        cx.notify();
    }

    pub(super) fn forget_trouble(&mut self, cx: &mut Context<Self>) {
        if matches!(self.speech.mic, Mic::Stuck(_)) {
            let place = cx.entity_id();
            self.voice(cx, |v, cx| v.forget_trouble(place, cx));
        }
    }

    /// Into a marked word opens its menu, out of it closes it.
    fn cursor_moved(&mut self, cx: &mut Context<Self>) {
        let input = self.input.read(cx);
        let cursor = input.cursor();
        if self.speech.marks.is_empty()
            || cursor == self.speech.cursor
            || *input.value() != *self.speech.marked
        {
            return;
        }
        self.speech.cursor = cursor;
        let selects = !input.selected_range().is_empty();
        let on = |m: &&Mark| m.range.start <= cursor && cursor <= m.range.end;
        let mark = self.speech.marks.iter().find(on).filter(|_| !selects);
        let at = mark.map(|m| m.range.start);
        if self.speech.menu.map(|m| m.at) != at {
            self.open_mark_menu(at);
            cx.notify();
        }
    }

    pub(super) fn move_in_mark_menu(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(menu) = &mut self.speech.menu else {
            return false;
        };
        menu.keep = !menu.keep;
        cx.notify();
        true
    }

    /// Enter in the menu.
    pub(super) fn settle_mark(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(menu) = self.speech.menu else {
            return false;
        };
        if menu.keep {
            self.keep_word(cx);
        } else {
            self.use_name(window, cx);
        }
        true
    }

    fn take_mark(&mut self) -> Option<Mark> {
        let menu = self.speech.menu.take()?;
        let found = |m: &Mark| m.range.start == menu.at;
        let ix = self.speech.marks.iter().position(found)?;
        Some(self.speech.marks.remove(ix))
    }

    fn open_next_mark(&mut self, after: usize) {
        let next = self.speech.marks.iter().map(|m| m.range.start);
        let next = next.filter(|at| *at >= after).min();
        self.open_mark_menu(next);
    }

    /// The word stays as it was heard.
    pub(super) fn keep_word(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(mark) = self.take_mark() else {
            return false;
        };
        self.open_next_mark(mark.range.end);
        cx.notify();
        true
    }

    fn use_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Mark { range, with, .. }) = self.take_mark() else {
            return;
        };
        let end = range.start + with.len();
        self.input.update(cx, |input, cx| {
            let cursor = match input.cursor() {
                c if c > range.end => c - range.len() + with.len(),
                c if c >= range.start => end,
                c => c,
            };
            input.set_selected_range(range, cx);
            input.replace(with, window, cx);
            input.set_selected_range(cursor..cursor, cx);
            input.focus(window, cx);
        });
        let now = self.input.read(cx).value().to_string();
        let marks = std::mem::take(&mut self.speech.marks);
        self.speech.marks = names::follow(marks, &self.speech.marked, &now);
        self.speech.marked = now;
        self.speech.cursor = self.input.read(cx).cursor();
        self.open_next_mark(end);
        cx.notify();
    }

    /// "Goes to Forge", once you spoke to someone.
    pub(super) fn goes_to(&self, cx: &App) -> Option<String> {
        if !self.speech.dictated {
            return None;
        }
        let names = self.names_in(&self.text(cx));
        (!names.is_empty()).then(|| format!("Goes to {}", names.join(", ")))
    }

    pub(super) fn names_in(&self, text: &str) -> Vec<String> {
        let named = mentioned(&self.agents, text);
        named.iter().map(|a| a.name.clone()).collect()
    }

    // What it looks like.

    pub(super) fn speech_focus(&self) -> &FocusHandle {
        &self.speech.focus
    }

    pub(super) fn render_mic(&self, cx: &mut Context<Self>) -> Option<Button> {
        let voice = self.speech.voice.as_ref()?;
        if !voice.read(cx).prefs().speak {
            return None;
        }
        let on = self.speaking();
        let label = match self.speech.mic {
            Mic::Listening { .. } if !voice.read(cx).hears() => "Stop",
            _ if on => "Stop listening",
            _ => "Speak (⌃V)",
        };
        Some(
            Button::new("composer-mic")
                .ghost()
                .small()
                .w(ui_px(FOOTER_BUTTON))
                .icon(mic_icon())
                .when(on, |b| b.custom(lit(cx)))
                .tooltip(label)
                .accessibility_label(label)
                .on_click(cx.listener(|this, _, window, cx| this.dictate(false, window, cx))),
        )
    }

    /// Where the text goes: that it listens, how loud, and for how long.
    pub(super) fn render_listening(&self, cx: &App) -> Option<AnyElement> {
        let voice = self.speech.voice.as_ref()?.read(cx);
        let finishing = self.speech.mic == Mic::Finishing;
        if !self.speaking() {
            return None;
        }
        let hears = !finishing && voice.hears();
        let says = match finishing {
            true => "Writing it down",
            false if hears => "Listening",
            false => GETTING_READY,
        };
        let row = div()
            .id("composer-listening")
            .flex()
            .items_center()
            .gap(ui_px(10.))
            .min_h(scale::row(44.))
            .px(ui_px(12.))
            .aria_label(says)
            .child(div().text_color(color("accent-blue")).child(says));
        let row = if hears {
            row.child(level_bars(voice.meter()))
                .child(recorded_time(voice.meter()))
        } else {
            row
        };
        Some(row.test_support().into_any_element())
    }

    pub(super) fn render_speaking_footer(&self, cx: &mut Context<Self>) -> AnyElement {
        let hint = |text: &'static str| div().flex_none().child(text);
        let held = self.speech.mic == Mic::Listening { held: true };
        let hears = |v: &Entity<Voice>| v.read(cx).hears();
        let only_esc =
            self.speech.mic == Mic::Finishing || !self.speech.voice.as_ref().is_some_and(hears);
        let says = match held {
            _ if only_esc => "Esc to cancel",
            true => "Let go of ⌃V when you're done · Esc to cancel",
            false => "Click the microphone when you're done · Esc to cancel",
        };
        let row = div()
            .id("composer-speaking-hint")
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(ui_px(5.))
            .overflow_hidden()
            .whitespace_nowrap()
            .text_size(scale::text(12.))
            .text_color(color("text-tertiary"))
            .aria_label(says);
        let row = match held {
            _ if only_esc => row,
            true => row
                .child(hint("Let go of"))
                .child(key_box("⌃V"))
                .child(hint("when you're done ·")),
            false => row.child(hint("Click the microphone when you're done ·")),
        };
        div()
            .flex()
            .items_center()
            .gap(ui_px(8.))
            .px(ui_px(8.))
            .pb(scale::row(8.))
            .child(self.render_at_slash(cx))
            .child(
                row.child(key_box("Esc"))
                    .child(hint("to cancel"))
                    .test_support(),
            )
            .into_any_element()
    }

    pub(super) fn render_voice_trouble(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let Mic::Stuck(why) = self.speech.mic else {
            return None;
        };
        let opening = self.speech.voice.as_ref()?.read(cx).opening();
        let (says, helps) = trouble_says(why, opening);
        Some(
            div()
                .id("composer-voice-trouble")
                .flex()
                .items_center()
                .gap(ui_px(8.))
                .px(ui_px(12.))
                .pb(scale::row(8.))
                .text_size(scale::text(12.))
                .aria_label(says)
                .child(mic_icon().text_color(color("warning")))
                .child(div().flex_1().min_w_0().child(says))
                .child(
                    Button::new("composer-voice-help")
                        .outline()
                        .small()
                        .label(helps)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if this.voice(cx, |v, cx| v.help(why, cx)) == Some(true) {
                                this.dictate(false, window, cx);
                            }
                        })),
                )
                .test_support()
                .into_any_element(),
        )
    }

    /// Dots under the marked words, and where the open menu goes.
    pub(super) fn render_marks(&self, cx: &Context<Self>) -> Option<AnyElement> {
        if self.speech.marks.is_empty() {
            return None;
        }
        let marks: Vec<Range<usize>> = self.speech.marks.iter().map(|m| m.range.clone()).collect();
        let (input, text) = (self.input.clone(), self.speech.marked.clone());
        let open = self.speech.menu.map(|m| m.at);
        let (spot, id) = (self.speech.spot.clone(), cx.entity_id());
        let amber = color("warning");
        Some(
            canvas(
                |_, _, _| (),
                move |area, _, window, cx| {
                    if *input.read(cx).value() != *text {
                        return;
                    }
                    let dot = ui_px(1.5);
                    window.with_content_mask(Some(ContentMask { bounds: area }), |window| {
                        for range in &marks {
                            for part in letters(&text, range) {
                                let Some(at) = input.read(cx).range_to_bounds(&part) else {
                                    continue;
                                };
                                let mut x = at.left();
                                while x < at.right() {
                                    let place = point(x, at.bottom() - dot * 2.);
                                    let quad = fill(Bounds::new(place, size(dot, dot)), amber);
                                    window.paint_quad(quad.corner_radii(dot / 2.));
                                    x += dot * 2.;
                                }
                            }
                        }
                    });
                    let first = marks.iter().find(|m| Some(m.start) == open);
                    let word = first
                        .and_then(|m| letters(&text, m).next())
                        .and_then(|part| input.read(cx).range_to_bounds(&part));
                    let now = word.map(|word| menu_spot(area, word));
                    if spot.replace(now) != now {
                        window.on_next_frame(move |_, cx| cx.notify(id));
                    }
                },
            )
            .absolute()
            .inset_0()
            .size_full()
            .into_any_element(),
        )
    }

    pub(super) fn render_mark_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let menu = self.speech.menu?;
        let spot = self.speech.spot.get()?;
        let mark = self
            .speech
            .marks
            .iter()
            .find(|m| m.range.start == menu.at)?;
        let heard = self.speech.marked.get(mark.range.clone())?;
        let row = |id: &'static str, label: String, key: &'static str, on: bool| {
            div()
                .id(id)
                .flex()
                .items_center()
                .gap(ui_px(10.))
                .h(scale::row(MARK_ROW))
                .mx(ui_px(6.))
                .px(ui_px(8.))
                .rounded(ui_px(6.))
                .cursor_pointer()
                .when(on, |row| row.bg(color("surface-300")))
                .hover(|row| row.bg(color("surface-200")))
                .role(Role::MenuItem)
                .aria_label(label.clone())
                .aria_selected(on)
                .child(div().flex_1().min_w_0().truncate().child(label))
                .child(
                    div()
                        .flex_none()
                        .font_family(code_family())
                        .text_size(scale::mono(11.))
                        .text_color(color("text-tertiary"))
                        .child(key),
                )
        };
        Some(
            div()
                .id("mark-menu")
                .absolute()
                .left(spot.left)
                .map(|m| match spot.from_top {
                    Some(top) => m.top(top),
                    None => m.bottom(spot.from_bottom),
                })
                .w(ui_px(MARK_MENU_WIDTH))
                .flex()
                .flex_col()
                .py(scale::row(6.))
                .bg(color("surface-raised"))
                .border_1()
                .border_color(color("border-200"))
                .rounded(ui_px(8.))
                .shadow_lg()
                .text_size(scale::text(13.))
                .child(
                    row("mark-use", format!("Use {}", mark.name), "↵", !menu.keep)
                        .on_click(cx.listener(|this, _, window, cx| this.use_name(window, cx)))
                        .test_support(),
                )
                .child(
                    row("mark-keep", format!("Keep “{heard}”"), "Esc", menu.keep)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.keep_word(cx);
                            this.focus(window, cx);
                        }))
                        .test_support(),
                )
                .test_support()
                .into_any_element(),
        )
    }

    #[cfg(test)]
    pub(super) fn marked_words(&self) -> Vec<(String, String)> {
        let marks = self.speech.marks.iter();
        marks
            .map(|m| (self.speech.marked[m.range.clone()].into(), m.with.clone()))
            .collect()
    }
}

/// Each letter's range: a marked name can go on in the next line.
fn letters<'a>(text: &'a str, range: &Range<usize>) -> impl Iterator<Item = Range<usize>> + 'a {
    let start = range.start;
    let word = text.get(range.clone()).unwrap_or("");
    word.char_indices()
        .map(move |(at, c)| start + at..start + at + c.len_utf8())
}

fn menu_spot(area: Bounds<Pixels>, word: Bounds<Pixels>) -> MenuSpot {
    let gap = ui_px(MENU_GAP);
    let widest = (area.size.width - ui_px(MARK_MENU_WIDTH)).max(px(0.));
    let height = f32::from(scale::row(MARK_ROW * 2. + 14.));
    let below = opens_below(f32::from(word.top()), height);
    MenuSpot {
        left: (word.left() - area.left()).clamp(px(0.), widest),
        from_top: below.then(|| word.bottom() - area.top() + gap),
        from_bottom: area.bottom() - word.top() + gap,
    }
}

pub(super) fn key_box(key: &'static str) -> impl IntoElement {
    div()
        .flex_none()
        .px(ui_px(4.))
        .border_1()
        .border_color(color("border-200"))
        .rounded(ui_px(4.))
        .font_family(code_family())
        .text_size(scale::mono(11.))
        .text_color(color("text-secondary"))
        .child(key)
}
