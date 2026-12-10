//! `crew-mcp --control`: tools that let an AI tool do in Crew what a
//! person does there. Every connection to crewd says it is this server
//! first, and crewd refuses it unless that is turned on in Crew's
//! settings. What may lose work, merges or stops everything is not done
//! on the first call: the answer says what would happen and the word to
//! send back to go ahead.

use std::hash::{Hash, Hasher};
use std::path::Path;

use crew_core::store::Author;
use crew_proto::{ClientMsg, PROTO_VERSION, PrAction, Request, ServerMsg, read_frame, write_frame};
use serde_json::{Value, json};
use tokio::net::UnixStream;

use crate::{CONNECT_TIMEOUT, UNREACHABLE, exchange};

/// The most of a patch `changes` gives, in bytes.
const PATCH_LIMIT: usize = 20_000;

fn tool(name: &str, description: &str, props: Value, required: &[&str]) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": {"type": "object", "properties": props, "required": required},
    })
}

fn text_prop(description: &str) -> Value {
    json!({"type": "string", "description": description})
}

fn confirm_prop() -> Value {
    text_prop("The word a first call gave you, to go ahead.")
}

/// The tools of the control server.
pub(crate) fn tools() -> Value {
    let thread = || text_prop("A thread's id.");
    let repo = || {
        text_prop("In a folder of repos: the repo, relative to the folder. Leave out otherwise.")
    };
    json!([
        tool(
            "overview",
            "What Crew holds right now: projects with their channels, agents, live runs and pending approvals. Start here to find ids.",
            json!({}),
            &[],
        ),
        tool(
            "threads",
            "A channel's threads, with their worktree and branch.",
            json!({"channel": text_prop("A channel's id.")}),
            &["channel"],
        ),
        tool(
            "read_thread",
            "A thread's messages, oldest first.",
            json!({"thread": thread(), "last": {"type": "integer", "description": "Only the last this many."}}),
            &["thread"],
        ),
        tool(
            "new_thread",
            "Starts a thread in a channel. Answers with its id.",
            json!({"channel": text_prop("A channel's id."), "title": text_prop("What it is about.")}),
            &["channel", "title"],
        ),
        tool(
            "post",
            "Posts a message in a thread, as the person using Crew. Mention an agent with @Name to start a run.",
            json!({"thread": thread(), "body": text_prop("The message.")}),
            &["thread", "body"],
        ),
        tool(
            "stop",
            "Stops one run, every run of a thread, or with all: true everything (that asks first).",
            json!({"run": text_prop("A run's id."), "thread": thread(), "all": {"type": "boolean"}, "confirm": confirm_prop()}),
            &[],
        ),
        tool(
            "decide",
            "Answers a pending approval: a handoff or a permission ask.",
            json!({"approval": text_prop("The approval's id."), "approve": {"type": "boolean"}, "brief": text_prop("For a handoff: a brief to use instead of the agent's.")}),
            &["approval", "approve"],
        ),
        tool(
            "changes",
            "A thread's uncommitted files, and what its branch has committed. With patch: true also the diff, cut if it is long.",
            json!({"thread": thread(), "patch": {"type": "boolean"}}),
            &["thread"],
        ),
        tool(
            "commit",
            "Commits everything uncommitted in a thread's worktree.",
            json!({"thread": thread(), "message": text_prop("The commit message."), "repo": repo()}),
            &["thread", "message"],
        ),
        tool(
            "discard",
            "Removes a thread's worktree, uncommitted changes included. Asks first.",
            json!({"thread": thread(), "delete_branch": {"type": "boolean", "description": "Also delete the branch when it has commits."}, "confirm": confirm_prop()}),
            &["thread"],
        ),
        tool(
            "open_pr",
            "Commits what is uncommitted, pushes the thread's branch and opens a pull request on GitHub.",
            json!({"thread": thread(), "title": text_prop("The pull request's title."), "base": text_prop("The branch to merge into.")}),
            &["thread", "title", "base"],
        ),
        tool(
            "pr",
            "What GitHub says about a thread's pull request: checks, reviews, whether it can merge.",
            json!({"thread": thread(), "repo": repo()}),
            &["thread"],
        ),
        tool(
            "pr_action",
            "Does something to a thread's pull request on GitHub. action is one of {\"do\":\"merge\",\"method\":\"squash|merge|rebase\",\"auto\":false} (asks first), {\"do\":\"update_branch\"}, {\"do\":\"ready\"}, {\"do\":\"draft\"}, {\"do\":\"review\",\"verdict\":\"approve|request_changes|comment\",\"body\":\"…\"}, {\"do\":\"comment\",\"body\":\"…\"}, {\"do\":\"rerun_failed\"}.",
            json!({"thread": thread(), "repo": repo(), "action": {"type": "object"}, "confirm": confirm_prop()}),
            &["thread", "action"],
        ),
        tool(
            "clean_up",
            "Removes the worktree and branch of a thread whose pull request is merged. Without force nothing is removed where work would be lost, and the answer says what; with force it asks first.",
            json!({"thread": thread(), "force": {"type": "boolean"}, "confirm": confirm_prop()}),
            &["thread"],
        ),
        tool(
            "search",
            "Searches threads, messages and files across Crew.",
            json!({"query": text_prop("What to look for.")}),
            &["query"],
        ),
        tool(
            "request",
            "Sends crewd any request of its protocol, for what the other tools don't cover: {\"type\":\"list_agents\"}, {\"type\":\"rename_thread\",\"thread\":\"…\",\"title\":\"…\"}, {\"type\":\"archive_thread\",\"thread\":\"…\",\"archived\":true}, {\"type\":\"create_channel\",\"project\":\"…\",\"name\":\"…\"}, {\"type\":\"set_pr_settings\",\"settings\":{\"auto_cleanup\":true}}, {\"type\":\"run_job_now\",\"job\":\"…\"} and so on. Removing a project, deleting an agent or a job and stopping everything ask first.",
            json!({"request": {"type": "object"}, "confirm": confirm_prop()}),
            &["request"],
        ),
    ])
}

