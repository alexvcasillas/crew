use crew_core::agent::PermissionMode;
use crew_core::ask::{AskState, StoredAsk};
use crew_core::ids::{AgentId, ApprovalId, ChannelId, ProjectId, RunId, ThreadId};
use crew_core::store::{ApprovalKind, StoredApproval};
use crew_proto::{ProjectAsks, Request, ServerMsg};
use gpui_kit::{AnyWindowHandle, AppContext as _, Entity, TestAppContext};
use tempfile::TempDir;

use super::scheduled_tests::send;
use super::test_ui::{
    bounds_of, changes_within, click, has, label_of, open_tall, press, shows, type_text, wait_until,
};
use super::thread_tests::{World, agent, go_to, world_named};
use super::workspace::Workspace;
use crate::test_support::{Daemon, fake_claude, short_home};

const QUESTION: &str = "Is the day in UTC?";

/// `HOLD-x` waits for the file `x`, `BREAK` fails; a question is answered from the file `answer`.
const FAKE: &str = r#"
d='DIR'
for last in "$@"; do :; done
echo '{"type":"system","subtype":"init","cwd":"/work/demo","session_id":"s","model":"m","tools":[]}'
for w in a b c; do
  case "$last" in *HOLD-$w*) while [ ! -e "$d/$w" ]; do sleep 0.02; done ;; esac
done
reply=ok; error=false
case "$last" in
  *BREAK*) error=true ;;
  *"goes back to it"*) reply=$(cat "$d/answer") ;;
esac
printf '{"type":"result","subtype":"success","is_error":%s,"result":"%s","duration_ms":1,"num_turns":1,"total_cost_usd":0.06,"usage":{"input_tokens":10,"output_tokens":5},"permission_denials":[],"session_id":"s"}\n' "$error" "$reply"
"#;

struct Try {
    _home: TempDir,
    tmp: TempDir,
    _daemon: Daemon,
    w: World,
    other: ProjectId,
    window: AnyWindowHandle,
    ws: Entity<Workspace>,
}

impl Try {
    /// Forge works in `supapulse`; Forge, Scout and Luna, who may edit, are in `supakit` too.
    fn new(cx: &mut TestAppContext) -> Try {
        let home = short_home();
        let tmp = tempfile::tempdir().unwrap();
        let fake = FAKE.replace("DIR", &tmp.path().display().to_string());
        let daemon = Daemon::start_with(home.path().into(), fake_claude(tmp.path(), &fake));
        std::fs::write(tmp.path().join("answer"), "In the user's `Date`.").unwrap();
        let w = world_named(
            home.path(),
            &tmp.path().join("pulse"),
            "supapulse",
            Some(crew_core::project_kind::WorkMode::InPlace),
            &["Forge", "Scout"],
        );
        let mut luna = agent("Luna", "Writes");
        luna.permission_mode = PermissionMode::EditFiles;
        let _: AgentId = w.ask(Request::CreateAgent { spec: luna });
        let root = tmp.path().join("kit");
        std::fs::create_dir_all(&root).unwrap();
        let other: ProjectId = w.ask(Request::CreateProject {
            name: "supakit".into(),
            root: root.to_string_lossy().into_owned(),
            main_branch: String::new(),
            work_mode: Some(crew_core::project_kind::WorkMode::InPlace),
            copy_files: vec![],
            setup_command: None,
        });
        let _: ChannelId = w.ask(Request::CreateChannel {
            project: other,
            name: "general".into(),
            agents: vec![],
            own_agents: false,
        });
        let _: serde_json::Value = w.ask(Request::SetAnswerer {
            project: other,
            agent: w.agents[1],
        });
        let (window, ws) = open_tall(cx, home.path());
        go_to(cx, window, &ws, w.channel, w.thread);
        Try {
            _home: home,
            tmp,
            _daemon: daemon,
            w,
            other,
            window,
            ws,
        }
    }

    fn touch(&self, name: &str) {
        std::fs::write(self.tmp.path().join(name), "").unwrap();
    }

