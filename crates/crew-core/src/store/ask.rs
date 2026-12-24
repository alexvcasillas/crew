use rusqlite::{OptionalExtension, Row, params};
use uuid::Uuid;

use super::{
    RUN_COLUMNS, Result, Store, StoreError, StoredRun, enum_text, now_ms, parse_enum, read_run,
    status_text, uuid_col,
};
use crate::agent::AgentSpec;
use crate::ask::{AskState, NewAsk, Reads, StoredAsk, can_answer};
use crate::event::RunStatus;
use crate::ids::{AgentId, ApprovalId, AskId, ChannelId, MessageId, ProjectId, RunId, ThreadId};

const ASKS: &str = "SELECT a.id, a.from_thread, a.from_run, a.from_agent, a.to_project, a.to_agent,
     a.work, a.body, a.state, a.approval_id, a.to_thread, a.to_run, a.reason, a.reply_run,
     a.outcome, a.created_at, a.sent_at, a.ended_at, t.title, f.id, f.name, p.name,
     EXISTS (SELECT 1 FROM asks n WHERE n.from_thread = a.from_thread AND n.retry_of = a.id),
     (SELECT SUM(COALESCE(r.awake_ms, r.ended_at - r.started_at)) FROM runs r WHERE r.ask = a.id),
     (SELECT SUM(r.cost_micros) FROM runs r WHERE r.ask = a.id)
     FROM asks a JOIN threads t ON t.id = a.from_thread JOIN channels c ON c.id = t.channel_id
     JOIN projects f ON f.id = c.project_id JOIN projects p ON p.id = a.to_project";

fn id(r: &Row, idx: usize) -> rusqlite::Result<Option<Uuid>> {
    let text: Option<String> = r.get(idx)?;
    Ok(text.and_then(|t| Uuid::parse_str(&t).ok()))
}

fn read_ask(r: &Row) -> rusqlite::Result<Result<StoredAsk>> {
    let state: String = r.get(8)?;
    let ask = StoredAsk {
        id: AskId(uuid_col(r, 0)?),
        from_thread: ThreadId(uuid_col(r, 1)?),
        from_run: RunId(uuid_col(r, 2)?),
        from_agent: AgentId(uuid_col(r, 3)?),
        to_project: ProjectId(uuid_col(r, 4)?),
        to_agent: AgentId(uuid_col(r, 5)?),
        work: r.get(6)?,
        body: r.get(7)?,
        state: AskState::Closed,
        approval: id(r, 9)?.map(ApprovalId),
        to_thread: id(r, 10)?.map(ThreadId),
        to_run: id(r, 11)?.map(RunId),
        reason: r.get(12)?,
        reply_run: id(r, 13)?.map(RunId),
        outcome: id(r, 14)?.map(MessageId),
        created_at: r.get(15)?,
        sent_at: r.get(16)?,
        ended_at: r.get(17)?,
        from_title: r.get(18)?,
        from_project: ProjectId(uuid_col(r, 19)?),
        from_name: r.get(20)?,
        to_name: r.get(21)?,
        retried: r.get(22)?,
        took_ms: r.get::<_, Option<i64>>(23)?.map(|ms| ms.max(0)),
        cost_micros: r.get::<_, Option<i64>>(24)?.map(|n| n.max(0) as u64),
    };
    Ok(parse_enum(&state).map(|state| StoredAsk { state, ..ask }))
}

impl Store {
    fn read_asks(&self, tail: &str, args: impl rusqlite::Params) -> Result<Vec<StoredAsk>> {
        let mut stmt = self.conn.prepare(&format!("{ASKS} {tail}"))?;
        let rows = stmt.query_map(args, read_ask)?;
        rows.map(|r| r?).collect()
    }