/// What a request that isn't done at once would do, in a sentence.
fn risk(req: &Request) -> Option<String> {
    Some(match req {
        Request::Discard { .. } => {
            "discard the thread's worktree with everything uncommitted in it".into()
        }
        Request::CleanUp { force: true, .. } => {
            "remove the thread's worktree and branch even where work would be lost".into()
        }
        Request::PrAct {
            action: PrAction::Merge { auto: true, .. },
            ..
        } => "let GitHub merge the pull request by itself once it can".into(),
        Request::PrAct {
            action: PrAction::Merge { .. },
            ..
        } => "merge the pull request on GitHub".into(),
        Request::RemoveProject { .. } => "remove the project from Crew".into(),
        Request::DeleteAgent { .. } => "delete the agent".into(),
        Request::DeleteJob { .. } => "delete the scheduled job".into(),
        Request::StopAll => "stop every run in Crew".into(),
        _ => return None,
    })
}

/// Requests this server never passes on: its own gate, and what belongs
/// to a connection or to a run.
fn shut(req: &Request) -> bool {
    matches!(
        req,
        Request::Hello { .. }
            | Request::ControlHello
            | Request::SetControl { .. }
            | Request::Subscribe { .. }
            | Request::SubscribeAll
            | Request::SubscribeTerminal { .. }
            | Request::UnsubscribeTerminal { .. }
            | Request::Handoff { .. }
            | Request::Report { .. }
            | Request::PermissionAsk { .. }
    )
}

/// The word that confirms exactly `req` in this server.
fn word(salt: u64, req: &Request) -> String {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    salt.hash(&mut hasher);
    serde_json::to_string(req)
        .unwrap_or_default()
        .hash(&mut hasher);
    format!("{:08x}", hasher.finish() as u32)
}

