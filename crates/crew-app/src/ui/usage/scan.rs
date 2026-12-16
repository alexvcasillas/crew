use crew_core::store::ScanProgress;
use gpui_kit::*;

use super::motion::Motion;
use crate::theme::color;
use crate::theme::scale::{self, ui_px};

fn percent(p: &ScanProgress) -> u64 {
    (p.done_bytes.saturating_mul(100))
        .checked_div(p.total_bytes)
        .unwrap_or(0)
        .min(99)
}

/// "Reading your Claude Code history… 40%", never 100% while it reads.
pub(super) fn scan_line(p: &ScanProgress) -> String {
    format!("Reading your {} history… {}%", p.tool.name(), percent(p))
}

/// A line and a thin bar per tool while a first scan reads.
pub(super) fn render_scan(scan: &[ScanProgress], m: &mut Motion) -> Option<AnyElement> {
    if scan.is_empty() {
        return None;
    }
    let rows: Vec<AnyElement> = scan
        .iter()
        .map(|p| {
            let key = format!("usage-scan-{}", p.tool.as_str());
            let line = scan_line(p);
            div()
                .id(SharedString::from(key.clone()))
                .flex()
                .flex_col()
                .gap(ui_px(6.))
                .text_size(scale::text(12.))
                .text_color(color("text-secondary"))
                .aria_label(line.clone())
                .child(line)
                .child(
                    div()
                        .id(SharedString::from(format!("{key}-bar")))
                        .w_full()
                        .h(ui_px(3.))
                        .rounded(ui_px(2.))
                        .bg(color("surface-300"))
                        .child(
                            m.grow(
                                &format!("{key}-bar-fill"),
                                div()
                                    .id(SharedString::from(format!("{key}-bar-fill")))
                                    .h_full()
                                    .rounded(ui_px(2.))
                                    .bg(color("accent-blue"))
                                    .test_support(),
                                percent(p) as f32 / 100.,
                            ),
                        )
                        .test_support(),
                )
                .test_support()
                .into_any_element()
        })
        .collect();
    Some(
        div()
            .flex()
            .flex_col()
            .gap(ui_px(10.))
            .mb(scale::row(16.))
            .p(ui_px(12.))
            .rounded(ui_px(8.))
            .border_1()
            .border_color(color("border-100"))
            .bg(color("surface-100"))
            .children(rows)
            .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use crew_core::store::ScanProgress;
    use crew_core::usage::Tool;

    use super::scan_line;

    fn p(tool: Tool, done: u64, total: u64) -> ScanProgress {
        ScanProgress {
            tool,
            done_bytes: done,
            total_bytes: total,
        }
    }

    #[test]
    fn scan_lines() {
        assert_eq!(
            scan_line(&p(Tool::Claude, 40, 100)),
            "Reading your Claude Code history… 40%"
        );
        assert_eq!(
            scan_line(&p(Tool::Codex, 999, 1000)),
            "Reading your Codex history… 99%"
        );
        assert_eq!(
            scan_line(&p(Tool::Claude, 1000, 1000)),
            "Reading your Claude Code history… 99%"
        );
        assert_eq!(
            scan_line(&p(Tool::Claude, 0, 0)),
            "Reading your Claude Code history… 0%"
        );
    }
}
