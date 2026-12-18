//! Board 4: a skill's every file, the "runs code" warning, and installing it.

use crew_core::agent::Runtime;
use crew_library::{IndexEntry, Kind, format_tokens};
use crew_proto::{InstalledSkill, LIBRARY_SKILL_EXISTS, LibraryContents, LibraryFileText, Request};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{Disableable as _, Icon, IconName, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::browser::{runs_code_tag, tile};
use super::{LibraryState, Load, cli_ready, decode};
use crate::theme::color;
use crate::theme::scale::{self, code_family, ui_px, weight};
use crate::ui::common::{link, provider_icon, spinner};
use crate::ui::settings::help;
use crate::ui::workspace::Workspace;

pub const WARNING: &str = "This skill runs code on your Mac.";
pub const COPY_NOTE: &str = "The copy is yours. Crew never edits it without asking.";
pub const OTHERS_READ: &str = "Grok reads this folder too.";
pub const SAME_FILES: &str = "Same files in each folder, so it works in Crew and in the terminal.";

/// Every folder a skill can go in: Claude Code's, which Grok reads too, then Codex's and Gemini's.
pub const FOLDERS: [Runtime; 3] = [Runtime::ClaudeCode, Runtime::Codex, Runtime::Gemini];

#[derive(Debug, Clone, PartialEq)]
pub enum Target {
    One(Runtime),
    /// The folder of every CLI you have.
    All,
}

impl Target {
    pub fn key(&self) -> &'static str {
        match self {
            Target::One(Runtime::Codex) => "codex",
            Target::One(Runtime::Gemini) => "gemini",
            Target::One(_) => "claude",
            Target::All => "all",
        }
    }

    pub fn runtimes(&self, runtimes: &[crew_proto::RuntimeInfo]) -> Vec<Runtime> {
        match self {
            Target::One(r) => vec![r.clone()],
            Target::All => installable(runtimes),
        }
    }

    pub fn button(&self, runtimes: &[crew_proto::RuntimeInfo]) -> String {
        match self {
            Target::One(r) => format!("Install for {}", r.label()),
            Target::All => match installable(runtimes).len() {
                2 => "Install for both".into(),
                n => format!("Install for all {n}"),
            },
        }
    }
}

/// The folders some installed CLI reads.
pub fn installable(runtimes: &[crew_proto::RuntimeInfo]) -> Vec<Runtime> {
    FOLDERS
        .into_iter()
        .filter(|f| match f {
            Runtime::ClaudeCode => [Runtime::ClaudeCode, Runtime::Grok]
                .iter()
                .any(|r| cli_ready(r, runtimes)),
            r => cli_ready(r, runtimes),
        })
        .collect()
}

/// Every installed CLI's folder when there are several, else the one there is.
pub fn default_target(runtimes: &[crew_proto::RuntimeInfo]) -> Target {
    match installable(runtimes).as_slice() {
        [one] => Target::One(one.clone()),
        [] => Target::One(Runtime::ClaudeCode),
        _ => Target::All,
    }
}

