use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use clap::Parser;
use crew_core::ids::RunId;
use crew_proto::{
    ClientMsg, PROTO_VERSION, PermissionAnswer, Request, ServerMsg, read_frame, write_frame,
};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::mpsc;
use tokio::task::AbortHandle;
use uuid::Uuid;

mod control;

/// How long reaching crewd and getting past `Hello` may take.
pub(crate) const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const DEFAULT_PROTOCOL: &str = "2025-06-18";
pub(crate) const UNREACHABLE: &str = "Crew isn't reachable right now.";
/// Tools of this server, which `approve` lets through without asking.
const OWN_TOOLS: &str = "mcp__crew_run__";
const REVIEW_TOOLS: [&str; 9] = [
    "pr_files",
    "pr_threads",
    "draft_comment",
    "draft_reply",
    "drafts",
    "edit_draft",
    "drop_draft",
    "set_review",
    "send_review",
];

const DEFAULT_TOOLS: [&str; 2] = ["handoff", "approve"];

/// Served with the `checks` scope.
const CHECK_TOOLS: [&str; 3] = ["run_tests", "run_build", "run_check"];

/// Control tools that only read. `ui_*` ones are `window`; the rest are `work`.
const READ_TOOLS: [&str; 7] = [
    "overview",
    "threads",
    "read_thread",
    "changes",
    "pr",
    "pr_threads",
    "search",
];

fn control_group(tool: &str) -> &'static str {
    if tool.starts_with("ui_") {
        "window"
    } else if READ_TOOLS.contains(&tool) {
        "read"
    } else {
        "work"
    }
}

const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;
const PARSE_ERROR: i64 = -32700;

#[derive(Parser)]
#[command(about = "MCP server that connects a Claude run to crewd")]
struct Args {
    /// The run this server belongs to.
    #[arg(long, required_unless_present = "control", conflicts_with = "control")]
    run: Option<Uuid>,
    /// Serve the tools that control Crew, for an AI tool outside a run.
    /// crewd refuses them unless that is turned on in Crew's settings.
    #[arg(long)]
    control: bool,
    /// Serve only these tools, comma separated. `handoff` and `approve`
    /// by default, neither with `question`. With `--control`, the groups `read`, `work` and
    /// `window`, all of them by default.
    #[arg(long, value_delimiter = ',', value_parser = ["handoff", "approve", "ask_project", "question", "report", "review", "approve_draft", "checks", "no_view_image", "read", "work", "window"])]
    tools: Vec<String>,
}

#[derive(Clone)]
struct Ctx {
    home: PathBuf,
    run: RunId,
    /// Serve the control tools; then this makes its confirming words
    /// its own.
    control: Option<u64>,
    tools: Vec<String>,
}

impl Ctx {
    fn serves(&self, tool: &str) -> bool {
        if self.control.is_some() {
            let group = control_group(tool);
            return self.tools.is_empty() || self.tools.iter().any(|t| t == group);
        }
        if tool == "view_image" {
            return !self.tools.iter().any(|t| t == "no_view_image");
        }
        if tool == "attach_image" {
            return true;
        }
        if CHECK_TOOLS.contains(&tool) {
            return self.tools.iter().any(|t| t == "checks");
        }
        // `review` names the draft tools as a group.
        if REVIEW_TOOLS.contains(&tool) {
            return self.tools.iter().any(|t| t == "review");
        }
        if self.tools.is_empty() {
            DEFAULT_TOOLS.contains(&tool)
        } else {
            self.tools.iter().any(|t| t == tool)
        }
    }
}

fn non_empty(v: Option<OsString>) -> Option<OsString> {
    v.filter(|v| !v.is_empty())
}

fn crew_home() -> Option<PathBuf> {
    non_empty(std::env::var_os("CREW_HOME"))
        .map(PathBuf::from)
        .or_else(|| non_empty(std::env::var_os("HOME")).map(|h| PathBuf::from(h).join(".crew")))
}

