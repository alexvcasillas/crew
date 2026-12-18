//! The "What works" table: each feature on each CLI, as the last local matrix run left it.

use crew_core::agent::Runtime;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde::Deserialize;

use super::help;
use crate::theme::color;
use crate::theme::scale::{self, ui_px, weight};
use crate::ui::common::provider_icon;

pub const FROM_MATRIX: &str =
    "From the last local matrix run, scripts/e2e-matrix.sh. Crew never runs it on its own.";
pub const NO_MATRIX: &str = "No matrix run yet. scripts/e2e-matrix.sh fills this in.";

/// One row `scripts/e2e-matrix.sh` writes.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct MatrixRow {
    pub runtime: Runtime,
    pub feature: String,
    /// `works`, `set, can't be confirmed`, `falls back: <reason>` or `not checked: <reason>`.
    pub result: String,
    /// `YYYY-MM-DD`.
    pub checked_at: String,
    pub cli_version: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cell {
    Works,
    /// Crew passed it, but the CLI never says what it used.
    Unconfirmed,
    FallsBack(String),
    NotChecked(String),
}

impl Cell {
    fn of(result: &str) -> Cell {
        let result = result.trim();
        if result == "works" {
            return Cell::Works;
        }
        if result == "set, can't be confirmed" {
            return Cell::Unconfirmed;
        }
        match result.split_once(':') {
            Some(("falls back", why)) => Cell::FallsBack(why.trim().into()),
            Some(("not checked", why)) => Cell::NotChecked(why.trim().into()),
            _ => Cell::NotChecked(result.into()),
        }
    }

    pub fn text(&self) -> String {
        match self {
            Cell::Works => "Works".into(),
            Cell::Unconfirmed => "Set, can't be confirmed".into(),
            Cell::FallsBack(why) => format!("Falls back: {why}"),
            Cell::NotChecked(why) => format!("Not checked: {why}"),
        }
    }

    fn tone(&self) -> &'static str {
        match self {
            Cell::Works => "success",
            Cell::Unconfirmed => "text-secondary",
            Cell::FallsBack(_) => "warning",
            Cell::NotChecked(_) => "text-tertiary",
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Matrix {
    pub rows: Vec<MatrixRow>,
    /// In the order the run checked them.
    pub features: Vec<String>,
}

impl Matrix {
    pub fn from_json(text: &str) -> Matrix {
        let rows: Vec<MatrixRow> = serde_json::from_str(text).unwrap_or_default();
        let mut features: Vec<String> = Vec::new();
        for r in &rows {
            if !features.contains(&r.feature) {
                features.push(r.feature.clone());
            }
        }
        Matrix { rows, features }
    }

    /// What the script last wrote to `assets/what-works.json`.
    pub fn bundled() -> &'static Matrix {
        static MATRIX: std::sync::LazyLock<Matrix> = std::sync::LazyLock::new(|| {
            Matrix::from_json(include_str!("../../../assets/what-works.json"))
        });
        &MATRIX
    }

    pub fn cell(&self, runtime: &Runtime, feature: &str) -> Cell {
        self.rows
            .iter()
            .find(|r| r.runtime == *runtime && r.feature == feature)
            .map_or_else(
                || Cell::NotChecked("not in the last run".into()),
                |r| Cell::of(&r.result),
            )
    }

    /// "agy 1.5.22 · Dec 18": the version and day it was checked, only if it was.
    pub fn column(&self, runtime: &Runtime) -> Option<String> {
        let r = self
            .rows
            .iter()
            .find(|r| r.runtime == *runtime && !matches!(r.cli_version.as_str(), "" | "unknown"))
            // Only a CLI that ran has a version and day to show.
            .filter(|_| {
                self.rows
                    .iter()
                    .any(|r| r.runtime == *runtime && Cell::of(&r.result) == Cell::Works)
            })?;
        let day = chrono::NaiveDate::parse_from_str(&r.checked_at, "%Y-%m-%d")
            .map_or_else(|_| r.checked_at.clone(), |d| d.format("%b %-d").to_string());
        Some(format!("{} {} · {day}", runtime.cli(), r.cli_version))
    }

    /// The header of a CLI with no version to show.
    pub fn not_run(&self, runtime: &Runtime) -> &'static str {
        if self.rows.iter().any(|r| r.runtime == *runtime) {
            "nothing ran"
        } else {
            "not in the last run"
        }
    }
}

const FEATURE_WIDTH: f32 = 180.;

