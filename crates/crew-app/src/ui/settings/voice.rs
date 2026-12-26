//! Settings › Voice: speaking with Hex, and reading aloud with a macOS voice.

use gpui_kit::component::select::{Select, SelectEvent, SelectState};
use gpui_kit::component::{IndexPath, Sizable as _};
use gpui_kit::*;

use super::{Jump, control, general, page_scroll, segment, segmented};
use crate::prefs::{ReadAloud, Speed, VoicePrefs};
use crate::theme::color;
use crate::theme::scale::{self, ui_px, weight};
use crate::ui::workspace::Workspace;
use crate::voice::aloud::{MacVoice, label};

type VoiceSelect = SelectState<Vec<SharedString>>;

pub struct VoicePage {
    /// `None` until macOS has listed them.
    pub select: Option<Entity<VoiceSelect>>,
    _events: Option<Subscription>,
    _loading: Task<()>,
}

#[cfg(not(test))]
fn voices() -> (Option<MacVoice>, Vec<MacVoice>) {
    crate::voice::aloud::voices()
}

#[cfg(test)]
fn voices() -> (Option<MacVoice>, Vec<MacVoice>) {
    let voice = |name: &str| MacVoice {
        id: name.to_lowercase(),
        name: name.into(),
        language: "en-US".into(),
    };
    (
        Some(voice("Samantha")),
        vec![voice("Daniel"), voice("Samantha")],
    )
}

fn row(
    jump: &Jump,
    id: &'static str,
    title: &'static str,
    help: Option<&'static str>,
    choice: impl IntoElement,
) -> Stateful<Div> {
    div()
        .id(id)
        .relative()
        .children(jump.mark(id))
        .flex()
        .items_center()
        .gap(ui_px(24.))
        .px(ui_px(16.))
        .py(scale::row(12.))
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .gap(ui_px(2.))
                .child(div().font_weight(weight(FontWeight::MEDIUM)).child(title))
                .children(help.map(|help| {
                    div()
                        .text_size(scale::text(12.))
                        .text_color(color("text-tertiary"))
                        .child(help)
                })),
        )
        .child(div().flex_none().child(choice))
}

impl Workspace {
    pub(super) fn voice_page_opened(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(settings) = self.settings.as_mut().filter(|s| s.voice.is_none()) else {
            return;
        };
        let listed = cx.background_executor().spawn(async { voices() });
        let loading = cx.spawn_in(window, async move |this, cx| {
            let (own, all) = listed.await;
            this.update_in(cx, |this, window, cx| {
                this.voices_listed(own, all, window, cx);
            })
            .ok();
        });
        settings.voice = Some(VoicePage {
            select: None,
            _events: None,
            _loading: loading,
        });
    }

    fn voices_listed(
        &mut self,
        own: Option<MacVoice>,
        all: Vec<MacVoice>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let labels: Vec<SharedString> = all.iter().map(|v| label(v, &all).into()).collect();
        let own = own.map(|v| v.id);
        let picked = self.voice.read(cx).prefs().voice.clone();
        let at = |id: &Option<String>| all.iter().position(|v| Some(&v.id) == id.as_ref());
        let now = at(&picked).or_else(|| at(&own)).map(IndexPath::new);
        let select = cx.new(|cx| SelectState::new(labels.clone(), now, window, cx));
        let events = cx.subscribe_in(
            &select,
            window,
            move |this, _, event: &SelectEvent<Vec<SharedString>>, _, cx| {
                let SelectEvent::Confirm(Some(label)) = event else {
                    return;
                };
                let voice = labels.iter().position(|l| l == label).map(|at| &all[at].id);
                let voice = voice.filter(|id| Some(*id) != own.as_ref()).cloned();
                this.set_voice_prefs(cx, |prefs| prefs.voice = voice);
            },
        );
        if let Some(page) = self.settings.as_mut().and_then(|s| s.voice.as_mut()) {
            page.select = Some(select);
            page._events = Some(events);
        }
        cx.notify();
    }