/// Sends `req` to crewd as the control server and waits for the answer.
async fn ask(home: &Path, req: Request) -> Result<Value, String> {
    let mut stream = connect(home).await?;
    exchange(&mut stream, 3, req)
        .await
        .unwrap_or_else(|| Err(UNREACHABLE.into()))
}

/// A connection crewd let in: past `Hello` and `ControlHello`.
async fn connect(home: &Path) -> Result<UnixStream, String> {
    let connect = async {
        let mut stream = UnixStream::connect(home.join("crewd.sock")).await.ok()?;
        let hello = Request::Hello {
            version: PROTO_VERSION,
        };
        if let Err(e) = exchange(&mut stream, 1, hello).await? {
            return Some(Err(e));
        }
        match exchange(&mut stream, 2, Request::ControlHello).await? {
            Ok(_) => Some(Ok(stream)),
            Err(e) => Some(Err(e)),
        }
    };
    match tokio::time::timeout(CONNECT_TIMEOUT, connect).await {
        Ok(Some(found)) => found,
        Ok(None) | Err(_) => Err(UNREACHABLE.into()),
    }
}

/// `value` as the text a tool answers with.
fn shown(value: &Value) -> String {
    match value {
        Value::Null => "Done.".into(),
        Value::String(s) => s.clone(),
        other => serde_json::to_string_pretty(other).unwrap_or_else(|_| other.to_string()),
    }
}

/// The request a tool call asks for, or what is missing.
fn request_of(name: &str, args: &Value) -> Result<Request, String> {
    let read = |value: Value| -> Result<Request, String> {
        serde_json::from_value(value).map_err(|e| format!("I can't read that request: {e}"))
    };
    let need = |key: &str| -> Result<Value, String> {
        match args.get(key) {
            Some(v) if !v.is_null() => Ok(v.clone()),
            _ => Err(format!("{name} needs {key}.")),
        }
    };
    let opt = |key: &str| args.get(key).cloned().unwrap_or(Value::Null);
    match name {
        "threads" => read(json!({"type": "list_threads", "channel": need("channel")?})),
        "new_thread" => read(json!({
            "type": "create_thread", "channel": need("channel")?, "title": need("title")?,
        })),
        "post" => read(json!({
            "type": "post_message", "thread": need("thread")?, "body": need("body")?,
        })),
        "stop" => {
            if args.get("all").and_then(Value::as_bool) == Some(true) {
                Ok(Request::StopAll)
            } else if args.get("run").is_some_and(|v| !v.is_null()) {
                read(json!({"type": "stop_run", "run": need("run")?}))
            } else {
                read(json!({"type": "stop_thread", "thread": need("thread")?}))
            }
        }
        "decide" => read(json!({
            "type": "decide", "approval": need("approval")?, "approve": need("approve")?,
            "brief": opt("brief"),
        })),
        "changes" => read(json!({"type": "thread_diff", "thread": need("thread")?})),
        "commit" => read(json!({
            "type": "commit", "thread": need("thread")?, "message": need("message")?,
            "repo": opt("repo"),
        })),
        "discard" => read(json!({
            "type": "discard", "thread": need("thread")?,
            "delete_branch": args.get("delete_branch").and_then(Value::as_bool).unwrap_or(false),
        })),
        "open_pr" => read(json!({
            "type": "open_pr", "thread": need("thread")?, "title": need("title")?,
            "base": need("base")?,
        })),
        "pr" => read(json!({
            "type": "pr_details", "thread": need("thread")?,
            "repo": args.get("repo").and_then(Value::as_str).unwrap_or(""),
        })),
        "pr_action" => read(json!({
            "type": "pr_act", "thread": need("thread")?, "action": need("action")?,
            "repo": args.get("repo").and_then(Value::as_str).unwrap_or(""),
        })),
        "clean_up" => read(json!({
            "type": "clean_up", "thread": need("thread")?,
            "force": args.get("force").and_then(Value::as_bool).unwrap_or(false),
        })),
        "search" => read(json!({"type": "search", "query": need("query")?})),
        "request" => read(need("request")?),
        other => Err(format!("No tool {other}.")),
    }
}

