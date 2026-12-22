//! The agent editor's "Compact at": when the CLI sums up a long conversation.

use crew_core::agent::{AgentSpec, CompactAt, Runtime, default_compact_at};
use gpui_kit::component::input::Input;
use gpui_kit::*;

use super::agents::AgentForm;
use super::{control, form_error, segment, segmented};
use crate::theme::color;
use crate::theme::scale::{self, ui_px};
use crate::ui::usage::short_tokens;
use crate::ui::workspace::Workspace;

pub const HELP: &str = "When a conversation gets this long, the CLI sums it up and carries on. Lower reads fewer tokens on every call; higher remembers more detail.";
pub const TOO_LOW_CLAUDE: &str = "Use 100k or more. Claude Code ignores anything lower.";
/// Codex has no minimum, but Crew's part of a turn alone is near 20k.
pub const TOO_LOW_CODEX: &str = "Use 50k or more. Any lower and Codex would keep summing up.";
pub const UNREADABLE: &str = "Use a number of tokens, such as 250k, 250000 or 1M.";
const CLAUDE_MIN: u64 = 100_000;
const CODEX_MIN: u64 = 50_000;
/// More than any model holds, and small enough for every CLI to read.
const MOST: f64 = 1e9;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pick {
    Default,
    /// The CLI's own.
    Own,
    Tokens(u64),
    /// What the Custom box says.
    Custom,
}

impl Pick {
    pub fn of(spec: &AgentSpec) -> Self {
        match spec.compact_at {
            None => Pick::Default,
            Some(CompactAt::Cli) => Pick::Own,
            Some(CompactAt::Tokens(n)) => Pick::Tokens(n),
        }
    }
}

/// `250k`, `250000` or `1M`.
pub fn parse_tokens(text: &str) -> Option<u64> {
    let text = text.trim().to_ascii_lowercase();
    let (number, unit) = match text.strip_suffix(['k', 'm']) {
        Some(number) if text.ends_with('k') => (number.trim_end(), 1e3),
        Some(number) => (number.trim_end(), 1e6),
        None => (text.as_str(), 1.),
    };
    if !number.chars().all(|c| c.is_ascii_digit() || c == '.') {
        return None;
    }
    let tokens = number.parse::<f64>().ok()? * unit;
    (tokens <= MOST).then_some(tokens.round() as u64)
}

/// As [`parse_tokens`] reads it, with nothing rounded off.
pub fn tokens_text(tokens: u64) -> String {
    match tokens {
        n if n > 0 && n.is_multiple_of(1_000_000) => format!("{}M", n / 1_000_000),
        n if n > 0 && n.is_multiple_of(1_000) => format!("{}k", n / 1_000),
        n => n.to_string(),
    }
}

/// The segments before Custom, with their ids; none for a CLI without the setting.
pub fn choices(runtime: &Runtime, model: &str) -> Vec<(Pick, &'static str, String)> {
    let default = default_compact_at(runtime, model);
    let tokens = |n, id| (Pick::Tokens(n), id, tokens_text(n));
    let first = |label| (Pick::Default, "agent-compact-default", label);
    match (runtime, default) {
        (Runtime::ClaudeCode, Some(n)) => {
            let low = if n < 150_000 {
                tokens(200_000, "agent-compact-200k")
            } else {
                tokens(150_000, "agent-compact-150k")
            };
            vec![
                first(format!("Default · {}", tokens_text(n))),
                low,
                tokens(300_000, "agent-compact-300k"),
                (
                    Pick::Own,
                    "agent-compact-own",
                    "Claude's own · 400k".to_string(),
                ),
            ]
        }
        (Runtime::Codex, _) => vec![
            first("Codex's own".to_string()),
            tokens(150_000, "agent-compact-150k"),
            tokens(200_000, "agent-compact-200k"),
            tokens(300_000, "agent-compact-300k"),
        ],
        _ => Vec::new(),
    }
}