    /// Forge asks from a run that ends once `a` is there.
    fn ask(&self, cx: &mut TestAppContext, text: &str, work: bool) -> StoredAsk {
        let known: Vec<_> = self.asks(cx).iter().map(|a| a.id).collect();
        let thread = self.w.thread;
        if self.live(cx, thread).is_none() {
            self.w.post("@Forge HOLD-a fix it");
        }
        wait_until(cx, "Forge to work", |cx| self.live(cx, thread).is_some());
        let run = self.live(cx, thread).unwrap();
        let _: serde_json::Value = self.w.ask(Request::AskProject {
            run,
            project: "supakit".into(),
            text: text.into(),
            changes_files: work,
            agent: None,
        });
        wait_until(cx, "the ask", |cx| {
            self.asks(cx).iter().any(|a| !known.contains(&a.id))
        });
        let mut asks = self.asks(cx);
        asks.retain(|a| !known.contains(&a.id));
        asks.remove(0)
    }

    fn asks(&self, cx: &mut TestAppContext) -> Vec<StoredAsk> {
        self.ws.read_with(cx, |ws, _| {
            let state = ws.state();
            state
                .messages(self.w.thread)
                .iter()
                .filter_map(|m| state.ask(m.ask?).cloned())
                .collect()
        })
    }

    fn live(&self, cx: &mut TestAppContext, thread: ThreadId) -> Option<RunId> {
        self.ws.read_with(cx, |ws, _| {
            let live = ws.state().live_runs(thread);
            live.iter()
                .find(|r| r.status == crew_core::event::RunStatus::Working)
                .map(|r| r.id)
        })
    }

    fn now(&self, cx: &mut TestAppContext, ask: &StoredAsk) -> StoredAsk {
        self.ws
            .read_with(cx, |ws, _| ws.state().ask(ask.id).cloned().unwrap())
    }

    fn until(&self, cx: &mut TestAppContext, ask: &StoredAsk, state: AskState) -> StoredAsk {
        wait_until(cx, "the ask's next state", |cx| {
            self.now(cx, ask).state == state
        });
        cx.run_until_parked();
        self.now(cx, ask)
    }

    fn click(&self, cx: &mut TestAppContext, id: String) {
        click(cx, self.window, id);
        cx.run_until_parked();
    }

    fn has(&self, cx: &mut TestAppContext, id: String) -> bool {
        has(cx, self.window, id)
    }

    fn label(&self, cx: &mut TestAppContext, id: String) -> String {
        label_of(cx, self.window, id.clone()).unwrap_or_else(|| panic!("no {id}"))
    }

    fn pick(&self, cx: &mut TestAppContext, window: AnyWindowHandle, button: String, ix: usize) {
        click(cx, window, button);
        cx.update_window(window, |_, window, cx| {
            use gpui_kit::test::TestWindowExt as _;
            window.render_frame(cx);
            window.within("popup-menu").click(ix, cx);
        })
        .unwrap();
        cx.run_until_parked();
    }

    fn settings(&self, cx: &mut TestAppContext, project: ProjectId) -> ProjectAsks {
        press(cx, self.window, "cmd-,");
        click(cx, self.window, "settings-nav-projects");
        click(cx, self.window, format!("settings-project-{project}"));
        wait_until(cx, "who may ask", |cx| self.known(cx, project).is_some());
        self.known(cx, project).unwrap()
    }

    fn known(&self, cx: &mut TestAppContext, project: ProjectId) -> Option<ProjectAsks> {
        self.ws
            .read_with(cx, |ws, _| ws.state().project_asks(project).cloned())
    }

    fn approval(&self, cx: &mut TestAppContext, ask: &StoredAsk) -> StoredApproval {
        let id = ask.approval.unwrap();
        self.ws
            .read_with(cx, |ws, _| ws.state().approval(id).cloned().unwrap())
    }
}

fn card(ask: &StoredAsk) -> ApprovalId {
    ask.approval.expect("a card")
}

