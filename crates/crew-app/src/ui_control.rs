//! Socket through which Crew's window is seen and driven from outside (by crew-mcp). Listens only
//! while "AI control" is on, at `app-ui.sock` in Crew's home; a JSON command per line in, `{"ok": …}` or
//! `{"error": "…"}` out.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc as std_mpsc;

use futures::StreamExt as _;
use futures::channel::mpsc;
use gpui_kit::base::test_support::ElementSnapshot;
use gpui_kit::test::{TestEventExt as _, TestQueryExt as _, TestWindowExt as _};
use gpui_kit::*;
use serde_json::{Value, json};

use crate::ui::Windows;

pub const SOCKET: &str = "app-ui.sock";

type Ask = (Value, std_mpsc::Sender<Value>);

pub fn socket_path(crew_home: &Path) -> PathBuf {
    std::env::var_os("CREW_UI_SOCK")
        .filter(|v| !v.is_empty())
        .map_or_else(|| crew_home.join(SOCKET), PathBuf::from)
}

pub struct UiControl {
    path: PathBuf,
    _serving: Task<()>,
}

impl Drop for UiControl {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
        // Wakes the accept loop, which then sees its socket is gone.
        let _ = UnixStream::connect(&self.path);
    }
}

/// Commands are handled on the UI thread.
pub(crate) fn start(path: PathBuf, windows: Windows, cx: &mut App) -> std::io::Result<UiControl> {
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path)?;
    // Only you: whoever reaches it can use the app as you.
    std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
    let (tx, mut rx) = mpsc::unbounded::<Ask>();
    let serving = cx.spawn(async move |cx| {
        while let Some((cmd, reply)) = rx.next().await {
            // The helpers this uses were made for tests and panic on
            // what they don't expect. That must not take the app down.
            let answer = cx.update(|cx| {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    handle(&cmd, &windows, cx)
                }))
                .unwrap_or_else(|_| Err("That didn't work on what is on screen.".into()))
            });
            let _ = reply.send(match answer {
                Ok(value) => json!({"ok": value}),
                Err(error) => json!({"error": error}),
            });
        }
    });
    let bound = path.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            // Dropped: the socket is gone, or it is someone else's now.
            if !bound.exists() || tx.is_closed() {
                break;
            }
            let Ok(stream) = stream else { continue };
            let tx = tx.clone();
            std::thread::spawn(move || serve(stream, tx));
        }
    });
    Ok(UiControl {
        path,
        _serving: serving,
    })
}

fn serve(stream: UnixStream, tx: mpsc::UnboundedSender<Ask>) {
    let Ok(mut out) = stream.try_clone() else {
        return;
    };
    for line in BufReader::new(stream).lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let answer = match serde_json::from_str::<Value>(&line) {
            Ok(cmd) => {
                let (reply, wait) = std_mpsc::channel();
                if tx.unbounded_send((cmd, reply)).is_err() {
                    break;
                }
                wait.recv()
                    .unwrap_or_else(|_| json!({"error": "Crew is closing."}))
            }
            Err(e) => json!({"error": format!("Not JSON: {e}")}),
        };
        if writeln!(out, "{answer}").is_err() {
            break;
        }
    }
}

fn id_text(id: &ElementId) -> Option<String> {
    match id {
        ElementId::Name(name) => Some(name.to_string()),
        ElementId::NamedInteger(name, n) => Some(format!("{name}#{n}")),
        ElementId::Integer(n) => Some(format!("#{n}")),
        _ => None,
    }
}

fn id_of(text: &str) -> ElementId {
    match text.rsplit_once('#') {
        Some((name, n)) if !name.is_empty() => match n.parse::<u64>() {
            Ok(n) => ElementId::NamedInteger(SharedString::from(name.to_string()), n),
            Err(_) => ElementId::Name(SharedString::from(text.to_string())),
        },
        _ => ElementId::Name(SharedString::from(text.to_string())),
    }
}

