use std::path::{Path, PathBuf};

use crew_proto::{DiskEntry, DiskKind, DiskState, FreeWhat, Request};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{Disableable as _, Icon, IconName, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{help, page_scroll, page_title};
use crate::theme::color;
use crate::theme::scale::{self, code_family, ui_px, weight};
use crate::ui::dialogs::DialogKind;
use crate::ui::title_bar::home_relative;
use crate::ui::workspace::Workspace;

/// Bytes as Finder counts them: 1 KB is 1000 bytes.
pub fn size_text(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1000 {
        return format!("{bytes} bytes");
    }
    let mut value = bytes as f64 / 1000.;
    let mut unit = 0;
    while value >= 999.95 && unit < UNITS.len() - 1 {
        value /= 1000.;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

pub fn state_word(state: DiskState) -> (&'static str, &'static str) {
    match state {
        DiskState::Working => ("Working", "accent-blue"),
        DiskState::Active => ("Active", "text-secondary"),
        DiskState::Archived => ("Archived", "text-tertiary"),
        DiskState::Leftover => ("Leftover", "warning"),
    }
}

/// The folder's project folder and its own name, which are unique under Crew's worktrees.
pub fn row_key(path: &Path) -> String {
    let mut parts = path.iter().rev().take(2).collect::<Vec<_>>();
    parts.reverse();
    parts
        .iter()
        .map(|p| p.to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

impl Workspace {
    pub(super) fn disk_page_opened(&mut self, cx: &mut Context<Self>) {
        self.refresh_disk(cx);
    }

    pub(crate) fn refresh_disk(&mut self, cx: &mut Context<Self>) {
        self.disk_loading = true;
        let answer = self.client.request(Request::DiskUsage);
        self.disk_task = Some(cx.spawn(async move |this, cx| {
            let entries = answer.await.and_then(|v| {
                serde_json::from_value::<Vec<DiskEntry>>(v).map_err(|e| e.to_string())
            });
            this.update(cx, |this, cx| {
                this.disk_loading = false;
                match entries {
                    Ok(entries) => this.disk = entries,
                    Err(e) => eprintln!("crew: couldn't measure the worktrees: {e}"),
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn free_build_folders(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if !self.disk_freeing.insert(path.clone()) {
            return;
        }
        let answer = self.client.request(Request::FreeDisk {
            path: path.clone(),
            what: FreeWhat::BuildFolders,
        });
        self.spawn_request(window, cx, async move |this, cx| {
            let result = answer.await;
            this.update(cx, |this, cx| {
                this.disk_freeing.remove(&path);
                this.refresh_disk(cx);
            })
            .ok();
            result.map(drop).map_err(|e| (e, None))
        });
        cx.notify();
    }

    pub(super) fn render_disk_page(&self, cx: &mut Context<Self>) -> AnyElement {
        let jump = self.jump(cx);
        let total: u64 = self.disk.iter().map(|e| e.bytes).sum();
        let build: u64 = self.disk.iter().map(|e| e.build_bytes).sum();
        let count = self.disk.len();
        let summary = format!(
            "{count} folder{} · {} · {} in build folders",
            if count == 1 { "" } else { "s" },
            size_text(total),
            size_text(build)
        );
        let rows: Vec<AnyElement> = self.disk.iter().map(|e| self.disk_row(e, cx)).collect();
        let empty = rows.is_empty();
        page_scroll("settings-disk", &jump)
            .child(
                div()
                    .flex()
                    .items_center()
                    .child(div().flex_1().child(page_title("Disk")))
                    .child(
                        Button::new("disk-refresh")
                            .outline()
                            .small()
                            .icon(IconName::Redo)
                            .label(if self.disk_loading { "Measuring…" } else { "Refresh" })
                            .disabled(self.disk_loading)
                            .on_click(cx.listener(|this, _, _, cx| this.refresh_disk(cx))),
                    ),
            )
            .child(help(
                "Worktrees and review checkouts Crew keeps on disk. Build folders come back with the next build. A build folder cloned from the project counts in full here, though most of it is shared with the project's.",
            ))
            .child(
                div()
                    .relative()
                    .children(jump.mark("field-disk-folders"))
                    .id("field-disk-folders")
                    .flex()
                    .flex_col()
                    .when(!empty, |col| {
                        col.child(
                            div()
                                .id("disk-summary")
                                .aria_label(summary.clone())
                                .test_support()
                                .py(ui_px(8.))
                                .text_size(scale::text(12.))
                                .text_color(color("text-secondary"))
                                .child(summary),
                        )
                    })
                    .children(rows)
                    .when(empty, |col| {
                        col.child(help(if self.disk_loading {
                            "Measuring…"
                        } else {
                            "Nothing on disk yet."
                        }))
                    })
                    .test_support(),
            )
            .into_any_element()
    }

    fn disk_row(&self, e: &DiskEntry, cx: &mut Context<Self>) -> AnyElement {
        let key = row_key(&e.path);
        let (word, token) = state_word(e.state);
        let label = format!(
            "{}, {}, {word}, {}, {} in build folders",
            e.title,
            e.project,
            size_text(e.bytes),
            size_text(e.build_bytes)
        );
        let freeing = self.disk_freeing.contains(&e.path);
        let working = e.state == DiskState::Working;
        let free = (e.build_bytes > 0).then(|| {
            let path = e.path.clone();
            Button::new(SharedString::from(format!("disk-free-{key}")))
                .ghost()
                .small()
                .label("Free build folders")
                .loading(freeing)
                .disabled(freeing || working)
                .when(working, |b| b.tooltip("Stop the run first."))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.free_build_folders(path.clone(), window, cx);
                }))
        });
        let stop_first = if e.kind == DiskKind::Scratch {
            "Stop the run first."
        } else {
            "Stop the test build first."
        };
        let delete = matches!(
            e.kind,
            DiskKind::Leftover | DiskKind::TestBuild | DiskKind::Scratch
        )
        .then(|| {
            let (path, name) = (e.path.clone(), e.title.clone());
            Button::new(SharedString::from(format!("disk-delete-{key}")))
                .ghost()
                .small()
                .label("Delete folder")
                .text_color(color("danger"))
                .disabled(working)
                .when(working, |b| b.tooltip(stop_first))
                .on_click(cx.listener(move |this, _, window, cx| {
                    let kind = DialogKind::DeleteFolder {
                        path: path.clone(),
                        name: name.clone(),
                    };
                    this.show_dialog(kind, window, cx);
                }))
        });
        div()
            .id(SharedString::from(format!("disk-row-{key}")))
            .flex()
            .items_center()
            .gap(ui_px(12.))
            .min_h(scale::row(52.))
            .border_b_1()
            .border_color(color("border-100"))
            .aria_label(label)
            .child(
                Icon::new(IconName::Folder)
                    .size(ui_px(16.))
                    .text_color(color(if e.kind == DiskKind::Leftover {
                        "warning"
                    } else {
                        "text-tertiary"
                    })),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .flex()
                            .gap(ui_px(6.))
                            .min_w_0()
                            .child(
                                div()
                                    .truncate()
                                    .font_weight(weight(FontWeight::MEDIUM))
                                    .child(e.title.clone()),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .text_color(color("text-tertiary"))
                                    .child(e.project.clone()),
                            ),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(scale::mono(12.))
                            .font_family(code_family())
                            .text_color(color("text-tertiary"))
                            .child(home_relative(&e.path)),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .text_size(scale::text(12.))
                    .text_color(color(token))
                    .child(word),
            )
            .child(
                div()
                    .flex_none()
                    .w(ui_px(96.))
                    .flex()
                    .flex_col()
                    .items_end()
                    .child(div().child(size_text(e.bytes)))
                    .when(e.build_bytes > 0, |col| {
                        col.child(
                            div()
                                .text_size(scale::text(11.))
                                .text_color(color("text-tertiary"))
                                .child(format!("{} build", size_text(e.build_bytes))),
                        )
                    }),
            )
            .child(
                div()
                    .flex_none()
                    .w(ui_px(232.))
                    .flex()
                    .justify_end()
                    .gap(ui_px(4.))
                    .children(free)
                    .children(delete),
            )
            .test_support()
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{row_key, size_text};

    #[test]
    fn sizes_read_like_finder() {
        assert_eq!(size_text(0), "0 bytes");
        assert_eq!(size_text(999), "999 bytes");
        assert_eq!(size_text(1000), "1.0 KB");
        assert_eq!(size_text(1 << 20), "1.0 MB");
        assert_eq!(size_text(14_200_000_000), "14.2 GB");
        assert_eq!(size_text(999_960_000), "1.0 GB");
    }

    #[test]
    fn every_state_has_a_colour() {
        use crew_proto::DiskState::*;
        for state in [Working, Active, Archived, Leftover] {
            crate::theme::color(super::state_word(state).1);
        }
    }

    #[test]
    fn a_row_is_keyed_by_its_project_folder_and_name() {
        let path = Path::new("/Users/me/.crew/worktrees/crew/fix-login");
        assert_eq!(row_key(path), "crew/fix-login");
    }
}