fn main() -> ExitCode {
    let args = Args::parse();
    let Some(home) = crew_home() else {
        eprintln!("crew-mcp: Set CREW_HOME or HOME.");
        return ExitCode::FAILURE;
    };
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("crew-mcp: {e}");
            return ExitCode::FAILURE;
        }
    };
    match rt.block_on(serve(Ctx {
        home,
        run: RunId(args.run.unwrap_or_default()),
        control: args.control.then(|| Uuid::new_v4().as_u64_pair().0),
        tools: args.tools,
    })) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("crew-mcp: {e}");
            ExitCode::FAILURE
        }
    }
}

type Calls = Arc<Mutex<HashMap<String, AbortHandle>>>;

/// Tool calls run in their own tasks, since `approve` can wait a long time for a person;
/// a call Claude cancels is dropped with its connection to crewd.
async fn serve(ctx: Ctx) -> std::io::Result<()> {
    let calls: Calls = Arc::default();
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Value>();
    let writer = tokio::spawn(async move {
        let mut stdout = tokio::io::stdout();
        while let Some(msg) = out_rx.recv().await {
            let mut line = msg.to_string();
            line.push('\n');
            if stdout.write_all(line.as_bytes()).await.is_err() || stdout.flush().await.is_err() {
                break;
            }
        }
    });

    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let msg: Value = match serde_json::from_str(&line) {
            Ok(msg) => msg,
            Err(e) => {
                let _ = out_tx.send(error(Value::Null, PARSE_ERROR, &e.to_string()));
                continue;
            }
        };
        let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
        let params = msg.get("params").cloned().unwrap_or(Value::Null);
        let Some(id) = msg.get("id").cloned() else {
            if method == "notifications/cancelled"
                && let Some(request) = params.get("requestId")
            {
                let call = lock(&calls).remove(&request.to_string());
                if let Some(call) = call {
                    call.abort();
                }
            }
            continue;
        };
        match method {
            "initialize" => {
                let version = params
                    .get("protocolVersion")
                    .and_then(Value::as_str)
                    .unwrap_or(DEFAULT_PROTOCOL);
                let _ = out_tx.send(result(
                    id,
                    json!({
                        "protocolVersion": version,
                        "capabilities": {"tools": {}},
                        "serverInfo": {"name": "crew", "version": env!("CARGO_PKG_VERSION")},
                    }),
                ));
            }
            "ping" => {
                let _ = out_tx.send(result(id, json!({})));
            }
            "tools/list" => {
                let _ = out_tx.send(result(id, json!({ "tools": tools(&ctx) })));
            }
            "tools/call" => {
                let ctx = ctx.clone();
                let out_tx = out_tx.clone();
                let key = id.to_string();
                // Held until the call is listed, so it can't finish first.
                let mut running = lock(&calls);
                let task_calls = calls.clone();
                let task_key = key.clone();
                let task = tokio::spawn(async move {
                    let reply = call_tool(&ctx, id, &params).await;
                    // Removed before replying: a cancel after this is too late.
                    lock(&task_calls).remove(&task_key);
                    let _ = out_tx.send(reply);
                });
                running.insert(key, task.abort_handle());
            }
            other => {
                let _ = out_tx.send(error(id, METHOD_NOT_FOUND, &format!("No method {other}.")));
            }
        }
    }
    // stdin closed: Claude is gone, so pending calls don't matter.
    writer.abort();
    Ok(())
}