fn describe(el: &ElementSnapshot) -> Option<Value> {
    let id = id_text(el.path().last()?)?;
    let b = el.bounds();
    let mut out = json!({
        "id": id,
        "x": f32::from(b.origin.x).round(),
        "y": f32::from(b.origin.y).round(),
        "w": f32::from(b.size.width).round(),
        "h": f32::from(b.size.height).round(),
    });
    let obj = out.as_object_mut()?;
    let mut put = |key: &str, value: Option<Value>| {
        if let Some(value) = value {
            obj.insert(key.into(), value);
        }
    };
    put("label", el.label().map(Value::from));
    put("description", el.description().map(Value::from));
    put("value", el.value().map(Value::from));
    put("placeholder", el.placeholder().map(Value::from));
    put("role", el.role().map(|r| Value::from(format!("{r:?}"))));
    // Its own reading panics for an element whose focus wasn't
    // tracked; how it prints says the same without that.
    let focused = format!("{el:?}").contains("focused: Some(true)");
    put("focused", focused.then_some(Value::from(true)));
    put("disabled", el.disabled().filter(|d| *d).map(Value::from));
    put("checked", el.checked().map(Value::from));
    put("selected", el.selected().filter(|s| *s).map(Value::from));
    Some(out)
}

fn target(window: &Window, cmd: &Value) -> Result<ElementSnapshot, String> {
    let (what, mut found) = match (cmd["id"].as_str(), cmd["label"].as_str()) {
        (Some(id), _) => (format!("id {id}"), window.find_all(id_of(id))),
        (None, Some(label)) => (format!("label {label:?}"), window.find_all_by_label(label)),
        (None, None) => return Err("Name an element by id or by label.".into()),
    };
    found.retain(ElementSnapshot::visible);
    match found.len() {
        0 => Err(format!("Nothing on screen has {what}.")),
        1 => Ok(found.remove(0)),
        n => Err(format!(
            "{n} elements on screen have {what}. Use an id that only one has."
        )),
    }
}

fn shot_path() -> PathBuf {
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    std::env::temp_dir().join(format!("crew-window-{ms}.png"))
}

fn centre(el: &ElementSnapshot) -> Point<Pixels> {
    el.bounds().center()
}

struct Restore;

impl Drop for Restore {
    fn drop(&mut self) {
        crate::ui::review_drafts::DRIVEN.with(|d| d.set(false));
    }
}

/// The window in front, or while another app is, the one that was.
fn front(windows: &Windows, cx: &App) -> Option<AnyWindowHandle> {
    let open = windows.named();
    let in_order = cx.window_stack().unwrap_or_default().into_iter();
    in_order
        .chain(cx.active_window())
        .find(|w| open.iter().any(|(_, o)| o == w))
        .or_else(|| open.first().map(|(_, w)| *w))
}

fn picked(name: Option<&str>, windows: &Windows, cx: &App) -> Result<AnyWindowHandle, String> {
    let Some(name) = name else {
        return front(windows, cx).ok_or("Crew has no window open.".into());
    };
    let open = windows.named().into_iter();
    open.filter(|(n, _)| n == name)
        .map(|(_, w)| w)
        .next()
        .ok_or(format!("No window {name} is open."))
}

fn listed(windows: &Windows, cx: &mut App) -> Value {
    let front = front(windows, cx);
    let rows = windows.named().into_iter().filter_map(|(name, handle)| {
        let title = handle
            .update(cx, |_, window, _| window.window_title())
            .ok()?;
        Some(json!({"window": name, "title": title, "front": Some(handle) == front}))
    });
    rows.collect()
}