/// Answers a tool call with `(text, is_error)`. `salt` makes this
/// server's confirming words its own.
pub(crate) async fn call(home: &Path, salt: u64, name: &str, args: &Value) -> (String, bool) {
    let done = match name {
        "overview" => overview(home).await,
        "read_thread" => read_thread(home, args).await,
        _ => match request_of(name, args) {
            Ok(req) => send(home, salt, name, args, req).await,
            Err(e) => Err(e),
        },
    };
    match done {
        Ok(text) => (text, false),
        Err(e) => (e, true),
    }
}

async fn send(
    home: &Path,
    salt: u64,
    name: &str,
    args: &Value,
    req: Request,
) -> Result<String, String> {
    if shut(&req) {
        return Err("That request isn't open to this server.".into());
    }
    if let Some(what) = risk(&req) {
        let word = word(salt, &req);
        if args.get("confirm").and_then(Value::as_str) != Some(word.as_str()) {
            return Ok(format!(
                "Nothing was done. This would {what}. To go ahead, make the same call again with confirm: \"{word}\"."
            ));
        }
    }
    let mut answer = ask(home, req).await?;
    // A long patch is cut, or left out unless asked for.
    if name == "changes" {
        let with_patch = args.get("patch").and_then(Value::as_bool) == Some(true);
        trim_patch(&mut answer, with_patch);
    }
    Ok(shown(&answer))
}

/// Drops the patches from a `ThreadChanges`, or cuts the whole one at
/// [`PATCH_LIMIT`].
fn trim_patch(answer: &mut Value, keep: bool) {
    if let Some(repos) = answer.get_mut("repos").and_then(Value::as_array_mut) {
        for repo in repos {
            if let Some(diff) = repo.get_mut("diff").and_then(Value::as_object_mut) {
                diff.remove("patch");
            }
        }
    }
    let Some(obj) = answer.as_object_mut() else {
        return;
    };
    if !keep {
        obj.remove("patch");
        return;
    }
    if let Some(Value::String(patch)) = obj.get_mut("patch")
        && patch.len() > PATCH_LIMIT
    {
        let mut cut = PATCH_LIMIT;
        while !patch.is_char_boundary(cut) {
            cut -= 1;
        }
        let left = patch.len() - cut;
        patch.truncate(cut);
        patch.push_str(&format!("\n… {left} more bytes not shown."));
    }
}

/// Projects with their channels, agents, live runs and pending
/// approvals, as crewd lists them.
async fn overview(home: &Path) -> Result<String, String> {
    let projects = ask(home, Request::ListProjects).await?;
    let mut with_channels = Vec::new();
    for project in projects.as_array().cloned().unwrap_or_default() {
        let channels = match project.get("id").cloned() {
            Some(id) => {
                match serde_json::from_value(json!({"type": "list_channels", "project": id})) {
                    Ok(req) => ask(home, req).await.unwrap_or(Value::Null),
                    Err(_) => Value::Null,
                }
            }
            None => Value::Null,
        };
        let mut project = project;
        if let Some(obj) = project.as_object_mut() {
            obj.insert("channels".into(), channels);
        }
        with_channels.push(project);
    }
    let agents = ask(
        home,
        Request::ListAgents {
            include_deleted: false,
        },
    )
    .await?;
    let runs = ask(home, Request::ListRuns { status: None }).await?;
    let live: Vec<Value> = runs
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|r| matches!(r["status"].as_str(), Some("queued" | "working")))
        .collect();
    let approvals = ask(home, Request::ListApprovals { thread: None }).await?;
    Ok(shown(&json!({
        "projects": with_channels,
        "agents": agents,
        "live_runs": live,
        "approvals": approvals,
    })))
}