fn lock(calls: &Calls) -> std::sync::MutexGuard<'_, HashMap<String, AbortHandle>> {
    calls
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn result(id: Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

fn error(id: Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

fn text(id: Value, text: &str, is_error: bool) -> Value {
    result(
        id,
        json!({"content": [{"type": "text", "text": text}], "isError": is_error}),
    )
}

fn tools(ctx: &Ctx) -> Value {
    let all = if ctx.control.is_some() {
        control::tools()
    } else {
        run_tools()
    };
    let served = all
        .as_array()
        .expect("a list")
        .iter()
        .filter(|t| t["name"].as_str().is_some_and(|name| ctx.serves(name)))
        .cloned()
        .collect();
    Value::Array(served)
}

fn run_tools() -> Value {
    json!([
        {
            "name": "handoff",
            "description": "Hand work to another agent in this thread. Name the agent and give it a short brief of what to do.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "agent": {"type": "string", "description": "Name of the agent to hand off to."},
                    "brief": {"type": "string", "description": "What the agent should do."},
                },
                "required": ["agent", "brief"],
            },
        },
        {
            "name": "ask_project",
            "description": "Ask an agent in another of the user's projects. End your turn after it: the answer starts your next one.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "project": {"type": "string", "description": "Its name or folder."},
                    "text": {"type": "string", "description": "All it needs to know; it can't see this thread."},
                    "changes_files": {"type": "boolean", "description": "True for work, not a question."},
                    "agent": {"type": "string", "description": "Only if the user named one."},
                },
                "required": ["project", "text"],
            },
        },
        {
            "name": "approve",
            "description": "Asks the people in Crew whether a tool may run. Used by Claude Code as the permission prompt tool.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "tool_name": {"type": "string"},
                    "input": {"type": "object"},
                    "tool_use_id": {"type": "string"},
                },
                "required": ["tool_name", "input"],
            },
        },
        {
            "name": "pr_files",
            "description": "The files the pull request you review changes, with lines added and removed.",
            "inputSchema": {"type": "object", "properties": {}},
        },
        {
            "name": "pr_threads",
            "description": "The comment threads already on the pull request's lines on GitHub, with their ids.",
            "inputSchema": {"type": "object", "properties": {}},
        },
        {
            "name": "draft_comment",
            "description": "Drafts a comment on a line of the pull request's diff. It waits in Crew until it is approved; nothing reaches GitHub now.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "The file, relative to the repo."},
                    "line": {"type": "integer", "description": "The line number, in the new code unless side is LEFT."},
                    "side": {"type": "string", "enum": ["RIGHT", "LEFT"], "description": "LEFT for a removed line. RIGHT by default."},
                    "body": {"type": "string", "description": "The comment, in Markdown."},
                },
                "required": ["path", "line", "body"],
            },
        },
        {
            "name": "draft_reply",
            "description": "Drafts a reply to a comment thread on GitHub, by its id from pr_threads. It waits in Crew until it is approved.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "thread_id": {"type": "string"},
                    "body": {"type": "string"},
                },
                "required": ["thread_id", "body"],
            },
        },
        {
            "name": "drafts",
            "description": "The review's drafts so far, with their ids, lines and whether they are approved.",
            "inputSchema": {"type": "object", "properties": {}},
        },
        {
            "name": "edit_draft",
            "description": "Changes a draft's text. An approved draft waits for approval again.",
            "inputSchema": {
                "type": "object",
                "properties": {"id": {"type": "string"}, "body": {"type": "string"}},
                "required": ["id", "body"],
            },
        },
        {
            "name": "drop_draft",
            "description": "Drops a draft.",
            "inputSchema": {
                "type": "object",
                "properties": {"id": {"type": "string"}},
                "required": ["id"],
            },
        },
        {
            "name": "set_review",
            "description": "Sets what the review says of the pull request as a whole: the verdict and a summary. It is approved before it goes.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "verdict": {"type": "string", "enum": ["comment", "approve", "request_changes"]},
                    "summary": {"type": "string"},
                },
                "required": ["verdict"],
            },
        },
        {
            "name": "send_review",
            "description": "Sends what was approved as one review on GitHub. Drafts not approved stay in Crew.",
            "inputSchema": {"type": "object", "properties": {}},
        },
        {
            "name": "approve_draft",
            "description": "Approves a draft to be sent. Only served when AI may approve.",
            "inputSchema": {
                "type": "object",
                "properties": {"id": {"type": "string"}},
                "required": ["id"],
            },
        },
        {
            "name": "report",
            "description": "Tell Crew whether this run found something worth telling the user about. Call it once, at the end.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "found": {"type": "boolean", "description": "Whether there is something new to tell the user."},
                    "summary": {"type": "string", "description": "What was found, in one line."},
                },
                "required": ["found"],
            },
        },
        {
            "name": "run_tests",
            "description": "Run the project's tests through Crew and get a short summary back: counts, each failing test with its first lines, and the full log's path. Use it instead of running tests in the shell.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "filter": {"type": "string", "description": "A test name or file pattern, passed to the test runner as one argument."},
                    "package": {"type": "string", "description": "A workspace package folder, such as apps/web. Leave it out for the whole project."},
                },
            },
        },
        {
            "name": "run_build",
            "description": "Build the project through Crew and get its errors in full and its warnings counted, with the full log's path.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "package": {"type": "string", "description": "A workspace package folder, such as apps/web. Leave it out for the whole project."},
                },
            },
        },
        {
            "name": "run_check",
            "description": "Run another of the project's checks through Crew, such as lint or typecheck, and get a short summary back.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "name": {"type": "string", "description": "The check's name, such as lint or typecheck."},
                    "package": {"type": "string", "description": "A workspace package folder, such as apps/web. Leave it out for the whole project."},
                },
                "required": ["name"],
            },
        },
        {
            "name": "view_image",
            "description": "Look at a PNG or JPEG picture, such as a screenshot, at a smaller size that stays readable. Crop to an area to see it closer.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "Absolute path of the picture."},
                    "crop": {
                        "type": "object",
                        "description": "An area to show, in pixels of the original picture.",
                        "properties": {
                            "x": {"type": "integer"},
                            "y": {"type": "integer"},
                            "w": {"type": "integer"},
                            "h": {"type": "integer"},
                        },
                        "required": ["x", "y", "w", "h"],
                    },
                },
                "required": ["path"],
            },
        },
        {
            "name": "attach_image",
            "description": "Attach a PNG or JPEG picture, such as a screenshot of what you changed, to your reply in Crew. The user sees it under your reply.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "Absolute path of the picture."},
                    "caption": {"type": "string", "description": "What it shows, in a few words."},
                },
                "required": ["path", "caption"],
            },
        },
    ])
}