#[gpui_kit::test]
fn a_question_is_allowed_waited_for_and_answered(cx: &mut TestAppContext) {
    let t = Try::new(cx);
    let ask = t.ask(cx, &format!("{QUESTION} HOLD-b"), false);
    let id = card(&ask);
    assert_eq!(
        t.label(cx, format!("approval-{id}")),
        "Needs you · Forge wants to ask supakit"
    );
    assert_eq!(
        t.label(cx, format!("approval-text-{id}")),
        format!("{QUESTION} HOLD-b")
    );
    assert_eq!(
        t.label(cx, format!("approval-agent-{id}")),
        "Answers: Scout, haiku"
    );
    assert!(shows(cx, t.window, "Read only"));
    for button in ["allow", "always", "edit", "decline"] {
        assert!(t.has(cx, format!("approval-{button}-{id}")), "{button}");
    }
    t.touch("a");
    t.click(cx, format!("approval-allow-{id}"));
    let waiting = t.until(cx, &ask, AskState::Waiting);
    assert!(
        t.label(cx, format!("approval-{id}"))
            .starts_with("You let Forge ask supakit")
    );
    wait_until(cx, "the wait", |cx| {
        t.has(cx, format!("ask-wait-{}", ask.id))
    });
    let wait = t.label(cx, format!("ask-wait-{}", ask.id));
    assert!(wait.starts_with("Scout is looking in supakit"), "{wait}");
    assert!(
        changes_within(cx, t.window, format!("ask-time-{}", ask.id), 1500),
        "its time moves on"
    );

    t.touch("b");
    let answered = t.until(cx, &waiting, AskState::Answered);
    assert!(!t.has(cx, format!("ask-wait-{}", ask.id)));
    let head = t.label(cx, format!("ask-answer-{}", ask.id));
    assert!(head.starts_with("Scout in supakit · "), "{head}");
    assert!(head.ends_with(" · $0.06"), "{head}");
    let outcome = answered.outcome.unwrap();
    assert_eq!(
        t.label(cx, format!("message-body-{outcome}")),
        "In the user's `Date`."
    );

    t.click(cx, format!("ask-open-{}", ask.id));
    let there = answered.to_thread.unwrap();
    t.ws.read_with(cx, |ws, _| assert_eq!(ws.nav.thread, Some(there)));
    assert_eq!(
        t.label(cx, "ask-from".into()),
        "Forge asked from fix the login in supapulse"
    );
    assert!(shows(cx, t.window, &format!("{QUESTION} HOLD-b")));
    t.click(cx, "ask-from-thread".into());
    t.ws.read_with(cx, |ws, _| assert_eq!(ws.nav.thread, Some(t.w.thread)));
}

#[gpui_kit::test]
fn the_card_stands_under_the_reply_that_asked(cx: &mut TestAppContext) {
    let t = Try::new(cx);
    let ask = t.ask(cx, QUESTION, false);
    let card = format!("approval-{}", card(&ask));
    let reply = |cx: &mut TestAppContext| {
        t.ws.read_with(cx, |ws, _| {
            let messages = ws.state().messages(t.w.thread);
            let reply = messages
                .iter()
                .find(|m| m.run == Some(ask.from_run) && m.ask.is_none())?;
            Some(format!("message-body-{}", reply.id))
        })
    };
    assert_eq!(reply(cx), None, "the run still works");
    assert!(t.has(cx, card.clone()));
    t.touch("a");
    wait_until(cx, "Forge's reply", |cx| reply(cx).is_some());
    let reply = reply(cx).unwrap();
    let reply = bounds_of(cx, t.window, reply).unwrap();
    assert!(reply.bottom() <= bounds_of(cx, t.window, card).unwrap().top());
}

#[gpui_kit::test]
fn the_picked_agent_answers(cx: &mut TestAppContext) {
    let t = Try::new(cx);
    let ask = t.ask(cx, QUESTION, false);
    let id = card(&ask);
    t.pick(cx, t.window, format!("approval-agent-{id}"), 0);
    assert_eq!(
        t.label(cx, format!("approval-agent-{id}")),
        "Answers: Forge, haiku"
    );
    t.click(cx, format!("approval-allow-{id}"));
    let ask = t.until(cx, &ask, AskState::Answered);
    assert_eq!(ask.to_agent, t.w.agents[0]);
}