pub(crate) fn handle(cmd: &Value, windows: &Windows, cx: &mut App) -> Result<Value, String> {
    if cmd["do"] == "windows" {
        return Ok(listed(windows, cx));
    }
    let window = picked(cmd["window"].as_str(), windows, cx)?;
    // As the person sees it, to find what wasn't drawn again when it should have been.
    let as_is = cmd["as_is"].as_bool() == Some(true);
    if !as_is {
        windows.catch_up(window, cx);
    }
    let cmd = cmd.clone();
    cx.update_window(window, |_, window, cx| {
        if !as_is {
            window.render_frame(cx);
        }
        // What follows is AI control's, not a person's.
        crate::ui::review_drafts::DRIVEN.with(|d| d.set(true));
        let _person_again = Restore;
        let done = match cmd["do"].as_str().unwrap_or("") {
            "snapshot" => {
                let contains = cmd["contains"].as_str().map(str::to_lowercase);
                let all = cmd["hidden"].as_bool() == Some(true);
                let elements: Vec<Value> = window
                    .elements()
                    .iter()
                    .filter(|el| all || el.visible())
                    .filter_map(describe)
                    .filter(|el| {
                        contains
                            .as_ref()
                            .is_none_or(|needle| el.to_string().to_lowercase().contains(needle))
                    })
                    .collect();
                let size = window.viewport_size();
                Ok(json!({
                    "window": {"w": f32::from(size.width), "h": f32::from(size.height)},
                    "elements": elements,
                }))
            }
            "click" => target(window, &cmd).map(|el| {
                let at = centre(&el);
                window.pointer_move(at, None, cx);
                window.pointer_down(at, MouseButton::Left, cx);
                window.pointer_up(at, MouseButton::Left, cx);
                Value::Null
            }),
            "hover" => target(window, &cmd).map(|el| {
                window.pointer_move(centre(&el), None, cx);
                Value::Null
            }),
            "scroll" => target(window, &cmd).and_then(|el| {
                let dy = cmd["dy"].as_f64().ok_or("scroll needs dy.")? as f32;
                let id = el
                    .path()
                    .last()
                    .cloned()
                    .ok_or("Only an element with an id scrolls.")?;
                window.scroll(id, ScrollDelta::Pixels(point(px(0.), px(dy))), cx);
                Ok(Value::Null)
            }),
            "press" => match cmd["keys"].as_str() {
                Some(keys) => {
                    for key in keys.split_whitespace() {
                        window.press(key, cx);
                    }
                    Ok(Value::Null)
                }
                None => Err("press needs keys, like \"cmd-k\" or \"escape\".".into()),
            },
            "type" => match cmd["text"].as_str() {
                Some(text) => {
                    window.input(text, cx);
                    Ok(Value::Null)
                }
                None => Err("type needs text.".into()),
            },
            "screenshot" => window
                .render_to_image()
                .map_err(|e| e.to_string())
                .and_then(|image| {
                    let path = match cmd["path"].as_str() {
                        Some(path) => PathBuf::from(path),
                        None => shot_path(),
                    };
                    image.save(&path).map_err(|e| e.to_string())?;
                    Ok(json!({
                        "path": path,
                        "w": image.width(),
                        "h": image.height(),
                    }))
                }),
            other => Err(format!(
                "No command {other:?}. There are windows, snapshot, click, hover, scroll, press, type and screenshot."
            )),
        };
        // What the command changed is drawn before the next one looks.
        if !as_is {
            window.render_frame(cx);
        }
        done
    })
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use gpui_kit::{ElementId, SharedString};

    use super::{id_of, id_text};

    #[test]
    fn an_id_reads_back_as_it_was_written() {
        let named = ElementId::Name(SharedString::from("title-settings"));
        assert_eq!(id_text(&named).as_deref(), Some("title-settings"));
        assert_eq!(id_of("title-settings"), named);
        let numbered = ElementId::NamedInteger(SharedString::from("palette-row"), 3);
        assert_eq!(id_text(&numbered).as_deref(), Some("palette-row#3"));
        assert_eq!(id_of("palette-row#3"), numbered);
        // A name that only looks numbered stays a name.
        let odd = ElementId::Name(SharedString::from("issue-#x"));
        assert_eq!(id_of("issue-#x"), odd);
    }
}