    fn set_voice_prefs(&self, cx: &mut Context<Self>, change: impl FnOnce(&mut VoicePrefs)) {
        self.voice.update(cx, |voice, cx| {
            let mut prefs = voice.prefs().clone();
            change(&mut prefs);
            voice.set_prefs(prefs, cx);
        });
        cx.notify();
    }

    fn voice_choice<T: Copy + PartialEq + 'static>(
        &self,
        id: &'static str,
        choices: &[(T, &'static str, &'static str)],
        now: T,
        set: fn(&mut VoicePrefs, T),
        cx: &mut Context<Self>,
    ) -> Div {
        let choices = choices.iter().map(|&(value, key, label)| {
            segment(format!("voice-{id}-{key}"), label, now == value)
                .flex_none()
                .min_w(ui_px(36.))
                .text_size(scale::text(12.))
                .font_weight(weight(FontWeight::MEDIUM))
                .tab_index(0)
                .border_1()
                .border_color(transparent_black())
                .focus_visible(|s| s.border_color(color("accent-blue")))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.set_voice_prefs(cx, |prefs| set(prefs, value));
                }))
                .test_support()
                .into_any_element()
        });
        segmented(choices.collect())
    }

    pub(super) fn render_voice_page(&self, cx: &mut Context<Self>) -> AnyElement {
        let jump = self.jump(cx);
        let prefs = self.voice.read(cx).prefs().clone();
        let select = self.settings.as_ref().and_then(|s| s.voice.as_ref());
        let select = select.and_then(|page| page.select.as_ref()).map(|select| {
            let select = Select::new(select).small().accessibility_label("Voice");
            control("voice-voice", select)
        });
        let speak = self.voice_choice(
            "speak",
            &[(false, "off", "Off"), (true, "on", "On")],
            prefs.speak,
            |p, on| p.speak = on,
            cx,
        );
        let read = self.voice_choice(
            "read",
            &[
                (ReadAloud::Off, "off", "Off"),
                (ReadAloud::InTalk, "talk", "In Talk"),
                (ReadAloud::Always, "always", "Always"),
            ],
            prefs.read,
            |p, read| p.read = read,
            cx,
        );
        let speed = self.voice_choice(
            "speed",
            &[
                (Speed::Slower, "slower", "Slower"),
                (Speed::Normal, "normal", "Normal"),
                (Speed::Faster, "faster", "Faster"),
            ],
            prefs.speed,
            |p, speed| p.speed = speed,
            cx,
        );
        let send = self.voice_choice(
            "send",
            &[
                (true, "after", "After 3 s"),
                (false, "click", "When I click"),
            ],
            prefs.sends_by_itself,
            |p, by_itself| p.sends_by_itself = by_itself,
            cx,
        );
        let rows = [
            row(
                &jump,
                "field-voice-speak",
                "Speak to your crew",
                Some("Hold ⌃V or click the microphone. Hex turns it into text on this Mac."),
                speak,
            ),
            row(
                &jump,
                "field-voice-read",
                "Read aloud",
                Some("The start of each reply, and questions from agents. Uses no tokens."),
                read,
            ),
            row(
                &jump,
                "field-voice-voice",
                "Voice",
                Some("From macOS."),
                div().w(ui_px(200.)).h(scale::row(28.)).children(select),
            ),
            row(&jump, "field-voice-speed", "Speed", None, speed),
            row(&jump, "field-voice-send", "In Talk, send", None, send),
        ];
        page_scroll("settings-voice", &jump)
            .gap_0()
            .pb(ui_px(32.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .max_w(ui_px(general::PAGE_WIDTH))
                    .child(
                        div()
                            .mb(ui_px(16.))
                            .text_size(scale::text(24.))
                            .line_height(scale::line(32.))
                            .font_weight(weight(FontWeight::SEMIBOLD))
                            .child("Voice"),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .border_1()
                            .border_color(color("border-100"))
                            .rounded(ui_px(10.))
                            .children(rows.into_iter().enumerate().map(|(ix, row)| {
                                let row = match ix {
                                    0 => row,
                                    _ => row.border_t_1().border_color(color("border-100")),
                                };
                                row.test_support()
                            })),
                    ),
            )
            .into_any_element()
    }
}