/// `path` with your home folder as `~`.
pub fn tilde(path: &str) -> String {
    match std::env::var("HOME") {
        Ok(home) if !home.is_empty() && path.starts_with(&format!("{home}/")) => {
            format!("~{}", &path[home.len()..])
        }
        _ => path.to_string(),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum InstallState {
    Idle,
    /// The files written so far, by their path in the skill.
    Installing(Vec<String>),
    Installed(Vec<InstalledSkill>),
    Failed(String),
}

pub struct SkillForm {
    pub slug: String,
    pub target: Target,
    /// Shown once the name is taken.
    pub name: Option<Entity<InputState>>,
    pub state: InstallState,
    /// Made before crewd said which CLIs are installed.
    pub checking: bool,
    /// Bumped on each failure, so the shake plays once per failure.
    pub failures: u32,
}

/// The file's path inside the skill's folder.
pub fn in_skill(slug: &str, path: &str) -> String {
    path.strip_prefix(&format!("skills/{slug}/"))
        .unwrap_or(path)
        .to_string()
}

pub fn language(path: &str) -> &'static str {
    match path.rsplit_once('.').map(|(_, ext)| ext) {
        Some("sh" | "bash" | "zsh") => "bash",
        Some("py") => "python",
        Some("js") => "javascript",
        Some("rb") => "ruby",
        Some("pl") => "perl",
        Some("ps1") => "powershell",
        Some("md") => "markdown",
        _ => "text",
    }
}

pub fn kb(bytes: u64) -> String {
    format!("{:.1} KB", bytes as f64 / 1024.)
}

pub fn warning_detail(scripts: usize) -> String {
    match scripts {
        1 => "It has 1 script, shown in full below. Read it before you install.".into(),
        n => format!("It has {n} scripts, shown in full below. Read them before you install."),
    }
}

pub fn installed_label(skills: &[InstalledSkill]) -> String {
    let names: Vec<&str> = skills.iter().map(|s| s.runtime.label()).collect();
    let list = match names.split_last() {
        Some((last, rest)) if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
        _ => names.join(""),
    };
    format!("Installed for {list}")
}

impl Workspace {
    pub(crate) fn ensure_skill_form(&mut self) {
        let target = default_target(&self.runtimes);
        let checking = self.runtimes.is_empty();
        let Some(lib) = self.library.as_mut() else {
            return;
        };
        let Some(entry) = lib.selected_entry().filter(|e| e.kind == Kind::Skill) else {
            return;
        };
        if lib.skill.as_ref().is_some_and(|f| f.slug == entry.slug) {
            return;
        }
        lib.skill = Some(SkillForm {
            slug: entry.slug.clone(),
            target,
            name: None,
            state: InstallState::Idle,
            checking,
            failures: 0,
        });
    }

    fn skill_form_mut(&mut self) -> Option<&mut SkillForm> {
        self.library.as_mut()?.skill.as_mut()
    }

    fn set_skill_target(&mut self, target: Target, cx: &mut Context<Self>) {
        if let Some(form) = self.skill_form_mut() {
            form.target = target;
            cx.notify();
        }
    }

    pub(crate) fn library_skill_file(&mut self, slug: &str, path: &str, cx: &mut Context<Self>) {
        if let Some(form) = self.skill_form_mut().filter(|f| f.slug == slug)
            && let InstallState::Installing(written) = &mut form.state
        {
            written.push(path.to_string());
            cx.notify();
        }
    }

    pub(crate) fn install_library_skill(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(lib) = self.library.as_ref() else {
            return;
        };
        let (Some(form), Some(entry)) = (lib.skill.as_ref(), lib.selected_entry()) else {
            return;
        };
        if form.slug != entry.slug || matches!(form.state, InstallState::Installing(_)) {
            return;
        }
        let name = form
            .name
            .as_ref()
            .map(|n| n.read(cx).value().trim().to_string())
            .filter(|n| !n.is_empty());
        let request = Request::InstallLibrarySkill {
            slug: entry.slug.clone(),
            runtimes: form.target.runtimes(&self.runtimes),
            name,
            replace: false,
            hash: entry.hash.clone(),
        };
        let slug = entry.slug.clone();
        let answer = self.client.request(request);
        if let Some(form) = self.skill_form_mut() {
            form.state = InstallState::Installing(Vec::new());
        }
        cx.spawn_in(window, async move |this, cx| {
            let result: Result<Vec<InstalledSkill>, String> = decode(answer.await);
            this.update_in(cx, |this, window, cx| {
                let Some(lib) = this.library.as_mut() else {
                    return;
                };
                if let Ok(done) = &result {
                    lib.installed.insert(slug.clone(), done.clone());
                }
                if let Some(form) = lib.skill.as_mut().filter(|f| f.slug == slug) {
                    match result {
                        Ok(done) => form.state = InstallState::Installed(done),
                        Err(e) => {
                            if e == LIBRARY_SKILL_EXISTS && form.name.is_none() {
                                let proposed = format!("{slug}-2");
                                form.name =
                                    Some(cx.new(|cx| {
                                        InputState::new(window, cx).default_value(proposed)
                                    }));
                            }
                            form.failures += 1;
                            form.state = InstallState::Failed(e);
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn render_skill_page(
        &self,
        lib: &LibraryState,
        entry: &IndexEntry,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let contents = lib.contents.get(&(Kind::Skill, entry.slug.clone()));
        let form = lib.skill.as_ref().filter(|f| f.slug == entry.slug);
        let crumb = |id: &'static str, text: &'static str| {
            link(id)
                .text_color(color("text-secondary"))
                .child(text)
                .on_click(cx.listener(|this, _, _, cx| this.deselect_library_item(cx)))
        };
        let breadcrumb = div()
            .flex()
            .items_center()
            .gap(ui_px(6.))
            .text_size(scale::text(12.))
            .child(
                link("library-back")
                    .text_color(color("text-secondary"))
                    .child("Agents")
                    .on_click(cx.listener(|this, _, _, cx| this.close_library(cx))),
            )
            .child("›")
            .child(crumb("library-crumb-library", "Add from library"))
            .child("›")
            .child(crumb("library-crumb-skills", "Skills"))
            .child("›")
            .child(div().font_family(code_family()).child(entry.slug.clone()));
        let header = div()
            .flex()
            .items_center()
            .gap(ui_px(14.))
            .child(tile(entry, 48.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .gap(ui_px(2.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(ui_px(8.))
                            .child(
                                div()
                                    .id("library-skill-title")
                                    .font_family(code_family())
                                    .text_size(scale::text(22.))
                                    .font_weight(weight(FontWeight::SEMIBOLD))
                                    .aria_label(entry.name.clone())
                                    .child(entry.name.clone())
                                    .test_support(),
                            )
                            .when(lib.runs_code(entry), |row| {
                                row.child(runs_code_tag("library-runs-code").test_support())
                            }),
                    )
                    .child(
                        div()
                            .text_color(color("text-secondary"))
                            .child(entry.description.clone()),
                    ),
            )
            .child(
                div()
                    .text_size(scale::text(12.))
                    .text_color(color("text-secondary"))
                    .child(super::preview::source_line(entry.based_on.as_deref())),
            );
        let body: AnyElement = match contents {
            None | Some(Load::Idle | Load::Loading) => {
                help("Reading the skill…").into_any_element()
            }
            Some(Load::Failed(e)) => div()
                .id("library-item-error")
                .text_color(color("danger"))
                .aria_label(e.clone())
                .child(e.clone())
                .test_support()
                .into_any_element(),
            Some(Load::Ready(c)) => self.render_skill_body(entry, c, form, cx),
        };
        div()
            .id("library-skill")
            .flex()
            .flex_col()
            .size_full()
            .gap(ui_px(16.))
            .px(ui_px(32.))
            .py(scale::row(24.))
            .child(breadcrumb)
            .child(header)
            .child(body)
            .test_support()
            .into_any_element()
    }

    fn render_skill_body(
        &self,
        entry: &IndexEntry,
        contents: &LibraryContents,
        form: Option<&SkillForm>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let slug = entry.slug.clone();
        let mut files: Vec<&LibraryFileText> = contents.files.iter().collect();
        // Scripts first, then the rest, each in index order.
        files.sort_by_key(|f| !f.runs_code);
        let scripts = files.iter().filter(|f| f.runs_code).count();
        let sizes = |path: &str| {
            entry
                .files
                .iter()
                .find(|f| f.path == path)
                .map_or(0, |f| f.bytes)
        };
        let list = contents.files.iter().map(|f| {
            let rel = in_skill(&slug, &f.path);
            let kind = match rel.rsplit_once('/') {
                Some((dir, _)) => dir.to_string(),
                None if rel == "SKILL.md" => "Instructions".into(),
                None => "file".into(),
            };
            let name = rel.rsplit('/').next().unwrap_or(&rel).to_string();
            let written = form.is_some_and(|form| match &form.state {
                InstallState::Installing(done) => done.contains(&rel),
                InstallState::Installed(_) => true,
                _ => false,
            });
            div()
                .id(SharedString::from(format!("library-file-{rel}")))
                .flex()
                .items_center()
                .gap(ui_px(8.))
                .px(ui_px(12.))
                .py(scale::row(6.))
                .aria_label(rel.clone())
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .child(div().font_family(code_family()).child(name))
                        .child(
                            div()
                                .text_size(scale::text(11.))
                                .text_color(color("text-tertiary"))
                                .child(format!("{kind} · {}", kb(sizes(&f.path)))),
                        ),
                )
                .when(f.runs_code, |row| {
                    row.child(runs_code_tag(format!("library-file-{rel}-runs")))
                })
                .when(written, |row| {
                    row.child(
                        div()
                            .id(SharedString::from(format!("library-file-{rel}-written")))
                            .text_color(color("success"))
                            .child(Icon::new(IconName::Check).size(ui_px(12.)))
                            .test_support(),
                    )
                })
                .test_support()
        });
        let viewers = files.iter().map(|f| {
            let rel = in_skill(&slug, &f.path);
            let lines: Vec<&str> = f.text.lines().collect();
            div()
                .id(SharedString::from(format!("library-viewer-{rel}")))
                .flex()
                .flex_col()
                .border_b_1()
                .border_color(color("border-100"))
                .aria_label(f.text.clone())
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(ui_px(8.))
                        .px(ui_px(14.))
                        .py(scale::row(8.))
                        .border_b_1()
                        .border_color(color("border-100"))
                        .child(div().font_family(code_family()).child(rel.clone()))
                        .when(f.runs_code, |row| {
                            row.child(runs_code_tag(format!("library-viewer-{rel}-runs")))
                        })
                        .child(div().flex_1())
                        .child(
                            div()
                                .text_size(scale::text(11.))
                                .text_color(color("text-tertiary"))
                                .child(format!("{} lines · {}", lines.len(), language(&rel))),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .px(ui_px(14.))
                        .py(scale::row(8.))
                        .font_family(code_family())
                        .text_size(scale::mono(12.))
                        .children(lines.iter().enumerate().map(|(i, line)| {
                            div()
                                .flex()
                                .gap(ui_px(12.))
                                .child(
                                    div()
                                        .w(ui_px(20.))
                                        .flex_none()
                                        .text_color(color("text-gutter"))
                                        .child((i + 1).to_string()),
                                )
                                .child(div().flex_1().min_w_0().child(line.to_string()))
                        })),
                )
                .test_support()
        });
        let files_box = div()
            .flex()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .rounded(ui_px(8.))
            .border_1()
            .border_color(color("border-100"))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .w(ui_px(250.))
                    .flex_none()
                    .py(scale::row(6.))
                    .border_r_1()
                    .border_color(color("border-100"))
                    .children(list),
            )
            .child(
                div()
                    .id("library-viewers")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .overflow_y_scroll()
                    .children(viewers),
            );
        let shown = match scripts {
            0 => "Every file is plain text.".to_string(),
            1 => "The script is shown. The other files are plain text too.".to_string(),
            n => format!("All {n} scripts are shown, then the other files."),
        };
        let left = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .gap(ui_px(8.))
            .child(
                div()
                    .flex()
                    .text_size(scale::text(11.))
                    .text_color(color("text-secondary"))
                    .child(
                        div()
                            .flex_1()
                            .child(format!("FILES · {}", contents.files.len())),
                    )
                    .child(shown),
            )
            .child(files_box);
        let warning = contents.entry.runs_code.then(|| {
            let detail = warning_detail(scripts);
            div()
                .id("library-warning")
                .flex()
                .items_center()
                .gap(ui_px(8.))
                .px(ui_px(14.))
                .py(scale::row(10.))
                .rounded(ui_px(8.))
                .border_1()
                .border_color(color("warning-border"))
                .bg(color("warning-subtle"))
                .text_color(color("warning"))
                .aria_label(format!("{WARNING} {detail}"))
                .child(Icon::new(IconName::TriangleAlert).size(ui_px(14.)))
                .child(
                    div()
                        .font_weight(weight(FontWeight::SEMIBOLD))
                        .child(WARNING),
                )
                .child(detail)
                .test_support()
        });
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap(ui_px(16.))
            .children(warning)
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .gap(ui_px(24.))
                    .child(left)
                    .child(self.render_install_column(entry, form, cx)),
            )
            .into_any_element()
    }

    fn render_install_column(
        &self,
        entry: &IndexEntry,
        form: Option<&SkillForm>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(form) = form else {
            return div().into_any_element();
        };
        let name = form
            .name
            .as_ref()
            .map(|n| n.read(cx).value().trim().to_string())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| entry.slug.clone());
        let installed = match &form.state {
            InstallState::Installed(done) => Some(done.clone()),
            _ => None,
        };
        let folders = self
            .library
            .as_ref()
            .map(|l| l.skill_folders.clone())
            .unwrap_or_default();
        let path_of = |runtime: &Runtime| {
            installed
                .as_ref()
                .and_then(|done| done.iter().find(|s| s.runtime == *runtime))
                .map(|s| s.path.clone())
                .or_else(|| {
                    folders
                        .iter()
                        .find(|f| f.runtime == *runtime)
                        .map(|f| format!("{}/{name}", f.path))
                })
                .map(|p| tilde(&p))
        };
        let option = |target: Target, title: String, icon: Option<Runtime>, sub: String| {
            let on = form.target == target;
            let sub_id = SharedString::from(format!("library-install-{}-sub", target.key()));
            div()
                .id(SharedString::from(format!(
                    "library-install-{}",
                    target.key()
                )))
                .flex()
                .gap(ui_px(10.))
                .px(ui_px(12.))
                .py(scale::row(10.))
                .rounded(ui_px(8.))
                .border_1()
                .border_color(color(if on { "accent-blue" } else { "border-200" }))
                .cursor_pointer()
                .role(Role::RadioButton)
                .aria_label(if on {
                    format!("{title} (selected)")
                } else {
                    title.clone()
                })
                .child(
                    div()
                        .mt(ui_px(3.))
                        .size(ui_px(14.))
                        .flex_none()
                        .rounded_full()
                        .border_1()
                        .border_color(color(if on { "accent-blue" } else { "border-200" }))
                        .when(on, |dot| {
                            dot.flex().items_center().justify_center().child(
                                div()
                                    .size(ui_px(6.))
                                    .rounded_full()
                                    .bg(color("accent-blue")),
                            )
                        }),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .gap(ui_px(2.))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(ui_px(6.))
                                .when_some(icon, |row, r| row.child(provider_icon(&r, 13.)))
                                .child(div().font_weight(weight(FontWeight::MEDIUM)).child(title)),
                        )
                        .child(
                            div()
                                .id(sub_id)
                                .text_size(scale::text(11.))
                                .text_color(color("text-secondary"))
                                .aria_label(sub.clone())
                                .child(sub)
                                .test_support(),
                        ),
                )
                .on_click(
                    cx.listener(move |this, _, _, cx| this.set_skill_target(target.clone(), cx)),
                )
                .test_support()
        };
        let installing = matches!(form.state, InstallState::Installing(_));
        let (label, done) = match &form.state {
            InstallState::Installed(_) => ("Installed".to_string(), true),
            _ => (form.target.button(&self.runtimes), false),
        };
        let error = match &form.state {
            InstallState::Failed(e) => Some(e.clone()),
            _ => None,
        };
        let when_used = entry.tokens_when_used.unwrap_or(entry.tokens);
        let cost = format!("About {} tokens when it runs", format_tokens(when_used));
        let every = format!(
            "Its description adds about {} tokens to every run.",
            format_tokens(entry.tokens)
        );
        let button = Button::new("library-skill-install")
            .primary()
            .w_full()
            .label(label)
            .disabled(installing || done)
            .on_click(cx.listener(|this, _, window, cx| this.install_library_skill(window, cx)));
        div()
            .flex()
            .flex_col()
            .flex_none()
            .w(ui_px(340.))
            .gap(ui_px(10.))
            .child(
                div()
                    .text_size(scale::text(11.))
                    .text_color(color("text-secondary"))
                    .child("INSTALL FOR"),
            )
            .children(FOLDERS.iter().map(|r| {
                let path = path_of(r).unwrap_or_default();
                let sub = match r {
                    Runtime::ClaudeCode if path.is_empty() => OTHERS_READ.to_string(),
                    Runtime::ClaudeCode => format!("{path} · {OTHERS_READ}"),
                    _ => path,
                };
                option(
                    Target::One(r.clone()),
                    r.label().to_string(),
                    Some(r.clone()),
                    sub,
                )
            }))
            .when(installable(&self.runtimes).len() > 1, |col| {
                let n = installable(&self.runtimes).len();
                let title = if n == 2 {
                    "Both".into()
                } else {
                    format!("All {n}")
                };
                col.child(option(Target::All, title, None, SAME_FILES.into()))
            })
            .child(
                div()
                    .id("library-skill-cost")
                    .flex()
                    .flex_col()
                    .gap(ui_px(2.))
                    .px(ui_px(12.))
                    .py(scale::row(10.))
                    .rounded(ui_px(8.))
                    .border_1()
                    .border_color(color("border-100"))
                    .aria_label(format!("{cost} {every}"))
                    .child(div().font_weight(weight(FontWeight::MEDIUM)).child(cost))
                    .child(help(every))
                    .test_support(),
            )
            .child(div().flex_1())
            .when_some(form.name.clone(), |col, name| {
                col.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(ui_px(4.))
                        .child(help("Install under another name"))
                        .child(
                            div()
                                .id("library-skill-name")
                                .child(Input::new(&name).small())
                                .test_support(),
                        ),
                )
            })
            .when_some(error, |col, e| {
                col.child(
                    div()
                        .id("library-skill-error")
                        .text_size(scale::text(12.))
                        .text_color(color("danger"))
                        .aria_label(e.clone())
                        .child(e)
                        .test_support(),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(ui_px(8.))
                    .when(installing, |row| {
                        row.child(spinner("library-skill-spinner", 14., "text-secondary"))
                    })
                    .child(if form.failures > 0 {
                        crate::ui::motion::shake(
                            SharedString::from(format!("library-skill-shake-{}", form.failures)),
                            "library-skill-install-shake",
                            div().flex_1().child(button),
                        )
                        .into_any_element()
                    } else {
                        div().flex_1().child(button).into_any_element()
                    }),
            )
            .when_some(installed, |col, done| {
                let text = installed_label(&done);
                col.child(
                    div()
                        .id("library-skill-installed")
                        .text_size(scale::text(12.))
                        .text_color(color("success"))
                        .aria_label(text.clone())
                        .child(text)
                        .test_support(),
                )
            })
            .child(
                div()
                    .id("library-skill-note")
                    .text_size(scale::text(12.))
                    .text_color(color("text-tertiary"))
                    .aria_label(COPY_NOTE)
                    .child(COPY_NOTE)
                    .test_support(),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{in_skill, kb, language, warning_detail};

    #[test]
    fn files_read_as_the_board_shows_them() {
        assert_eq!(
            in_skill("release-notes", "skills/release-notes/scripts/a.sh"),
            "scripts/a.sh"
        );
        assert_eq!(language("scripts/a.sh"), "bash");
        assert_eq!(language("scripts/b.py"), "python");
        assert_eq!(kb(615), "0.6 KB");
        assert_eq!(
            warning_detail(2),
            "It has 2 scripts, shown in full below. Read them before you install."
        );
    }
}