#[gpui_kit::test]
fn an_edited_question_is_what_is_asked(cx: &mut TestAppContext) {
    let t = Try::new(cx);
    let ask = t.ask(cx, QUESTION, false);
    let id = card(&ask);
    press(cx, t.window, "cmd-enter");
    assert_eq!(
        t.now(cx, &ask).state,
        AskState::Pending,
        "no reflex allows it"
    );
    t.click(cx, format!("approval-edit-{id}"));
    assert!(!t.has(cx, format!("approval-edit-{id}")));
    press(cx, t.window, "cmd-a");
    type_text(cx, t.window, "Which zone?");
    press(cx, t.window, "cmd-enter");
    let ask = t.until(cx, &ask, AskState::Answered);
    assert_eq!(ask.body, "Which zone?");
}

#[gpui_kit::test]
fn a_denied_question_says_so_once(cx: &mut TestAppContext) {
    let t = Try::new(cx);
    let ask = t.ask(cx, QUESTION, false);
    let id = card(&ask);
    t.click(cx, format!("approval-decline-{id}"));
    t.until(cx, &ask, AskState::Denied);
    assert!(
        t.label(cx, format!("approval-{id}"))
            .starts_with("You didn't let Forge ask supakit")
    );
    let outcome = t.now(cx, &ask).outcome.expect("its outcome");
    assert!(!t.has(cx, format!("message-{outcome}")));
    assert!(!t.has(cx, format!("message-body-{outcome}")));
}

#[gpui_kit::test]
fn always_allow_asks_the_next_one_at_once(cx: &mut TestAppContext) {
    let t = Try::new(cx);
    let first = t.ask(cx, QUESTION, false);
    t.click(cx, format!("approval-always-{}", card(&first)));
    t.until(cx, &first, AskState::Answered);
    let next = t.ask(cx, "And the week?", false);
    assert_eq!(next.approval, None);
    let sent = t.label(cx, format!("ask-sent-{}", next.id));
    assert!(sent.starts_with("Forge asked supakit"), "{sent}");
    t.until(cx, &next, AskState::Answered);
    let head = t.label(cx, format!("ask-answer-{}", next.id));
    assert!(!head.contains('$'), "it cost nothing more: {head}");

    let asks = t.settings(cx, t.w.project);
    assert_eq!(asks.allowed, [t.other]);
    assert_eq!(
        t.label(cx, format!("asks-forget-{}", t.other)),
        "Remove supakit"
    );
    t.click(cx, format!("asks-forget-{}", t.other));
    wait_until(cx, "it to go", |cx| {
        t.known(cx, t.w.project).unwrap().allowed.is_empty()
    });
    assert!(!t.has(cx, format!("asks-forget-{}", t.other)));
}

#[gpui_kit::test]
fn a_failed_question_can_be_asked_again_once(cx: &mut TestAppContext) {
    let t = Try::new(cx);
    let ask = t.ask(cx, "BREAK it", false);
    t.click(cx, format!("approval-allow-{}", card(&ask)));
    let failed = t.until(cx, &ask, AskState::Failed);
    let line = t.label(cx, format!("ask-failed-{}", ask.id));
    assert!(line.starts_with("supakit didn't answer: "), "{line}");
    t.click(cx, format!("ask-retry-{}", ask.id));
    wait_until(cx, "it asked again", |cx| t.asks(cx).len() > 1);
    wait_until(cx, "the button to go", |cx| {
        !t.has(cx, format!("ask-retry-{}", failed.id))
    });
    assert!(t.has(cx, format!("ask-failed-{}", failed.id)));
}

#[gpui_kit::test]
fn stop_ends_the_wait(cx: &mut TestAppContext) {
    let t = Try::new(cx);
    let ask = t.ask(cx, "HOLD-b", false);
    t.touch("a");
    t.click(cx, format!("approval-allow-{}", card(&ask)));
    t.until(cx, &ask, AskState::Waiting);
    let stop = format!("ask-stop-{}", ask.id);
    wait_until(cx, "Stop", |cx| t.has(cx, stop.clone()));
    assert_eq!(t.label(cx, stop.clone()), "Stop Scout in supakit");
    t.click(cx, stop);
    t.until(cx, &ask, AskState::Failed);
}