async fn call_tool(ctx: &Ctx, id: Value, params: &Value) -> Value {
    let args = &params["arguments"];
    if let Some(salt) = ctx.control {
        let Some(name) = params.get("name").and_then(Value::as_str) else {
            return error(id, INVALID_PARAMS, "tools/call needs a name.");
        };
        if !ctx.serves(name) {
            return error(id, INVALID_PARAMS, &format!("No tool {name}."));
        }
        let said = control::call(&ctx.home, salt, name, args).await;
        let mut content = vec![json!({"type": "text", "text": said.text})];
        if let Some(picture) = said.picture {
            content.push(json!({"type": "image", "data": picture, "mimeType": "image/png"}));
        }
        return result(id, json!({"content": content, "isError": said.is_error}));
    }
    let str_arg = |name: &str| args.get(name).and_then(Value::as_str).map(String::from);
    match params.get("name").and_then(Value::as_str) {
        Some(name) if !ctx.serves(name) => error(id, INVALID_PARAMS, &format!("No tool {name}.")),
        Some("handoff") => {
            let (Some(agent), Some(brief)) = (str_arg("agent"), str_arg("brief")) else {
                return text(id, "handoff needs an agent and a brief.", true);
            };
            let req = Request::Handoff {
                run: ctx.run,
                agent,
                brief,
            };
            match ask(&ctx.home, req).await {
                Ok(Value::String(s)) => text(id, &s, false),
                Ok(other) => text(id, &other.to_string(), false),
                Err(e) => text(id, &e, true),
            }
        }
        Some("ask_project") => {
            let (Some(project), Some(body)) = (str_arg("project"), str_arg("text")) else {
                return text(id, "ask_project needs a project and a text.", true);
            };
            let req = Request::AskProject {
                run: ctx.run,
                project,
                text: body,
                changes_files: args["changes_files"].as_bool().unwrap_or(false),
                agent: str_arg("agent"),
            };
            match ask(&ctx.home, req).await {
                Ok(Value::String(s)) => text(id, &s, false),
                Ok(other) => text(id, &other.to_string(), false),
                Err(e) => text(id, &e, true),
            }
        }
        Some("attach_image") => {
            let (Some(path), Some(caption)) = (str_arg("path"), str_arg("caption")) else {
                return text(id, "attach_image needs a path and a caption.", true);
            };
            let req = Request::AttachImage {
                run: ctx.run,
                path,
                caption,
            };
            match ask(&ctx.home, req).await {
                Ok(_) => text(id, "Attached.", false),
                Err(e) => text(id, &e, true),
            }
        }
        Some(tool @ ("run_tests" | "run_build" | "run_check")) => {
            let req = Request::RunCheck {
                run: ctx.run,
                tool: tool.to_string(),
                name: str_arg("name"),
                filter: str_arg("filter"),
                package: str_arg("package"),
            };
            match ask(&ctx.home, req).await {
                Ok(Value::String(s)) => text(id, &s, false),
                Ok(other) => text(id, &other.to_string(), false),
                Err(e) => text(id, &e, true),
            }
        }
        Some("view_image") => {
            let Some(path) = str_arg("path") else {
                return text(id, "view_image needs a path.", true);
            };
            let crop = match args.get("crop") {
                None | Some(Value::Null) => None,
                Some(c) => match serde_json::from_value::<crew_proto::ImageCrop>(c.clone()) {
                    Ok(c) => Some(c),
                    Err(_) => return text(id, "crop needs x, y, w and h in pixels.", true),
                },
            };
            let req = Request::ViewImage {
                run: ctx.run,
                path,
                crop,
            };
            match ask(&ctx.home, req).await {
                Ok(v) => match serde_json::from_value::<crew_proto::ViewedImage>(v) {
                    Ok(img) => {
                        let note = format!(
                            "Showing {}×{} of {}×{}.",
                            img.width, img.height, img.original_width, img.original_height
                        );
                        result(
                            id,
                            json!({"content": [
                                {"type": "text", "text": note},
                                {"type": "image", "data": img.data, "mimeType": img.mime},
                            ], "isError": false}),
                        )
                    }
                    Err(e) => text(id, &e.to_string(), true),
                },
                Err(e) => text(id, &e, true),
            }
        }
        Some("report") => {
            let Some(found) = args.get("found").and_then(Value::as_bool) else {
                return text(id, "report needs found, true or false.", true);
            };
            let req = Request::Report {
                run: ctx.run,
                found,
                summary: str_arg("summary"),
            };
            match ask(&ctx.home, req).await {
                Ok(_) => text(id, "Reported.", false),
                Err(e) => text(id, &e, true),
            }
        }
        Some(tool) if REVIEW_TOOLS.contains(&tool) || tool == "approve_draft" => {
            let req = Request::ReviewTool {
                run: ctx.run,
                tool: tool.to_string(),
                args: args.clone(),
            };
            match ask(&ctx.home, req).await {
                Ok(Value::String(s)) => text(id, &s, false),
                Ok(other) => text(id, &other.to_string(), false),
                Err(e) => text(id, &e, true),
            }
        }
        Some("approve") => {
            // Always a decision, never a tool error, so Claude gets a clean
            // answer even when Crew can't give one.
            let decision = approve(ctx, args).await;
            text(id, &decision.to_string(), false)
        }
        Some(other) => error(id, INVALID_PARAMS, &format!("No tool {other}.")),
        None => error(id, INVALID_PARAMS, "tools/call needs a name."),
    }
}