pub fn render_what_works(m: &Matrix) -> AnyElement {
    let title = div()
        .text_size(scale::text(13.))
        .font_weight(weight(FontWeight::SEMIBOLD))
        .child("What works");
    if m.features.is_empty() {
        return div()
            .id("what-works")
            .flex()
            .flex_col()
            .gap(ui_px(6.))
            .mt(ui_px(24.))
            .child(title)
            .child(
                div()
                    .id("what-works-empty")
                    .aria_label(NO_MATRIX)
                    .child(help(NO_MATRIX))
                    .test_support(),
            )
            .test_support()
            .into_any_element();
    }
    let cell_frame = || {
        div()
            .flex_1()
            .min_w_0()
            .px(ui_px(8.))
            .py(ui_px(6.))
            .text_size(scale::text(12.))
    };
    let header = div()
        .flex()
        .border_b_1()
        .border_color(color("border-100"))
        .child(div().flex_none().w(ui_px(FEATURE_WIDTH)))
        .children(Runtime::ALL.iter().map(|runtime| {
            let seen = m
                .column(runtime)
                .unwrap_or_else(|| m.not_run(runtime).into());
            cell_frame()
                .id(SharedString::from(format!("what-works-{}", runtime.cli())))
                .flex()
                .flex_col()
                .gap(ui_px(2.))
                .aria_label(format!("{} · {seen}", runtime.label()))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(ui_px(6.))
                        .font_weight(weight(FontWeight::MEDIUM))
                        .child(provider_icon(runtime, 14.))
                        .child(runtime.label()),
                )
                .child(
                    div()
                        .text_size(scale::text(11.))
                        .text_color(color("text-tertiary"))
                        .child(seen),
                )
                .test_support()
        }));
    let rows = m.features.iter().enumerate().map(|(i, feature)| {
        div()
            .flex()
            .when(i > 0, |r| r.border_t_1().border_color(color("border-100")))
            .child(
                div()
                    .flex_none()
                    .w(ui_px(FEATURE_WIDTH))
                    .px(ui_px(8.))
                    .py(ui_px(6.))
                    .text_size(scale::text(12.))
                    .child(feature.clone()),
            )
            .children(Runtime::ALL.iter().map(|runtime| {
                let cell = m.cell(runtime, feature);
                let text = cell.text();
                cell_frame()
                    .id(SharedString::from(format!(
                        "what-works-{}-{i}",
                        runtime.cli()
                    )))
                    .text_color(color(cell.tone()))
                    .aria_label(text.clone())
                    .child(text)
                    .test_support()
            }))
    });
    div()
        .id("what-works")
        .flex()
        .flex_col()
        .gap(ui_px(8.))
        .mt(ui_px(24.))
        .child(title)
        .child(
            div()
                .flex()
                .flex_col()
                .rounded(ui_px(8.))
                .border_1()
                .border_color(color("border-100"))
                .bg(color("surface-100"))
                .child(header)
                .children(rows),
        )
        .child(
            div()
                .id("what-works-source")
                .aria_label(FROM_MATRIX)
                .child(help(FROM_MATRIX))
                .test_support(),
        )
        .test_support()
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use crew_core::agent::Runtime;

    use super::{Cell, Matrix};

    const FIXTURE: &str = r#"[
      {"runtime":"claude_code","feature":"Runs and resume","result":"works","checked_at":"2026-12-18","cli_version":"2.1.348"},
      {"runtime":"gemini","feature":"Runs and resume","result":"works","checked_at":"2026-12-18","cli_version":"1.5.22"},
      {"runtime":"gemini","feature":"Steering a running turn","result":"falls back: messages wait for the run to end","checked_at":"2026-12-18","cli_version":"1.5.22"},
      {"runtime":"grok","feature":"Runs and resume","result":"not checked: no balance","checked_at":"2026-12-18","cli_version":"1.0.104"}
    ]"#;

    #[test]
    fn what_works_table_renders_from_matrix_json() {
        let m = Matrix::from_json(FIXTURE);
        assert_eq!(m.features, ["Runs and resume", "Steering a running turn"]);
        assert_eq!(m.cell(&Runtime::ClaudeCode, "Runs and resume"), Cell::Works);
        assert_eq!(
            m.cell(&Runtime::Gemini, "Steering a running turn"),
            Cell::FallsBack("messages wait for the run to end".into())
        );
        assert_eq!(
            m.cell(&Runtime::Grok, "Runs and resume"),
            Cell::NotChecked("no balance".into())
        );
        assert_eq!(
            m.cell(&Runtime::Codex, "Runs and resume"),
            Cell::NotChecked("not in the last run".into())
        );
        assert_eq!(
            Cell::FallsBack("messages wait".into()).text(),
            "Falls back: messages wait"
        );
        assert_eq!(
            m.column(&Runtime::Gemini).as_deref(),
            Some("agy 1.5.22 · Dec 18")
        );
        assert_eq!(
            m.column(&Runtime::Codex),
            None,
            "never claims what it didn't test"
        );
        let missing = Matrix::from_json(
            r#"[{"runtime":"codex","feature":"Runs and resume","result":"not checked: not installed","checked_at":"2026-12-18","cli_version":"unknown"}]"#,
        );
        assert_eq!(
            missing.column(&Runtime::Codex),
            None,
            "no version, no header"
        );
        assert_eq!(
            m.column(&Runtime::Grok),
            None,
            "none of its cells ran, so no version or day"
        );
        assert_eq!(m.not_run(&Runtime::Grok), "nothing ran");
        assert_eq!(m.not_run(&Runtime::Codex), "not in the last run");
        let set = Matrix::from_json(
            r#"[{"runtime":"claude_code","feature":"Effort","result":"set, can't be confirmed","checked_at":"2026-12-18","cli_version":"2.1.348"}]"#,
        );
        assert_eq!(set.cell(&Runtime::ClaudeCode, "Effort"), Cell::Unconfirmed);
        assert_eq!(Cell::Unconfirmed.text(), "Set, can't be confirmed");
        assert!(Matrix::from_json("[]").features.is_empty());
        assert!(Matrix::from_json("not json").features.is_empty());
        assert!(
            Matrix::bundled()
                .rows
                .iter()
                .all(|r| !r.cli_version.is_empty())
        );
    }
}