#[gpui_kit::test]
fn past_the_limit_it_can_only_be_allowed_once_more(cx: &mut TestAppContext) {
    let t = Try::new(cx);
    let ask = t.ask(cx, QUESTION, false);
    let id = card(&ask);
    let mut approval = t.approval(cx, &ask);
    let ApprovalKind::Ask { asked, .. } = &mut approval.kind else {
        panic!("not an ask");
    };
    *asked = 3;
    let thread = t.w.thread;
    send(cx, &t.ws, vec![ServerMsg::Approval { thread, approval }]);
    assert_eq!(
        t.label(cx, format!("approval-{id}")),
        "Needs you · Forge has asked other projects 3 times here"
    );
    assert_eq!(
        t.label(cx, format!("approval-allow-{id}")),
        "Allow one more"
    );
    assert!(!t.has(cx, format!("approval-always-{id}")));
}

#[gpui_kit::test]
fn work_is_never_always_allowed(cx: &mut TestAppContext) {
    let t = Try::new(cx);
    let ask = t.ask(cx, "Add a `timeZone` option.", true);
    let id = card(&ask);
    assert_eq!(
        t.label(cx, format!("approval-{id}")),
        "Needs you · Forge wants to give supakit work"
    );
    assert_eq!(
        t.label(cx, format!("approval-agent-{id}")),
        "Works on it: Luna, haiku"
    );
    assert!(shows(cx, t.window, "Can change files"));
    assert_eq!(t.label(cx, format!("approval-allow-{id}")), "Allow");
    assert!(!t.has(cx, format!("approval-always-{id}")));
    t.click(cx, format!("approval-allow-{id}"));
    t.until(cx, &ask, AskState::Answered);
}

#[gpui_kit::test]
fn a_thread_in_its_own_window_shares_the_pick(cx: &mut TestAppContext) {
    let t = Try::new(cx);
    let ask = t.ask(cx, QUESTION, false);
    let id = card(&ask);
    let thread = t.w.thread;
    cx.update_window(t.window, |_, window, cx| {
        t.ws.update(cx, |ws, cx| ws.open_in_window(thread, window, cx));
    })
    .unwrap();
    cx.run_until_parked();
    let (own, _) =
        t.ws.read_with(cx, |ws, _| ws.windows.of(thread))
            .expect("its window");
    t.pick(cx, own, format!("approval-agent-{id}"), 0);
    assert_eq!(
        label_of(cx, own, format!("approval-agent-{id}")).as_deref(),
        Some("Answers: Forge, haiku")
    );
    click(cx, own, format!("approval-allow-{id}"));
    let ask = t.until(cx, &ask, AskState::Answered);
    assert_eq!(ask.to_agent, t.w.agents[0]);
    wait_until(cx, "the answer there", |cx| {
        has(cx, own, format!("ask-answer-{}", ask.id))
    });
}

#[gpui_kit::test]
fn a_question_waiting_for_you_only_opens_from_the_running_page(cx: &mut TestAppContext) {
    let t = Try::new(cx);
    let ask = t.ask(cx, QUESTION, false);
    let id = card(&ask);
    cx.update_window(t.window, |_, window, cx| {
        t.ws.update(cx, |ws, cx| ws.show_running(window, cx));
    })
    .unwrap();
    cx.run_until_parked();
    assert!(t.has(cx, format!("running-ask-open-{id}")));
    assert!(!t.has(cx, format!("running-allow-{id}")));
    assert!(shows(cx, t.window, "Wants to ask supakit"));
}

#[gpui_kit::test]
fn a_project_says_who_asks_and_who_answers(cx: &mut TestAppContext) {
    let t = Try::new(cx);
    let asks = t.settings(cx, t.other);
    assert!(asks.on, "on by default");
    assert_eq!(asks.answerer, Some(t.w.agents[1]));
    assert_eq!(
        t.label(cx, "asks-answerer".into()),
        "Who answers questions here: Scout, haiku"
    );
    t.pick(cx, t.window, "asks-answerer".into(), 0);
    wait_until(cx, "Forge", |cx| {
        t.known(cx, t.other).unwrap().answerer == Some(t.w.agents[0])
    });
    t.click(cx, "asks-off".into());
    wait_until(cx, "off", |cx| !t.known(cx, t.other).unwrap().on);
    assert_eq!(t.label(cx, "asks-off".into()), "Off (selected)");
    // Focused by the click, the keyboard goes on from it.
    press(cx, t.window, "tab enter");
    wait_until(cx, "on", |cx| t.known(cx, t.other).unwrap().on);
}