    pub fn create_ask(&self, new: &NewAsk) -> Result<AskId> {
        let id = AskId::new();
        let run = self.run(new.run)?;
        self.conn.execute(
            "INSERT INTO asks (id, from_thread, from_run, from_agent, to_project, to_agent, work,
                               body, state, retry_of, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                id.to_string(),
                run.thread.to_string(),
                run.id.to_string(),
                run.agent.to_string(),
                new.to_project.to_string(),
                new.to_agent.to_string(),
                new.work,
                new.body,
                enum_text(&AskState::Pending)?,
                new.retry_of.map(|a| a.to_string()),
                now_ms()
            ],
        )?;
        Ok(id)
    }

    pub fn ask(&self, id: AskId) -> Result<StoredAsk> {
        self.read_asks("WHERE a.id = ?1", [id.to_string()])?
            .pop()
            .ok_or(StoreError::NotFound("ask"))
    }

    /// What was asked from the thread, oldest first.
    pub fn asks(&self, from: ThreadId) -> Result<Vec<StoredAsk>> {
        self.read_asks(
            "WHERE a.from_thread = ?1 ORDER BY a.created_at, a.rowid",
            [from.to_string()],
        )
    }

    /// What was asked from the thread or is answered in it, oldest first.
    pub fn asks_about(&self, thread: ThreadId) -> Result<Vec<StoredAsk>> {
        self.read_asks(
            "WHERE a.from_thread = ?1 OR a.to_thread = ?1 ORDER BY a.created_at, a.rowid",
            [thread.to_string()],
        )
    }

    /// The ones with a card or an answer still to come, oldest first.
    pub fn open_asks(&self) -> Result<Vec<StoredAsk>> {
        self.read_asks(
            "WHERE a.state IN ('pending', 'waiting') ORDER BY a.created_at, a.rowid",
            [],
        )
    }

    /// Ended ones whose asker never started the run that was to read the outcome.
    pub fn undelivered_asks(&self) -> Result<Vec<StoredAsk>> {
        self.read_asks(
            "JOIN runs q ON q.id = a.reply_run WHERE q.session_id = '' AND q.status = ?1
             ORDER BY a.ended_at, a.rowid",
            [status_text(&RunStatus::Interrupted)?],
        )
    }

    pub fn asks_sent(&self, from: ThreadId) -> Result<u32> {
        Ok(self.conn.query_row(
            "SELECT COUNT(*) FROM asks WHERE from_thread = ?1 AND sent_at IS NOT NULL",
            [from.to_string()],
            |r| r.get(0),
        )?)
    }

    /// Where the agent last answered a question from the thread, unless that was archived.
    pub fn ask_thread(
        &self,
        from: ThreadId,
        project: ProjectId,
        agent: AgentId,
    ) -> Result<Option<ThreadId>> {
        let found = self
            .conn
            .query_row(
                "SELECT t.id FROM asks a JOIN threads t ON t.id = a.to_thread
                 JOIN channels c ON c.id = t.channel_id
                 WHERE a.from_thread = ?1 AND a.to_project = ?2 AND a.to_agent = ?3
                   AND a.work = 0 AND t.archived_at IS NULL AND c.archived_at IS NULL
                 ORDER BY a.sent_at DESC, a.rowid DESC LIMIT 1",
                params![from.to_string(), project.to_string(), agent.to_string()],
                |r| uuid_col(r, 0).map(ThreadId),
            )
            .optional()?;
        Ok(found)
    }

    pub fn set_ask_approval(&self, id: AskId, approval: ApprovalId) -> Result<()> {
        self.conn.execute(
            "UPDATE asks SET approval_id = ?2 WHERE id = ?1",
            params![id.to_string(), approval.to_string()],
        )?;
        Ok(())
    }

    /// What the user changed on the card.
    pub fn edit_ask(&self, id: AskId, agent: AgentId, body: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE asks SET to_agent = ?2, body = ?3 WHERE id = ?1 AND state = 'pending'",
            params![id.to_string(), agent.to_string(), body],
        )?;
        Ok(())
    }

    /// `false` when it already ended or was sent.
    pub fn send_ask(&self, id: AskId, thread: ThreadId, run: RunId) -> Result<bool> {
        self.in_transaction(|s| {
            let sent = s.conn.execute(
                "UPDATE asks SET state = 'waiting', to_thread = ?2, to_run = ?3, sent_at = ?4
                 WHERE id = ?1 AND state = 'pending'",
                params![
                    id.to_string(),
                    thread.to_string(),
                    run.to_string(),
                    now_ms()
                ],
            )?;
            if sent == 0 {
                return Ok(false);
            }
            s.conn.execute(
                "UPDATE runs SET ask = ?2 WHERE id = ?1",
                params![run.to_string(), id.to_string()],
            )?;
            s.conn.execute(
                "UPDATE threads SET ask = ?2 WHERE id = ?1 AND ask IS NULL",
                params![thread.to_string(), id.to_string()],
            )?;
            Ok(true)
        })
    }

    /// The runs on it, oldest first: the first one, and those it was steered or handed on to.
    pub fn ask_runs(&self, id: AskId) -> Result<Vec<StoredRun>> {
        let mut stmt = self
            .conn
            .prepare(&format!("{RUN_COLUMNS} WHERE ask = ?1 ORDER BY ord"))?;
        let rows = stmt.query_map([id.to_string()], read_run)?;
        rows.map(|r| r?).collect()
    }

    /// Whether a card to hand it on still waits for the user, in a thread that is still open.
    pub fn ask_handing_on(&self, id: AskId) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM runs r JOIN approvals p ON p.run_id = r.id
             JOIN threads t ON t.id = p.thread_id JOIN channels c ON c.id = t.channel_id
             WHERE r.ask = ?1 AND p.status = 'pending' AND p.kind = 'handoff'
               AND t.archived_at IS NULL AND c.archived_at IS NULL)",
            [id.to_string()],
            |r| r.get(0),
        )?)
    }

    /// Who is on it now, and the run, if one is.
    pub fn set_ask_run(&self, id: AskId, agent: AgentId, run: Option<RunId>) -> Result<()> {
        self.conn.execute(
            "UPDATE asks SET to_agent = ?2, to_run = ?3 WHERE id = ?1",
            params![
                id.to_string(),
                agent.to_string(),
                run.map(|r| r.to_string())
            ],
        )?;
        Ok(())
    }

    /// `to`, still queued, goes on with what `from` was asked.
    pub fn pass_ask(&self, from: RunId, to: RunId) -> Result<()> {
        self.conn.execute(
            "UPDATE runs SET ask = (SELECT a.id FROM asks a JOIN runs f ON f.ask = a.id
                                    WHERE f.id = ?1 AND a.state = 'waiting')
             WHERE id = ?2 AND ask IS NULL AND status = 'queued'",
            params![from.to_string(), to.to_string()],
        )?;
        Ok(())
    }

    /// `false` when it had already ended, so its outcome is never told twice.
    pub fn end_ask(&self, id: AskId, state: AskState, reason: Option<&str>) -> Result<bool> {
        let changed = self.conn.execute(
            "UPDATE asks SET state = ?2, reason = ?3, ended_at = ?4
             WHERE id = ?1 AND state IN ('pending', 'waiting')",
            params![id.to_string(), enum_text(&state)?, reason, now_ms()],
        )?;
        Ok(changed == 1)
    }

    pub fn set_ask_outcome(
        &self,
        id: AskId,
        message: MessageId,
        reply: Option<RunId>,
    ) -> Result<()> {
        self.conn.execute(
            "UPDATE asks SET outcome = ?2, reply_run = ?3 WHERE id = ?1",
            params![
                id.to_string(),
                message.to_string(),
                reply.map(|r| r.to_string())
            ],
        )?;
        Ok(())
    }

    pub fn add_ask_message(
        &self,
        t: ThreadId,
        body: &str,
        run: RunId,
        approval: Option<ApprovalId>,
        ask: AskId,
    ) -> Result<MessageId> {
        let id = self.insert_message(t, super::Author::System, body, Some(run), approval, false)?;
        self.set_message_ask(id, ask)?;
        Ok(id)
    }

    pub fn set_message_ask(&self, message: MessageId, ask: AskId) -> Result<()> {
        self.conn.execute(
            "UPDATE messages SET ask = ?2 WHERE id = ?1",
            params![message.to_string(), ask.to_string()],
        )?;
        Ok(())
    }

    pub fn asks_on(&self, p: ProjectId) -> Result<bool> {
        Ok(self.setting(&format!("asks:{p}"))?.as_deref() != Some("0"))
    }

    /// Off also forgets what was always allowed.
    pub fn set_asks_on(&self, p: ProjectId, on: bool) -> Result<()> {
        self.in_transaction(|s| {
            if !on {
                s.delete_setting(&format!("asks_allowed:{p}"))?;
            }
            s.set_setting(&format!("asks:{p}"), if on { "1" } else { "0" })
        })
    }

    /// The projects `p` may ask without a card, by name.
    pub fn asks_allowed(&self, p: ProjectId) -> Result<Vec<ProjectId>> {
        let kept = self.kept_allowed(p)?;
        let mut open = self.projects()?;
        open.retain(|q| kept.contains(&q.id));
        open.sort_by_key(|q| q.name.to_lowercase());
        Ok(open.into_iter().map(|q| q.id).collect())
    }

    fn kept_allowed(&self, p: ProjectId) -> Result<Vec<ProjectId>> {
        match self.setting(&format!("asks_allowed:{p}"))? {
            Some(json) => Ok(serde_json::from_str(&json)?),
            None => Ok(Vec::new()),
        }
    }

    pub fn allow_asks(&self, p: ProjectId, to: ProjectId, allow: bool) -> Result<()> {
        let mut kept = self.kept_allowed(p)?;
        kept.retain(|q| *q != to);
        if allow {
            kept.push(to);
        }
        self.set_setting(&format!("asks_allowed:{p}"), &serde_json::to_string(&kept)?)
    }

    pub fn set_answerer(&self, p: ProjectId, agent: AgentId) -> Result<()> {
        self.set_setting(&format!("asks_answerer:{p}"), &agent.to_string())
    }

    /// The project's agents and the open channel each works in, its first channel's first.
    pub fn project_agents(&self, p: ProjectId) -> Result<Vec<(AgentId, AgentSpec, ChannelId)>> {
        let all = self.agents()?;
        let mut out: Vec<(AgentId, AgentSpec, ChannelId)> = Vec::new();
        for c in self.channels(p)? {
            if c.archived_at.is_some() {
                continue;
            }
            let listed = self.channel_agents(c.id)?;
            let everyone = listed.is_empty() && !c.own_agents;
            for (a, spec) in &all {
                if (everyone || listed.contains(a)) && !out.iter().any(|(b, ..)| b == a) {
                    out.push((*a, spec.clone(), c.id));
                }
            }
        }
        Ok(out)
    }

    /// Who answers questions other projects ask `p`: the chosen agent, else its first read-only
    /// one, else its first that can be held to reading.
    pub fn answerer(&self, p: ProjectId, reads: Reads) -> Result<Option<AgentId>> {
        let agents = self.project_agents(p)?;
        let chosen = self.setting(&format!("asks_answerer:{p}"))?;
        let mut can = agents
            .iter()
            .filter(|(_, s, _)| can_answer(&s.runtime, reads));
        Ok(can
            .clone()
            .find(|(a, ..)| Some(a.to_string()) == chosen)
            .or_else(|| can.clone().find(|(_, s, _)| !s.permission_mode.edits()))
            .or_else(|| can.next())
            .map(|(a, ..)| *a))
    }

    /// Who starts on work for `p`: its answering agent, else the asking one, else its first that
    /// may change files.
    pub fn worker(&self, p: ProjectId, asker: AgentId) -> Result<Option<AgentId>> {
        let agents = self.project_agents(p)?;
        let edits = |a: AgentId| {
            agents
                .iter()
                .any(|(b, s, _)| *b == a && s.permission_mode.edits())
        };
        let answerer = self.answerer(p, Reads::ALL)?;
        Ok(answerer
            .into_iter()
            .chain([asker])
            .chain(agents.iter().map(|(a, ..)| *a))
            .find(|a| edits(*a)))
    }
}