fn deny(message: &str) -> Value {
    json!({"behavior": "deny", "message": message})
}

async fn approve(ctx: &Ctx, args: &Value) -> Value {
    let Some(tool) = args.get("tool_name").and_then(Value::as_str) else {
        return deny("approve needs a tool_name.");
    };
    let input = args.get("input").cloned().unwrap_or_else(|| json!({}));
    if tool.starts_with(OWN_TOOLS) {
        return json!({"behavior": "allow", "updatedInput": input});
    }
    let req = Request::PermissionAsk {
        run: ctx.run,
        tool: tool.to_string(),
        input: input.clone(),
        tool_use_id: args
            .get("tool_use_id")
            .and_then(Value::as_str)
            .map(String::from),
    };
    let answer = match ask(&ctx.home, req).await {
        Ok(v) => v,
        Err(e) => return deny(&e),
    };
    match serde_json::from_value::<PermissionAnswer>(answer) {
        Ok(PermissionAnswer { allow: true, .. }) => {
            json!({"behavior": "allow", "updatedInput": input})
        }
        Ok(PermissionAnswer {
            allow: false,
            message,
        }) => deny(message.as_deref().unwrap_or("Denied in Crew.")),
        Err(_) => deny("Crew sent an answer I can't read."),
    }
}

/// Only reaching crewd has a time limit.
async fn ask(home: &Path, req: Request) -> Result<Value, String> {
    let connect = async {
        let mut stream = UnixStream::connect(home.join("crewd.sock")).await.ok()?;
        let hello = Request::Hello {
            version: PROTO_VERSION,
        };
        match exchange(&mut stream, 1, hello).await? {
            Ok(_) => Some(Ok(stream)),
            // A version mismatch: crewd says what to do about it.
            Err(e) => Some(Err(e)),
        }
    };
    let mut stream = match tokio::time::timeout(CONNECT_TIMEOUT, connect).await {
        Ok(Some(Ok(stream))) => stream,
        Ok(Some(Err(e))) => return Err(e),
        Ok(None) | Err(_) => return Err(UNREACHABLE.into()),
    };
    exchange(&mut stream, 2, req)
        .await
        .unwrap_or_else(|| Err(UNREACHABLE.into()))
}