/// A thread's messages. crewd writes a thread's history right after it
/// answers `Subscribe` and before it answers anything else, so what
/// arrives ahead of the next answer is the history.
async fn read_thread(home: &Path, args: &Value) -> Result<String, String> {
    let thread = match args.get("thread") {
        Some(v) if !v.is_null() => serde_json::from_value(v.clone())
            .map_err(|e| format!("I can't read that thread id: {e}"))?,
        _ => return Err("read_thread needs thread.".into()),
    };
    let last = args.get("last").and_then(Value::as_u64);
    let mut stream = connect(home).await?;
    exchange(&mut stream, 3, Request::Subscribe { thread })
        .await
        .unwrap_or_else(|| Err(UNREACHABLE.into()))?;
    let marker = ClientMsg::Request {
        id: 4,
        req: Request::ListRuns { status: None },
    };
    write_frame(&mut stream, &marker)
        .await
        .map_err(|_| UNREACHABLE.to_string())?;
    let mut messages = Vec::new();
    loop {
        match read_frame::<_, ServerMsg>(&mut stream).await {
            Ok(Some(ServerMsg::Response { id: 4, .. })) => break,
            Ok(Some(ServerMsg::Message { message, .. })) => messages.push(message),
            Ok(Some(_)) => {}
            Ok(None) | Err(_) => return Err(UNREACHABLE.into()),
        }
    }
    messages.sort_by_key(|m| m.created_at);
    if let Some(last) = last {
        let from = messages.len().saturating_sub(last as usize);
        messages.drain(..from);
    }
    if messages.is_empty() {
        return Ok("No messages yet.".into());
    }
    let lines: Vec<Value> = messages
        .into_iter()
        .map(|m| {
            let author = match m.author {
                Author::You => "You".to_string(),
                Author::System => "System".to_string(),
                Author::Agent(agent) => format!("agent {agent}"),
            };
            json!({"author": author, "at": m.created_at, "body": m.body, "run": m.run})
        })
        .collect();
    Ok(shown(&Value::Array(lines)))
}

#[cfg(test)]
mod tests {
    use crew_core::ids::ThreadId;
    use crew_proto::Request;
    use serde_json::json;

    use super::{risk, shown, trim_patch, word};

    #[test]
    fn the_word_is_for_one_request_in_one_server() {
        let (a, b) = (ThreadId::new(), ThreadId::new());
        let discard = |thread| Request::Discard {
            thread,
            repos: None,
            delete_branch: false,
        };
        assert_eq!(word(1, &discard(a)), word(1, &discard(a)));
        assert_ne!(word(1, &discard(a)), word(1, &discard(b)));
        assert_ne!(word(1, &discard(a)), word(2, &discard(a)));
        assert!(risk(&discard(a)).is_some());
        assert!(risk(&Request::ListProjects).is_none());
        let gentle = Request::CleanUp {
            thread: a,
            force: false,
        };
        assert!(risk(&gentle).is_none(), "it removes nothing that is work");
    }

    #[test]
    fn a_patch_is_left_out_or_cut() {
        let changes = || {
            json!({
                "files": [{"path": "a"}],
                "patch": "é".repeat(15_000),
                "repos": [{"repo": "", "diff": {"files": [], "patch": "x"}}],
            })
        };
        let mut without = changes();
        trim_patch(&mut without, false);
        assert!(without.get("patch").is_none());
        assert!(without["repos"][0]["diff"].get("patch").is_none());
        assert_eq!(without["files"][0]["path"], "a");

        let mut with = changes();
        trim_patch(&mut with, true);
        let patch = with["patch"].as_str().unwrap();
        assert!(patch.len() < 20_100, "{}", patch.len());
        assert!(patch.ends_with("more bytes not shown."));
        assert_eq!(shown(&json!(null)), "Done.");
        assert_eq!(shown(&json!("m-1")), "m-1");
    }
}