/// The segment `pick` shows as: a number that isn't offered for the model is Custom.
fn shown(pick: Pick, runtime: &Runtime, choices: &[(Pick, &'static str, String)]) -> Pick {
    match pick {
        Pick::Own if *runtime == Runtime::Codex => Pick::Default,
        pick if choices.iter().any(|(p, ..)| *p == pick) => pick,
        _ => Pick::Custom,
    }
}

/// What the agent saves. A CLI without the setting keeps a number for a later change of runtime.
pub fn to_save(pick: Pick, custom: &str, runtime: &Runtime) -> Result<Option<CompactAt>, String> {
    let (least, too_low) = match runtime {
        Runtime::ClaudeCode => (CLAUDE_MIN, TOO_LOW_CLAUDE),
        Runtime::Codex => (CODEX_MIN, TOO_LOW_CODEX),
        Runtime::Grok | Runtime::Gemini => {
            return Ok(match pick {
                Pick::Default => None,
                Pick::Own => Some(CompactAt::Cli),
                Pick::Tokens(n) => Some(CompactAt::Tokens(n)),
                Pick::Custom => parse_tokens(custom).map(CompactAt::Tokens),
            });
        }
    };
    let tokens = match pick {
        Pick::Default => return Ok(None),
        Pick::Own => return Ok(Some(CompactAt::Cli)),
        Pick::Tokens(n) => n,
        Pick::Custom => parse_tokens(custom).ok_or(UNREADABLE)?,
    };
    if tokens < least {
        return Err(too_low.into());
    }
    Ok(Some(CompactAt::Tokens(tokens)))
}

/// The setting in a few words, for the palette.
pub fn current(spec: &AgentSpec) -> Option<String> {
    let choices = choices(&spec.runtime, &spec.model);
    let pick = shown(Pick::of(spec), &spec.runtime, &choices);
    if choices.is_empty() {
        return None;
    }
    match (choices.into_iter().find(|(p, ..)| *p == pick), pick) {
        (Some((.., label)), _) => Some(label),
        (None, _) => match spec.compact_at {
            Some(CompactAt::Tokens(n)) => Some(tokens_text(n)),
            _ => None,
        },
    }
}

/// `168k → 29k tokens`, or as much of it as the CLI said.
pub fn sizes(before: Option<u64>, after: Option<u64>) -> Option<String> {
    let k = |n: u64| {
        short_tokens(if n < 1_000 {
            n
        } else {
            (n + 500) / 1_000 * 1_000
        })
    };
    match (before, after) {
        (Some(b), Some(a)) => Some(format!("{} → {} tokens", k(b), k(a))),
        (Some(b), None) => Some(format!("from {} tokens", k(b))),
        (None, Some(a)) => Some(format!("to {} tokens", k(a))),
        (None, None) => None,
    }
}

impl AgentForm {
    /// The model it would save with, as far as the form knows it.
    pub(super) fn picked_model(&self, cx: &App) -> String {
        let other = self.other_model.read(cx).value().trim().to_string();
        if other.is_empty() {
            self.model.clone()
        } else {
            other
        }
    }

    pub(super) fn compact_error(&self, cx: &App) -> Option<String> {
        to_save(
            self.compact,
            &self.compact_custom.read(cx).value(),
            &self.runtime,
        )
        .err()
    }
}

impl Workspace {
    fn set_compact(&mut self, pick: Pick, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = self.agent_form_mut() else {
            return;
        };
        let model = form.picked_model(cx);
        let choices = choices(&form.runtime, &model);
        let was = shown(form.compact, &form.runtime, &choices);
        if was == pick {
            return;
        }
        // Custom opens on the number in use, so it starts out valid.
        let number = match (pick, was) {
            (Pick::Tokens(n), _) | (Pick::Custom, Pick::Tokens(n)) => Some(n),
            (Pick::Custom, Pick::Own) => Some(400_000),
            (Pick::Custom, _) => Some(default_compact_at(&form.runtime, &model).unwrap_or(200_000)),
            _ => None,
        };
        form.compact = pick;
        let input = form.compact_custom.clone();
        input.update(cx, |input, cx| {
            if let Some(n) = number {
                input.set_value(tokens_text(n), window, cx);
            }
            if pick == Pick::Custom {
                input.focus(window, cx);
            }
        });
        self.agent_changed(false, cx);
    }

    pub(super) fn render_compact_at(
        &self,
        form: &AgentForm,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let choices = choices(&form.runtime, &form.picked_model(cx));
        if choices.is_empty() {
            return None;
        }
        let picked = shown(form.compact, &form.runtime, &choices);
        let segments = choices
            .into_iter()
            .chain([(Pick::Custom, "agent-compact-custom", "Custom".to_string())])
            .map(|(pick, id, label)| {
                segment(id, &label, picked == pick)
                    .flex_auto()
                    // One row fits the narrowest window; bigger text wraps to a second.
                    .px(ui_px(6.))
                    .whitespace_nowrap()
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.set_compact(pick, window, cx);
                    }))
                    .test_support()
                    .into_any_element()
            })
            .collect();
        let mut col = div()
            .flex()
            .flex_col()
            .gap(ui_px(6.))
            .child(segmented(segments).flex_wrap());
        if picked == Pick::Custom {
            col = col.child(
                div()
                    .flex()
                    .items_center()
                    .gap(ui_px(8.))
                    .child(div().w(ui_px(110.)).child(control(
                        "agent-compact-tokens",
                        Input::new(&form.compact_custom),
                    )))
                    .child(
                        div()
                            .text_size(scale::text(13.))
                            .text_color(color("text-secondary"))
                            .child("tokens"),
                    ),
            );
        }
        if let Some(error) = form.compact_error(cx) {
            col = col.child(form_error("agent-compact-error", error));
        }
        Some(col.into_any_element())
    }
}