/// Writes a request and reads until its response. `None` if the connection
/// fails.
pub(crate) async fn exchange(
    stream: &mut UnixStream,
    id: u64,
    req: Request,
) -> Option<Result<Value, String>> {
    write_frame(stream, &ClientMsg::Request { id, req })
        .await
        .ok()?;
    loop {
        match read_frame::<_, ServerMsg>(stream).await.ok()?? {
            ServerMsg::Response { id: got, result } if got == id => return Some(result),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn control(tools: &[&str]) -> Ctx {
        Ctx {
            home: PathBuf::new(),
            run: RunId(Uuid::nil()),
            control: Some(1),
            tools: tools.iter().map(|t| t.to_string()).collect(),
        }
    }

    fn names(ctx: &Ctx) -> Vec<String> {
        tools(ctx)
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn control_tools_filter_by_group() {
        let all = names(&control(&[]));
        assert!(all.contains(&"ui_click".into()) && all.contains(&"post".into()));
        let some = names(&control(&["read", "work"]));
        assert!(some.contains(&"overview".into()) && some.contains(&"post".into()));
        assert!(!some.iter().any(|t| t.starts_with("ui_")));
        let read = names(&control(&["read"]));
        assert!(read.contains(&"read_thread".into()));
        assert!(!read.contains(&"post".into()) && !read.contains(&"request".into()));
        assert!(control(&["window"]).serves("ui_snapshot"));
        assert!(!control(&["window"]).serves("search"));
    }
}