#[cfg(test)]
mod tests {
    use crew_core::agent::{CompactAt, Runtime};

    use super::{
        Pick, TOO_LOW_CLAUDE, TOO_LOW_CODEX, UNREADABLE, choices, parse_tokens, sizes, to_save,
        tokens_text,
    };

    fn labels(runtime: Runtime, model: &str) -> Vec<String> {
        choices(&runtime, model)
            .into_iter()
            .map(|(.., label)| label)
            .collect()
    }

    #[test]
    fn choices_fit_the_model() {
        for model in ["opus", "sonnet"] {
            assert_eq!(
                labels(Runtime::ClaudeCode, model),
                ["Default · 200k", "150k", "300k", "Claude's own · 400k"]
            );
        }
        assert_eq!(
            labels(Runtime::ClaudeCode, "claude-haiku-5-5"),
            ["Default · 130k", "200k", "300k", "Claude's own · 400k"]
        );
        assert_eq!(
            labels(Runtime::Codex, "gpt-6-luna"),
            ["Codex's own", "150k", "200k", "300k"]
        );
        assert!(labels(Runtime::Grok, "grok-4.7").is_empty());
        assert!(labels(Runtime::Gemini, "gemini").is_empty());
    }

    #[test]
    fn custom_reads_tokens() {
        for (text, tokens) in [
            ("250k", 250_000),
            (" 250K ", 250_000),
            ("250 k", 250_000),
            ("250000", 250_000),
            ("1M", 1_000_000),
            ("1.5m", 1_500_000),
        ] {
            assert_eq!(parse_tokens(text), Some(tokens), "{text}");
        }
        for text in [
            "",
            "k",
            "lots",
            "-250k",
            "250kk",
            "2,5k",
            "1e6",
            "inf",
            "nan",
            "99999999M",
        ] {
            assert_eq!(parse_tokens(text), None, "{text}");
        }
        for n in [100_000, 123_456, 250_000, 1_000_000] {
            assert_eq!(parse_tokens(&tokens_text(n)), Some(n));
        }
    }

    #[test]
    fn what_is_saved_and_refused() {
        use Runtime::*;
        let tokens = |n| Ok(Some(CompactAt::Tokens(n)));
        assert_eq!(to_save(Pick::Default, "junk", &ClaudeCode), Ok(None));
        assert_eq!(
            to_save(Pick::Own, "", &ClaudeCode),
            Ok(Some(CompactAt::Cli))
        );
        assert_eq!(to_save(Pick::Tokens(150_000), "", &Codex), tokens(150_000));
        assert_eq!(to_save(Pick::Custom, "100k", &ClaudeCode), tokens(100_000));
        assert_eq!(
            to_save(Pick::Custom, "99999", &ClaudeCode),
            Err(TOO_LOW_CLAUDE.into())
        );
        assert_eq!(
            to_save(Pick::Custom, "250", &ClaudeCode),
            Err(TOO_LOW_CLAUDE.into())
        );
        assert_eq!(to_save(Pick::Custom, "60k", &Codex), tokens(60_000));
        assert_eq!(
            to_save(Pick::Tokens(60_000), "", &ClaudeCode),
            Err(TOO_LOW_CLAUDE.into()),
            "a number picked for Codex"
        );
        assert_eq!(
            to_save(Pick::Custom, "20k", &Codex),
            Err(TOO_LOW_CODEX.into())
        );
        assert_eq!(
            to_save(Pick::Custom, "", &ClaudeCode),
            Err(UNREADABLE.into())
        );
        assert_eq!(to_save(Pick::Custom, "junk", &Grok), Ok(None));
    }

    #[test]
    fn sizes_leave_out_what_the_cli_did_not_say() {
        assert_eq!(
            sizes(Some(167_735), Some(29_338)).as_deref(),
            Some("168k → 29k tokens")
        );
        assert_eq!(
            sizes(Some(999_600), Some(800)).as_deref(),
            Some("1M → 800 tokens")
        );
        assert_eq!(
            sizes(Some(97_000), None).as_deref(),
            Some("from 97k tokens")
        );
        assert_eq!(sizes(None, None), None);
    }
}
