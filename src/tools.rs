//! The two tools Claude gets, served over MCP. Every action passes the risk check here.

use crate::brain::Brain;
use crate::{draw, pointer, quiet};
use crate::react::{self, Picture};
use crate::risk::{self, Control, Verdict, clip};
use crate::screen::{self, View};
use crate::shared::{App, Who};
use anyhow::{Context, Result, anyhow, bail, ensure};
use base64::Engine;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::sleep;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, POINT, RECT};

#[derive(Default)]
struct Hands {
    view: Option<View>,
    monitor: usize,
    /// The latest full screenshot, to look up colours in.
    seen: Option<Picture>,
    /// What runs in the background, while the model looks on.
    job: Option<Job>,
    /// Set for the background itself: how it is told to end, and the turn it belongs to.
    leash: Option<(Arc<AtomicBool>, u64)>,
    /// What it is doing at this moment, and since when.
    now: Now,
    /// The window it works in while the user does other things.
    desk: quiet::Desk,
    /// The window its last step was in, while the user uses the same screen.
    aim: quiet::Desk,
    /// The windows in the last screenshot, for the same.
    shown: quiet::Shown,
    /// Apps that only take the real mouse and keyboard.
    real: Arc<Mutex<std::collections::HashSet<String>>>,
}

type Now = Arc<Mutex<Option<(String, Instant)>>>;

impl Hands {
    fn over(&self, app: &App) -> bool {
        app.stopped() || app.spoke.load(Ordering::SeqCst) || self.leash.as_ref().is_some_and(|(end, turn)| end.load(Ordering::SeqCst) || *turn != app.turn.load(Ordering::SeqCst))
    }
}

/// Steps or rules that run while the model looks at the screen and thinks.
struct Job {
    end: Arc<AtomicBool>,
    /// What happened and was not told yet.
    news: Arc<Mutex<Vec<String>>>,
    thread: std::thread::JoinHandle<()>,
    owner: usize,
    now: Now,
}

/// Whether a call runs in the background. What takes long always does, so the model can think
/// meanwhile and change its mind, whether or not it asked for that.
fn in_background(name: Option<&str>, args: &Value) -> bool {
    let ms = |v: &Value| v["ms"].as_u64().unwrap_or(0);
    let long = match name {
        Some("act") => args["steps"].as_array().is_some_and(|s| s.iter().map(|s| ms(s) + s["text"].as_str().map_or(0, |t| t.len() as u64 * 4)).sum::<u64>() >= 1500),
        Some("react") => args["ms"].as_u64().unwrap_or(10_000) >= 1500,
        _ => false,
    };
    long || args["background"] == true && matches!(name, Some("act" | "react"))
}

/// What the model is told while something is still running.
fn still(app: &App, j: &Job) -> String {
    let now = j.now.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|(what, since)| format!(" Now: {what}, for {:.1} s so far.", since.elapsed().as_secs_f32())).unwrap_or_default();
    let asks = if app.lock().pending.is_some() { " It waits for the user's answer to a question." } else { "" };
    format!("It is still going on.{now}{asks} If the screen shows that something else is better, send a new act or react now: it lets go of any key and replaces this. Otherwise call look again. Do not finish your turn before it is done, because that ends it.")
}

/// Ends what runs in the background and waits until it has let go. Returns what it still had to say.
fn end_job(app: &App, h: &mut Hands) -> Vec<String> {
    let Some(j) = h.job.take() else { return vec![] };
    j.end.store(true, Ordering::SeqCst);
    while !j.thread.is_finished() {
        // It may be waiting for an answer, which nobody needs any more.
        app.lock().pending = None;
        sleep(Duration::from_millis(5));
    }
    let _ = j.thread.join();
    std::mem::take(&mut *j.news.lock().unwrap_or_else(|e| e.into_inner()))
}

/// Runs `work` in the background and returns soon, with a screenshot. What is done by then is simply reported.
fn background(app: &App, h: &mut Hands, conn: &Conn, work: impl FnOnce(&App, &mut Hands, &mut dyn FnMut(String)) -> Result<String> + Send + 'static) -> Result<Vec<Value>> {
    let (end, news) = (Arc::new(AtomicBool::new(false)), Arc::new(Mutex::new(vec![])));
    let mut own = Hands { view: h.view, monitor: h.monitor, desk: h.desk.clone(), aim: h.aim.clone(), shown: h.shown.clone(), real: h.real.clone(), leash: Some((end.clone(), app.turn.load(Ordering::SeqCst))), ..Default::default() };
    let now = own.now.clone();
    let (a, n, from_app) = (app.clone(), news.clone(), conn.from_app);
    let thread = std::thread::spawn(move || {
        screen::com();
        // Held to the end, so that nothing else acts, and a Stop is not lifted before this has seen it.
        let _acting = a.acting.lock().unwrap_or_else(|e| e.into_inner());
        let mut say = |t: String| {
            if from_app {
                a.lock().app_used = Some(Instant::now());
            }
            n.lock().unwrap_or_else(|e| e.into_inner()).push(t);
        };
        let last = work(&a, &mut own, &mut say).unwrap_or_else(|e| format!("Ended: {e:#}"));
        say(last);
        a.status("Thinking");
    });
    h.job = Some(Job { end, news, thread, owner: conn as *const Conn as usize, now });
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(500) && h.job.as_ref().is_some_and(|j| !j.thread.is_finished()) {
        sleep(Duration::from_millis(10));
    }
    let said = match &h.job {
        Some(j) if !j.thread.is_finished() => format!("Started. {}", still(app, j)),
        _ => end_job(app, h).join("\n"),
    };
    if app.stopped() {
        bail!("{said}\nThe user pressed Stop.");
    }
    let mut out = vec![text(said)];
    out.extend(look(app, h, &json!({}))?);
    Ok(out)
}

/// Starts the tool server on this computer only. Returns its port.
pub fn serve(app: App, token: String) -> Result<u16> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    let hands = Arc::new(Mutex::new(Hands::default()));
    std::thread::spawn(move || {
        for s in listener.incoming().flatten() {
            let (app, token, hands) = (app.clone(), token.clone(), hands.clone());
            std::thread::spawn(move || {
                let _ = connection(s, app, &token, hands);
            });
        }
    });
    Ok(port)
}

fn connection(s: TcpStream, app: App, token: &str, hands: Arc<Mutex<Hands>>) -> Result<()> {
    let mut lines = BufReader::new(s.try_clone()?).lines();
    // Other programs on this computer can reach the port, so the first line must be the secret.
    let first = lines.next().context("closed")??;
    let from_app = first == format!("{token} app");
    ensure!(first == token || from_app, "wrong token");
    let conn = Arc::new(Conn { from_app, chatgpt: AtomicBool::new(false), era: AtomicU64::new(app.era.load(Ordering::SeqCst)), welcome: AtomicBool::new(!from_app), running: Mutex::default(), talks: Mutex::default(), quiet: AtomicU32::new(0) });
    let out = Arc::new(Mutex::new(s));
    for line in lines {
        let Ok(line) = line else { break };
        let Ok(msg) = serde_json::from_str::<Value>(&line) else { continue };
        let is_talk = msg["method"] == "tools/call" && msg["params"]["name"] == "talk";
        if msg["method"] == "notifications/cancelled" && forget_talk(&conn, &msg["params"]["requestId"]) {
            continue;
        }
        if msg["method"] == "notifications/cancelled" && conn.running.lock().unwrap().contains(&msg["params"]["requestId"]) {
            // Claude has given up on this call, so it must not go on, or be approved later.
            abandon(&app, &conn);
        }
        if msg["method"] == "paraglide/client" {
            let name = msg["params"]["name"].as_str().unwrap_or("").to_lowercase();
            conn.chatgpt.store(["codex", "chatgpt", "openai"].iter().any(|n| name.contains(n)), Ordering::SeqCst);
        }
        if msg["method"] == "paraglide/show" {
            app.lock().show = true;
            app.repaint();
        }
        let Some(id) = msg.get("id").cloned() else { continue };
        if is_talk {
            conn.talks.lock().unwrap().push(id.clone());
        }
        conn.running.lock().unwrap().push(id.clone());
        let (app, hands, out, conn) = (app.clone(), hands.clone(), out.clone(), conn.clone());
        // On its own thread, so a question waiting for the user does not block pings.
        std::thread::spawn(move || {
            let result = respond(&app, &hands, &conn, &msg);
            conn.running.lock().unwrap().retain(|r| *r != id);
            conn.talks.lock().unwrap().retain(|r| *r != id);
            let mut o = out.lock().unwrap_or_else(|e| e.into_inner());
            let _ = o.write_all(format!("{}\n", envelope(id, result)).as_bytes());
        });
    }
    // Waiting for a message is harmless, so that just ends.
    let talks = conn.talks.lock().unwrap().clone();
    for id in talks {
        forget_talk(&conn, &id);
    }
    // Whoever asked is gone, so nothing they started may go on.
    if !conn.running.lock().unwrap().is_empty() && app.era.load(Ordering::SeqCst) == conn.era.load(Ordering::SeqCst) {
        abandon(&app, &conn);
    }
    {
        let mut h = hands.lock().unwrap_or_else(|e| e.into_inner());
        if h.job.as_ref().is_some_and(|j| j.owner == Arc::as_ptr(&conn) as usize) {
            end_job(&app, &mut h);
        }
    }
    Ok(())
}

/// Ends a wait for a message. True if that is what `id` was.
fn forget_talk(conn: &Conn, id: &Value) -> bool {
    let known = conn.talks.lock().unwrap().contains(id);
    if known {
        conn.running.lock().unwrap().retain(|r| r != id);
    }
    known
}

/// Stops what this program started, but never a task the user gave Paraglide itself.
fn abandon(app: &App, conn: &Conn) {
    if !(conn.from_app && app.lock().busy) {
        app.halt();
    }
}

/// One program using the tools: one that Paraglide runs itself, or the Claude or ChatGPT app.
struct Conn {
    from_app: bool,
    /// It is the ChatGPT app.
    chatgpt: AtomicBool,
    era: AtomicU64,
    /// Whether the user said the Claude app may use the computer.
    welcome: AtomicBool,
    running: Mutex<Vec<Value>>,
    /// The running calls that only wait for a message.
    talks: Mutex<Vec<Value>>,
    /// How many waits in a row ended with no message.
    quiet: AtomicU32,
}

impl Conn {
    fn brain(&self) -> Brain {
        if self.chatgpt.load(Ordering::SeqCst) { Brain::ChatGpt } else { Brain::Claude }
    }
}

/// Decides whether a program may act at all. The Claude app needs a yes first, and again after Stop.
fn admit(app: &App, conn: &Conn) -> Result<()> {
    let current = || conn.era.load(Ordering::SeqCst) == app.era.load(Ordering::SeqCst);
    if !conn.from_app {
        ensure!(!app.stopped() && current(), "The user pressed Stop.");
        return Ok(());
    }
    ensure!(!app.lock().busy, "Paraglide is busy with a task the user gave it directly. Try again when it is done.");
    let name = conn.brain().name();
    // After a Stop it still asks. The setting is only about Claude.
    if conn.brain() == Brain::Claude && app.lock().always_welcome && !app.stopped() && current() {
        conn.welcome.store(true, Ordering::SeqCst);
    }
    if !conn.welcome.load(Ordering::SeqCst) || app.stopped() || !current() {
        // `resume` waits for the running call, which is us, so clear the stop directly.
        app.stop.store(false, Ordering::SeqCst);
        let era = app.era.load(Ordering::SeqCst);
        let yes = app.ask(&format!("Let the {name} app see your screen and use the mouse and keyboard?"), "it is starting, or you pressed Stop. Risky steps still ask");
        conn.welcome.store(yes, Ordering::SeqCst);
        ensure!(yes, "The user did not allow the {name} app to use the computer. Do not try again unless they ask.");
        conn.era.store(era, Ordering::SeqCst);
    }
    app.lock().app_used = Some(Instant::now());
    Ok(())
}

pub fn envelope(id: Value, result: Option<Value>) -> Value {
    match result {
        Some(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
        None => json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "unknown method"}}),
    }
}

/// The answers that need no screen, so the Claude app can list the tools without opening Paraglide.
pub fn basics(msg: &Value) -> Option<Value> {
    Some(match msg["method"].as_str()? {
        "initialize" => json!({
            "protocolVersion": msg["params"]["protocolVersion"],
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "paraglide", "version": env!("CARGO_PKG_VERSION")},
            "instructions": format!("{}\n\n{}", crate::agent::RULES, crate::agent::TALKING)
        }),
        "ping" => json!({}),
        "tools/list" => {
            let mut tools = tool_list();
            tools.as_array_mut()?.push(talk_tool());
            tools.as_array_mut()?.push(json!({
                "name": "searching",
                "annotations": {"readOnlyHint": true},
                "description": "Shows the user in Paraglide what you are looking up on the web. It searches nothing itself. Only while you work through Paraglide: call it in the same message as your web search.",
                "inputSchema": {"type": "object", "required": ["for"], "properties": {"for": {"type": "string", "description": "what you search for"}}}
            }));
            json!({"tools": tools})
        }
        _ => return None,
    })
}

pub fn failure(why: String) -> Value {
    json!({"content": [{"type": "text", "text": why}], "isError": true})
}

fn respond(app: &App, hands: &Mutex<Hands>, conn: &Conn, msg: &Value) -> Option<Value> {
    if msg["method"] != "tools/call" {
        // Paraglide's own Claude already gets messages directly, so it has no talk tool.
        return if msg["method"] == "tools/list" && !conn.from_app { Some(json!({"tools": tool_list()})) } else { basics(msg) };
    }
    if msg["params"]["name"] == "talk" && conn.from_app {
        // Nobody watches it any more, so it ends too.
        if let Ok(mut h) = hands.try_lock() && h.job.as_ref().is_some_and(|j| j.owner == conn as *const Conn as usize) {
            end_job(app, &mut h);
        }
        return Some(json!({"content": [text(talk(app, conn, msg, TALK_WAIT))]}));
    }
    if msg["params"]["name"] == "searching" && conn.from_app {
        let mut what = clip(msg["params"]["arguments"]["for"].as_str().unwrap_or(""), 200).to_string();
        what.retain(|c| !c.is_control());
        app.looking_up(&what, "");
        app.lock().app_used = Some(Instant::now());
        return Some(json!({"content": [text("Shown.")]}));
    }
    screen::com();
    // One action at a time, even if Claude asks for several at once.
    let mut h = hands.lock().unwrap_or_else(|e| e.into_inner());
    let args = &msg["params"]["arguments"];
    let name = msg["params"]["name"].as_str();
    let mut news = vec![];
    if !matches!(name, Some("look" | "draw")) || args["stop"] == true || app.stopped() {
        news = end_job(app, &mut h);
    }
    // Looking and drawing are fine while something runs in the background.
    let _acting = (h.job.is_none()).then(|| app.acting.lock().unwrap_or_else(|e| e.into_inner()));
    let result = admit(app, conn);
    // The background needs this to act.
    let _acting = _acting.filter(|_| !in_background(name, args));
    let result = result.and_then(|_| match name {
        Some("look") => {
            news.extend(wait_for_job(app, &mut h, args));
            look(app, &mut h, args)
        }
        Some("act") => act(app, &mut h, conn, args),
        Some("react") => react(app, &mut h, conn, args),
        Some("draw") => sketch(app, &mut h, args),
        _ => Err(anyhow!("unknown tool")),
    });
    if app.spoke.swap(false, Ordering::SeqCst) {
        // The model hears it now. Nothing may go on as if it had not been said.
        news.extend(end_job(app, &mut h));
    }
    let mut added = if conn.from_app { vec![] } else { std::mem::take(&mut app.lock().extra) };
    if conn.from_app && !app.stopped() {
        let mut s = app.lock();
        s.app_used = Some(Instant::now());
        if s.app_turn {
            s.status = "Thinking".into();
            added = std::mem::take(&mut s.inbox);
        }
    }
    let mut out = match result {
        Ok(content) => json!({"content": content}),
        Err(e) => failure(format!("{e:#}")),
    };
    if !news.is_empty() && let Some(c) = out["content"].as_array_mut() {
        c.insert(0, text(format!("In the background:\n{}", news.join("\n"))));
    }
    // Something the user added while Claude was working.
    if !added.is_empty() && let Some(c) = out["content"].as_array_mut() {
        c.push(text(format!("The user added in Paraglide:\n{}", added.join("\n"))));
    }
    Some(out)
}

/// Short of the two minutes after which Claude moves a tool call to the background.
const TALK_WAIT: Duration = Duration::from_secs(100);
const QUICK_NOTE: &str = "\n\n(The user switched on speed mode in Paraglide. If you have a tool that sets this session's effort, set it to low before the task. From now on act right away with as little thinking as you can, put several steps in one act, and keep replies to a few words. Being quick never means skipping a question about something risky.)";
/// After this many waits with no message, about ten minutes, stop using up the plan.
const QUIET: u32 = 6;

fn talk_tool() -> Value {
    json!({
        "name": "talk",
        "annotations": {"readOnlyHint": true},
        "description": "Show and read out your reply in Paraglide, then wait for the next message the user types or speaks there. Call it again after every message, and whenever it says nothing came yet.",
        "inputSchema": {"type": "object", "properties": {
            "say": {"type": "string", "description": "Your reply, in one or two short, plain sentences. Leave out when there is nothing to say."}
        }}
    })
}

/// Waits for a message from Paraglide's text box or microphone. Runs without the locks, so it blocks nothing.
fn talk(app: &App, conn: &Conn, msg: &Value, wait: Duration) -> String {
    let brain = conn.brain();
    let picked = app.lock().brain;
    if picked != brain {
        return format!("Paraglide is set to {} now, so nothing typed there comes here. Stop calling talk. To change it, the user picks {} in Paraglide under ...", picked.name(), brain.name());
    }
    if let Some(say) = msg["params"]["arguments"]["say"].as_str().filter(|s| !s.trim().is_empty()) {
        app.log(Who::Claude, say.trim());
    }
    // Remember which chat this is, so messages follow the user to another one.
    let by = conn as *const Conn as usize;
    let (posted, known) = {
        let mut s = app.lock();
        (s.posted.take(), s.linked.is_some() && s.linked_by == by)
    };
    if posted.is_some() || !known {
        let chat = posted.or_else(|| if cfg!(test) { None } else { crate::chat::address(brain) });
        let mut s = app.lock();
        s.linked = chat;
        s.linked_by = by;
    }
    let me = {
        let mut s = app.lock();
        s.via_app = true;
        s.app_turn = false;
        s.app_used = None;
        s.listeners += 1;
        s.listener = Some(s.listeners);
        s.listeners
    };
    app.repaint();
    let start = Instant::now();
    loop {
        // If Claude has given up on this call, leave the message for the next one.
        if !conn.running.lock().unwrap().contains(&msg["id"]) {
            let mut s = app.lock();
            if s.listener == Some(me) {
                s.listener = None;
            }
            return String::new();
        }
        {
            let mut s = app.lock();
            if s.listener != Some(me) {
                return "Another chat is listening to Paraglide now, or the user switched this off. Stop calling talk.".into();
            }
            if !s.inbox.is_empty() {
                let said = std::mem::take(&mut s.inbox).join("\n");
                app.spoke.store(false, Ordering::SeqCst);
                s.listener = None;
                s.app_turn = true;
                s.app_used = Some(Instant::now());
                drop(s);
                conn.quiet.store(0, Ordering::SeqCst);
                // A new message from the user means they want to go on after a Stop.
                app.resume();
                conn.era.store(app.era.load(Ordering::SeqCst), Ordering::SeqCst);
                app.status("Thinking");
                let (effort, quick) = {
                    let mut s = app.lock();
                    (s.new_effort.take(), s.quick)
                };
                let note = effort.map(|e| if quick { QUICK_NOTE.into() } else { format!(
                    "\n\n(The user also set the effort slider in Paraglide to {e}. If you have a tool that sets this session's effort, set it to {e} before the task. Otherwise put about that much thought into your work.)"
                ) });
                return format!("The user said in Paraglide:\n{said}{}", note.unwrap_or_default());
            }
        }
        if start.elapsed() > wait {
            app.lock().listener = None;
            if conn.quiet.fetch_add(1, Ordering::SeqCst) + 1 >= QUIET {
                conn.quiet.store(0, Ordering::SeqCst);
                app.log(Who::Note, format!("The {} app stopped waiting. Type or talk to go on.", brain.name()));
                return "No message for ten minutes. Stop calling talk. The user will ask again.".into();
            }
            // Keep showing "ready" during the short gap before the next call.
            app.lock().gap = Some(Instant::now());
            return "Nothing yet. Call talk again, with no say.".into();
        }
        sleep(Duration::from_millis(50));
    }
}

fn tool_list() -> Value {
    let background = json!({"type": "boolean", "description": "true: return soon and go on while you watch with look. Anything longer than 1.5 seconds does this by itself. A new act or react replaces it at once, so you can change course halfway. It ends when you finish your turn"});
    let step = json!({"type": "object", "required": ["do", "risky"], "properties": {
                    "do": {"type": "string", "description": "move hovers, for menus that open on hover", "enum": ["click", "move", "drag", "scroll", "type", "key", "open_app", "open_url", "wait"]},
                    "x": {"type": "number"}, "y": {"type": "number"},
                    "to_x": {"type": "number", "description": "drag: end point"}, "to_y": {"type": "number"},
                    "button": {"type": "string", "enum": ["left", "right", "middle"]},
                    "clicks": {"type": "integer", "minimum": 1, "maximum": 3},
                    "target": {"type": "string", "description": "click and drag: what is at that point, for example 'Send button'"},
                    "amount": {"type": "integer", "description": "scroll: wheel notches, positive is down"},
                    "text": {"type": "string", "description": "type: the text. A newline presses Enter."},
                    "keys": {"type": "string", "description": "key: for example 'ctrl+l', 'enter', 'win', 'pagedown'. With ms it is held down that long, for example 'w' to walk in a game"},
                    "name": {"type": "string", "description": "open_app: the name of an app in the Start menu, for example 'Notepad'"},
                    "url": {"type": "string", "description": "open_url: an http or https link for the default browser"},
                    "ms": {"type": "integer", "description": "wait: up to 10000. key: how long to hold it, up to 10000"},
                    "risky": {"type": "boolean", "description": "true if this step sends, buys, deletes, installs, agrees to, or changes something that is hard to undo"},
                    "real": {"type": "boolean", "description": "only while the user works alongside you: true uses their mouse or keyboard for a moment, for apps that ignore the step otherwise"},
                    "why": {"type": "string", "description": "when risky: what will happen, in plain words for the user"}
                }});
    json!([
        {
            "name": "look",
            "annotations": {"readOnlyHint": true},
            "description": "Take a screenshot. Coordinates for `act` are pixels in the latest full screenshot. Pass `region` to zoom in on small text; act coordinates still refer to the full screenshot.",
            "inputSchema": {"type": "object", "properties": {
                "monitor": {"type": "integer", "description": "0 is the main monitor"},
                "window": {"type": "string", "description": "only while the user works alongside you: part of the title of the window to work in, also if others cover it. Empty: the whole monitor again"},
                "ms": {"type": "integer", "description": "while something runs in the background: look again after this long, up to 5000, or as soon as it ends. Use 0 to 300 when something could go wrong or change, and more only when you just wait"},
                "stop": {"type": "boolean", "description": "true ends what runs in the background"},
                "region": {"type": "array", "items": {"type": "number"}, "minItems": 4, "maxItems": 4, "description": "left, top, right, bottom in the full screenshot"}
            }}
        },
        {
            "name": "act",
            "description": "Do one or more steps in order, then return a new screenshot. Group steps whose outcome you can predict. Steps stop at the first failure. Risky steps pause until the user answers.",
            "inputSchema": {"type": "object", "required": ["steps"], "properties": {"background": background, "steps": {
                "type": "array", "minItems": 1, "maxItems": 20,
                "items": step
            }}}
        },
        {
            "name": "react",
            "description": "Watch the screen and react by itself, many times a second, without waiting for you. Give rules from the latest screenshot: what to watch for, and what to do then. Use it for games, moving targets, timing, and waiting until something loads. It ends when all rules are used up or the time is over. If that takes a while, it goes on while you watch with look. A rule without steps ends the watching as soon as it is met. Every step is checked as in act.",
            "inputSchema": {"type": "object", "required": ["rules"], "properties": {
                "rules": {"type": "array", "minItems": 1, "maxItems": 8, "items": {"type": "object", "required": ["when"], "properties": {
                    "when": {"type": "string", "enum": ["appears", "gone", "changes"], "description": "appears and gone are about a colour. changes is about the whole region"},
                    "like": {"type": "array", "items": {"type": "number"}, "minItems": 2, "maxItems": 2, "description": "x, y in the latest screenshot of a spot with the colour to watch for. Better than guessing a colour"},
                    "colour": {"type": "string", "description": "instead of like, for example '#ff8800'"},
                    "tolerance": {"type": "integer", "description": "how far the colour may differ, 0 to 120. Default 30"},
                    "region": {"type": "array", "items": {"type": "number"}, "minItems": 4, "maxItems": 4, "description": "left, top, right, bottom in the full screenshot. Keep it small, so nothing else matches"},
                    "steps": {"type": "array", "maxItems": 5, "items": step, "description": "as in act. A click, move or scroll without x and y goes to where the colour was found, so it can follow a moving target"},
                    "times": {"type": "integer", "description": "how often it may fire, up to 200. Default 1"},
                    "pause": {"type": "integer", "description": "ms to wait before it may fire again. Default 150"}
                }}},
                "background": background,
                "until": {"type": "string", "enum": ["all", "any"], "description": "any: end as soon as one rule is used up"},
                "ms": {"type": "integer", "description": "how long to watch, up to 60000. Default 10000"}
            }}
        },
        {
            "name": "draw",
            "description": "Draw on top of the user's screen, to point something out, explain, or draw a picture for them. Clicks go through it and nothing in the apps changes. Shapes are drawn one after the other, later ones on top. Points are pixels in the latest full screenshot. Returns how it looks.",
            "inputSchema": {"type": "object", "properties": {
                "shapes": {"type": "array", "maxItems": 60, "items": {"type": "object", "required": ["shape", "points"], "properties": {
                    "shape": {"type": "string", "enum": ["arrow", "line", "circle", "box", "highlight", "path", "text"], "description": "path is a smooth line through all points; make the last point the same as the first to close it"},
                    "points": {"type": "array", "minItems": 1, "maxItems": 400, "items": {"type": "array", "items": {"type": "number"}, "minItems": 2, "maxItems": 2}, "description": "[x, y] each. arrow: from the start to the tip, with points between for a curve. circle, box and highlight: two opposite corners around it. text: the middle of the label"},
                    "text": {"type": "string", "description": "a short label. Next to the shape, or at the start of an arrow"},
                    "colour": {"type": "string", "description": "a name such as red, or '#ff8800'"},
                    "width": {"type": "number", "description": "of the line. Default 4"},
                    "size": {"type": "number", "description": "height of the letters. Default 17"},
                    "fill": {"type": "boolean", "description": "circle, box and path: fill the inside too"}
                }}},
                "seconds": {"type": "number", "description": "how long it stays, up to 600. Default 20. Longer if the user has to follow it or asked for a picture"},
                "clear": {"type": "boolean", "description": "true takes away what was drawn before"}
            }}
        }
    ])
}

fn sketch(app: &App, h: &mut Hands, args: &Value) -> Result<Vec<Value>> {
    ensure!(h.desk.lock().unwrap().is_none(), "you work in a window behind the user's, so they would not see what the drawing is about. Call look with monitor 0 first");
    let v = match h.view {
        Some(v) => v,
        // Nothing to place, only to take away.
        None if args["shapes"].as_array().is_none_or(|s| s.is_empty()) => View::new(*screen::monitors().first().context("no monitor")?),
        None => bail!("call look first"),
    };
    let n = draw::add(args, v)?;
    app.repaint();
    if n == 0 {
        return Ok(vec![text("The drawing is gone.")]);
    }
    app.log(Who::Action, "Drew on the screen");
    Ok(vec![text("Drawn. This is how it looks to the user. Later screenshots leave the drawing out, and it does not follow when the page scrolls or a window moves."), image(&draw::picture(v)?)])
}

fn picture(r: RECT) -> Result<Value> {
    Ok(image(&screen::capture(r)?))
}
fn image(jpeg: &[u8]) -> Value {
    json!({"type": "image", "data": base64::engine::general_purpose::STANDARD.encode(jpeg), "mimeType": "image/jpeg"})
}
fn text(t: impl Into<String>) -> Value {
    json!({"type": "text", "text": t.into()})
}

fn look(app: &App, h: &mut Hands, args: &Value) -> Result<Vec<Value>> {
    let alongside = app.lock().alongside;
    if alongside {
        if let Some(t) = args["window"].as_str() {
            quiet::pick(&h.desk, t)?;
        }
        if !args["monitor"].is_null() {
            quiet::pick(&h.desk, "")?;
        }
        if let (Some(v), Some(r), true) = (h.view, args["region"].as_array(), h.desk.lock().unwrap().is_some()) {
            let n: Vec<f64> = r.iter().filter_map(Value::as_f64).collect();
            ensure!(n.len() == 4, "region needs four numbers");
            return Ok(vec![text("Zoomed in"), image(&quiet::zoom(&h.desk, v, [n[0], n[1], n[2], n[3]])?)]);
        }
        if let Some((v, jpeg, seen, title)) = quiet::look(&h.desk)? {
            (h.view, h.seen) = (Some(v), Some(seen));
            return Ok(vec![text(format!("The window \"{title}\", behind the user's own, {}x{}", v.shown_w, v.shown_h)), image(&jpeg)]);
        }
    } else {
        quiet::pick(&h.desk, "")?;
    }
    screen::hide_from_capture();
    let all = screen::monitors();
    if let (Some(v), Some(r)) = (h.view, args["region"].as_array()) {
        let n: Vec<f64> = r.iter().filter_map(Value::as_f64).collect();
        ensure!(n.len() == 4, "region needs four numbers");
        let a = v.to_screen(n[0].max(0.0), n[1].max(0.0))?;
        let b = v.to_screen(n[2].min(v.shown_w as f64 - 1.0), n[3].min(v.shown_h as f64 - 1.0))?;
        ensure!(b.x > a.x && b.y > a.y, "region is empty");
        return Ok(vec![text("Zoomed in"), picture(RECT { left: a.x, top: a.y, right: b.x, bottom: b.y })?]);
    }
    if let Some(m) = args["monitor"].as_u64() {
        h.monitor = m as usize;
    }
    let r = *all.get(h.monitor).with_context(|| format!("there are only {} monitors", all.len()))?;
    let v = View::new(r);
    h.view = Some(v);
    h.shown = quiet::shown();
    let front = screen::foreground();
    let (jpeg, seen) = screen::photo(r)?;
    h.seen = Some(seen);
    let window = if screen::is_ours(front) { "(the user's control panel)".into() } else { screen::title(front) };
    Ok(vec![
        text(format!(
            "Monitor {} of {}, {}x{}. Window in front: {window}",
            h.monitor,
            all.len(),
            v.shown_w,
            v.shown_h
        ) + &if alongside { format!(". {} Open windows: {}", quiet::SHARED, quiet::names()) } else { String::new() }),
        image(&jpeg),
    ])
}

/// What the background did since the last time. With `ms` it is given that long first, unless it ends sooner.
fn wait_for_job(app: &App, h: &mut Hands, args: &Value) -> Vec<String> {
    let Some(j) = &h.job else { return vec![] };
    let time = Duration::from_millis(args["ms"].as_u64().unwrap_or(0).min(5000));
    let start = Instant::now();
    while start.elapsed() < time && !j.thread.is_finished() && !app.stopped() {
        sleep(Duration::from_millis(20));
    }
    if j.thread.is_finished() {
        return end_job(app, h);
    }
    let mut news = std::mem::take(&mut *j.news.lock().unwrap_or_else(|e| e.into_inner()));
    news.push(still(app, j));
    news
}

/// Does the steps and says what came of each. False if one failed.
fn perform(app: &App, h: &mut Hands, steps: &[Value], say: &mut dyn FnMut(String)) -> bool {
    for (i, s) in steps.iter().enumerate() {
        if i > 0 && steps[i - 1]["do"] != "wait" {
            sleep(Duration::from_millis(80));
        }
        let given = |k: &str| match &s[k] {
            Value::Null => String::new(),
            Value::String(t) => format!(" {}", t.chars().take(40).collect::<String>()),
            v => format!(" {v}"),
        };
        let ms = s["ms"].as_u64().map(|n| format!(" for {:.1} s", n.min(10_000) as f32 / 1000.0)).unwrap_or_default();
        *h.now.lock().unwrap_or_else(|e| e.into_inner()) = Some((format!("step {} of {},{}{}{}{ms}", i + 1, steps.len(), given("do"), given("keys"), given("text")), Instant::now()));
        match step(app, h, s) {
            Ok(m) => {
                say(format!("{}. {m}", i + 1));
                if app.spoke.load(Ordering::SeqCst) {
                    say("The user said something, so it ended here.".into());
                    return true;
                }
            }
            Err(e) => {
                // Being replaced by a new plan is nothing to report to the user.
                if app.stopped() || !h.over(app) {
                    app.log(Who::Note, format!("Not done: {e:#}"));
                }
                say(format!("{}. NOT DONE: {e:#}. Later steps were skipped.", i + 1));
                return false;
            }
        }
    }
    true
}

fn act(app: &App, h: &mut Hands, conn: &Conn, args: &Value) -> Result<Vec<Value>> {
    let steps = args["steps"].as_array().context("steps is missing")?;
    ensure!(!steps.is_empty() && steps.len() <= 20, "give 1 to 20 steps");
    if in_background(Some("act"), args) {
        let steps = steps.clone();
        return background(app, h, conn, move |app, h, say| Ok(if perform(app, h, &steps, say) { "All steps are done." } else { "It ended early." }.into()));
    }
    let before = settled_view(h);
    let mut done = vec![];
    let failed = !perform(app, h, steps, &mut |t| done.push(t));
    if app.stopped() {
        bail!("{}\nThe user pressed Stop.", done.join("\n"));
    }
    // After a wait, the screen has had its time.
    if failed || steps.last().is_none_or(|s| s["do"] != "wait") {
        settle(h, before);
    }
    let mut out = vec![text(done.join("\n"))];
    match look(app, h, &json!({})) {
        Ok(v) => out.extend(v),
        Err(e) if failed => out.push(text(format!("No screenshot: {e:#}"))),
        Err(e) => return Err(e),
    }
    Ok(out)
}

/// One thing to watch for, and what to do then.
struct Rule {
    /// None: any change.
    colour: Option<[u8; 3]>,
    gone: bool,
    tolerance: u8,
    /// In the screenshot: left, top, width and height.
    part: [i32; 4],
    steps: Vec<Value>,
    pause: Duration,
    limit: u64,
    fired: u64,
    last: Option<Instant>,
    before: Option<Picture>,
}

fn rule(h: &Hands, v: View, r: &Value) -> Result<Rule> {
    let n: Vec<f64> = r["region"].as_array().map(|a| a.iter().filter_map(Value::as_f64).collect()).unwrap_or_else(|| vec![0.0, 0.0, v.shown_w as f64, v.shown_h as f64]);
    ensure!(n.len() == 4, "region needs four numbers");
    let (l, t) = (n[0].clamp(0.0, v.shown_w as f64) as i32, n[1].clamp(0.0, v.shown_h as f64) as i32);
    let (w, hi) = ((n[2] as i32).min(v.shown_w) - l, (n[3] as i32).min(v.shown_h) - t);
    ensure!(w > 0 && hi > 0, "region is empty");
    let colour = if let Some(p) = r["like"].as_array() {
        let at = |i: usize| p.get(i).and_then(Value::as_f64).filter(|n| *n >= 0.0).map(|n| n as usize);
        let (x, y) = at(0).zip(at(1)).context("like needs x and y")?;
        Some(h.seen.as_ref().and_then(|s| s.colour(x, y)).context("like is outside the screenshot")?)
    } else if let Some(c) = r["colour"].as_str() {
        Some(react::hex(c).context("colour must look like #ff8800")?)
    } else {
        None
    };
    let when = r["when"].as_str().unwrap_or("");
    ensure!(["appears", "gone", "changes"].contains(&when), "when must be appears, gone or changes");
    ensure!(when == "changes" || colour.is_some(), "give like or colour");
    let steps = r["steps"].as_array().cloned().unwrap_or_default();
    let tolerance = r["tolerance"].as_u64().unwrap_or(30).min(120) as u8;
    // A large area that is mostly this colour already: that is what lies behind the target.
    let area = (w * hi) as usize;
    if let (Some(c), Some(s), "appears") = (colour, &h.seen, when)
        && area * 25 > (v.shown_w * v.shown_h) as usize
    {
        let share = s.share(c, tolerance, [l as usize, t as usize, w as usize, hi as usize]);
        ensure!(share < 0.4, "nothing was started: #{:02x}{:02x}{:02x} fills {:.0}% of that region, so it is the background and not the target. Point like at the middle of the target, or give its colour", c[0], c[1], c[2], share * 100.0);
    }
    ensure!(steps.len() <= 5, "give at most 5 steps per rule");
    Ok(Rule {
        colour: colour.filter(|_| when != "changes"),
        gone: when == "gone",
        tolerance,
        part: [l, t, w, hi],
        pause: Duration::from_millis(r["pause"].as_u64().unwrap_or(150)),
        // Without steps it only waits for something, so once is enough.
        limit: if steps.is_empty() { 1 } else { r["times"].as_u64().unwrap_or(1).clamp(1, 200) },
        steps,
        fired: 0,
        last: None,
        before: None,
    })
}

impl Rule {
    /// Some if it is time to act: where the thing was found, in the screenshot.
    fn check(&mut self, v: View) -> Result<Option<(f64, f64)>> {
        let [l, t, w, h] = self.part;
        let at = |x: i32, y: i32| (v.left + (x as i64 * v.width as i64 / v.shown_w as i64) as i32, v.top + (y as i64 * v.height as i64 / v.shown_h as i64) as i32);
        let ((left, top), (right, bottom)) = (at(l, t), at(l + w, t + h));
        let now = screen::snap(RECT { left, top, right: right.max(left + 1), bottom: bottom.max(top + 1) }, w, h)?;
        let middle = (l as f64 + w as f64 / 2.0, t as f64 + h as f64 / 2.0);
        let Some(c) = self.colour else {
            let Some(b) = &self.before else {
                self.before = Some(now);
                return Ok(None);
            };
            let changed = now.changed(b);
            if changed {
                self.before = None; // the next look is the new normal
            }
            return Ok(changed.then_some(middle));
        };
        // A few stray pixels do not count.
        let found = now.find(c, self.tolerance).filter(|(n, ..)| *n >= 12.min((w * h) as usize));
        Ok(match found {
            Some((_, x, y)) if !self.gone => Some(((l + x as i32) as f64, (t + y as i32) as f64)),
            None if self.gone => Some(middle),
            _ => None,
        })
    }
}

/// Watches the screen and acts by itself, because asking the model takes seconds.
/// Every step still passes the same checks as in `act`.
fn react(app: &App, h: &mut Hands, conn: &Conn, args: &Value) -> Result<Vec<Value>> {
    let behind = app.lock().alongside && h.desk.lock().unwrap().is_some();
    ensure!(!behind, "react needs the real mouse and screen. {}", quiet::HOW);
    let v = h.view.context("call look first")?;
    let list = args["rules"].as_array().context("rules is missing")?;
    ensure!((1..=8).contains(&list.len()), "give 1 to 8 rules");
    let rules = list.iter().map(|r| rule(h, v, r)).collect::<Result<Vec<_>>>()?;
    let time = Duration::from_millis(args["ms"].as_u64().unwrap_or(10_000).clamp(100, 60_000));
    let any = args["until"] == "any";
    if in_background(Some("react"), args) {
        return background(app, h, conn, move |app, h, say| watch(app, h, v, rules, time, any, say));
    }
    let mut said = vec![];
    let end = watch(app, h, v, rules, time, any, &mut |t| said.push(t));
    if app.stopped() {
        bail!("{}\nThe user pressed Stop.", said.join("\n"));
    }
    let mut out = vec![text(format!("{}\n{}", end?, said.join("\n")))];
    out.extend(look(app, h, &json!({}))?);
    Ok(out)
}

fn watch(app: &App, h: &mut Hands, v: View, mut rules: Vec<Rule>, time: Duration, any: bool, say: &mut dyn FnMut(String)) -> Result<String> {
    struct Slow;
    impl Drop for Slow {
        fn drop(&mut self) {
            pointer::QUICK.store(false, Ordering::Relaxed);
        }
    }
    screen::hide_from_capture();
    // It looks many times a second.
    let _hidden = crate::shot::hide();
    refocus(app);
    app.status("Watching");
    let (start, front) = (Instant::now(), screen::foreground());
    let mut told = 0;
    *h.now.lock().unwrap_or_else(|e| e.into_inner()) = Some((format!("watching for up to {:.1} s", time.as_secs_f32()), Instant::now()));
    pointer::QUICK.store(true, Ordering::Relaxed);
    let _slow = Slow;
    let end = 'watch: loop {
        for i in 0..rules.len() {
            if h.over(app) {
                break 'watch if app.spoke.load(Ordering::SeqCst) { "Stopped, because the user said something." } else { "Stopped." }.to_string();
            }
            if start.elapsed() >= time {
                break 'watch "The time is up.".into();
            }
            let now = screen::foreground();
            if now != front && !screen::is_ours(now) {
                if app.lock().alongside {
                    // The user looks at something else. Go on when this is back.
                    app.status("Waiting for the window");
                    sleep(Duration::from_millis(50));
                    continue 'watch;
                }
                break 'watch "Stopped, because another window came to the front.".into();
            }
            if let Err(e) = yield_to_user(app) {
                break 'watch format!("Stopped: {e:#}.");
            }
            let r = &mut rules[i];
            if r.fired >= r.limit || r.last.is_some_and(|t| t.elapsed() < r.pause) {
                continue;
            }
            let Some((x, y)) = r.check(v)? else { continue };
            r.fired += 1;
            let seen = start.elapsed();
            for mut s in r.steps.clone() {
                // Without a place, a step goes where the thing was found.
                if ["click", "move", "scroll"].iter().any(|d| s["do"] == *d) && s["x"].is_null() && s["y"].is_null() {
                    (s["x"], s["y"]) = (json!(x), json!(y));
                }
                if let Err(e) = step(app, h, &s) {
                    say(format!("Rule {}: NOT DONE: {e:#}", i + 1));
                    break 'watch "Stopped, because a step failed.".into();
                }
            }
            app.status("Watching");
            r.last = Some(Instant::now());
            told += 1;
            if told <= 60 {
                say(format!("{:.2} s: rule {} at ({x:.0}, {y:.0}), done in {:.2} s", seen.as_secs_f64(), i + 1, (start.elapsed() - seen).as_secs_f64()));
            }
        }
        if rules.iter().any(|r| r.fired >= r.limit && (r.steps.is_empty() || any)) || rules.iter().all(|r| r.fired >= r.limit) {
            break "Finished.".into();
        }
        sleep(Duration::from_millis(5));
    };
    let counts = rules.iter().enumerate().map(|(i, r)| format!("rule {} fired {} of {}", i + 1, r.fired, r.limit)).collect::<Vec<_>>().join(", ");
    Ok(format!("{end} {counts}."))
}

fn settled_view(h: &Hands) -> Option<Vec<u8>> {
    screen::glance(*screen::monitors().get(h.monitor)?).ok()
}

/// Waits until the screen has changed and then stayed the same for a moment, but never longer than
/// a third of a second. If nothing changes, the app may still be reacting, so that takes the full time.
fn settle(h: &Hands, before: Option<Vec<u8>>) {
    let start = Instant::now();
    let (mut last, mut still) = (settled_view(h), Instant::now());
    while start.elapsed() < Duration::from_millis(350) {
        sleep(Duration::from_millis(15));
        let now = settled_view(h);
        let (Some(b), Some(l), Some(n)) = (&before, &last, &now) else { continue };
        if !screen::alike(l, n) {
            still = Instant::now();
        } else if !screen::alike(b, n) && still.elapsed() > Duration::from_millis(100) {
            return;
        }
        last = now;
    }
}

/// Lets the user go first: checks whether they clicked somewhere, and waits while they type to us.
fn yield_to_user(app: &App) -> Result<()> {
    let clicked = app.user_clicked.swap(false, Ordering::SeqCst);
    ensure!(
        !clicked || app.lock().alongside,
        "the user clicked somewhere, so the screen may have changed. Look at the new screenshot before going on"
    );
    // The key they hold could also change what a click or key of ours does.
    while app.held.load(Ordering::SeqCst) {
        ensure!(!app.stopped(), "stopped by the user");
        app.status("Listening");
        sleep(Duration::from_millis(20));
    }
    while screen::is_ours(screen::foreground()) && !app.lock().draft.is_empty() {
        ensure!(!app.stopped(), "stopped by the user");
        app.status("Paused while you type");
        sleep(Duration::from_millis(100));
    }
    Ok(())
}

/// Puts the user's app back in front if our panel has the focus.
fn refocus(app: &App) {
    if screen::is_ours(screen::foreground()) {
        let w = app.last_window.load(Ordering::SeqCst);
        if w != 0 {
            screen::activate(HWND(w as *mut _));
            sleep(Duration::from_millis(200));
        }
    }
}

pub fn permit(app: &App, verdict: Verdict, what: &str) -> Result<bool> {
    let why = match verdict {
        Verdict::Refuse(m) => bail!("{m}"),
        Verdict::Ask(_) if app.lock().no_stops => {
            app.log(Who::Action, format!("{what} (stops are off)"));
            return Ok(false);
        }
        Verdict::Ask(why) => why,
        Verdict::Go if app.lock().ask_everything => "you chose to approve every step".into(),
        Verdict::Go => {
            app.log(Who::Action, what);
            return Ok(false);
        }
    };
    ensure!(app.ask(what, &why), "the user did not allow this. Do not try another way to do it; ask them what they want");
    app.log(Who::Action, format!("{what} (you allowed it)"));
    Ok(true)
}

/// Makes sure our own panel is not under the point. Claude must never press its buttons.
fn clear_of_panel(app: &App, p: POINT) -> Result<()> {
    for _ in 0..15 {
        if !screen::is_ours(screen::window_at(p)) {
            return Ok(());
        }
        app.lock().move_away = Some((p.x, p.y));
        app.repaint();
        sleep(Duration::from_millis(100));
    }
    bail!("the control panel is covering that spot. Ask the user to move it")
}

/// Sends Claude's pointer to `p`, then does `f` with the real mouse and gives it back.
fn hands_on(app: &App, h: &Hands, p: POINT, f: impl FnOnce() -> Result<()>) -> Result<()> {
    pointer::glide(p);
    pointer::borrow(
        || h.over(app),
        || {
            // The user may have clicked, or moved a window here, while we waited for the mouse.
            clear_of_panel(app, p)?;
            yield_to_user(app)?;
            app.injecting.store(true, Ordering::SeqCst);
            let r = f();
            // So that our own click is not taken for one by the user.
            sleep(Duration::from_millis(if pointer::quick() { 45 } else { 60 }));
            app.injecting.store(false, Ordering::SeqCst);
            r
        },
    )
}

pub fn place(c: &Control) -> String {
    let app = if c.process.is_empty() { "an unknown app" } else { &c.process };
    format!("in {app}, \"{}\"", clip(&c.window, 60))
}
pub fn same(a: &Control, b: &Control) -> bool {
    a.name == b.name && a.kind == b.kind && a.process == b.process
}

fn open_app(app: &App, desk: Option<&quiet::Desk>, s: &Value, risky: bool, why: &str) -> Result<String> {
    let name = s["name"].as_str().context("name is missing")?;
    let what = format!("Open the app \"{}\"", clip(name, 80));
    let verdict = if risky { Verdict::Ask(if why.is_empty() { "Claude flagged this as risky".into() } else { why.into() }) } else { Verdict::Go };
    permit(app, verdict, &what)?;
    Ok(format!("{what}. {}", quiet::open_app(desk, name)?))
}

fn step(app: &App, h: &mut Hands, s: &Value) -> Result<String> {
    ensure!(!app.stopped(), "stopped by the user");
    ensure!(!app.spoke.load(Ordering::SeqCst), "the user said something, so this was not done");
    ensure!(!h.over(app), "replaced by a new plan");
    let alongside = app.lock().alongside;
    if alongside && h.desk.lock().unwrap().is_none() {
        return beside(app, h, s);
    }
    if alongside {
        pointer::hide();
        while app.held.load(Ordering::SeqCst) && !h.over(app) {
            app.status("Listening");
            sleep(Duration::from_millis(20));
        }
        ensure!(!h.over(app), "the plan changed, so this was not done");
        app.user_clicked.store(false, Ordering::SeqCst);
        app.status("Working");
        match s["do"].as_str() {
            Some("wait") => {}
            Some("open_app" | "open_url") => {
                let (risky, why) = (s["risky"] == true, s["why"].as_str().unwrap_or(""));
                return if s["do"] == "open_app" { open_app(app, Some(&h.desk), s, risky, why) } else {
                    let to = s["url"].as_str().unwrap_or("");
                    let what = format!("Open {}, behind your windows", clip(to, 200));
                    permit(app, risk::url(to, risky, why), &what)?;
                    Ok(format!("{what}. {}", quiet::open_url(&h.desk, to)?))
                };
            }
            _ => return quiet::step(app, &h.desk, h.view, s, true),
        }
    } else {
        ensure!(h.desk.lock().unwrap().is_none(), "the user switched off working behind their windows. Look again first");
        yield_to_user(app)?;
    }
    for_real(app, h, s)
}

/// One step on the screen that the user is using too. It has its own clicks and typing, and takes the
/// real mouse and keyboard only for what does not work without them.
fn beside(app: &App, h: &mut Hands, s: &Value) -> Result<String> {
    app.user_clicked.store(false, Ordering::SeqCst);
    let kind = s["do"].as_str().unwrap_or("");
    ensure!(h.view.is_some() || matches!(kind, "wait" | "open_app" | "open_url"), "call look first");
    if matches!(kind, "wait" | "open_app" | "open_url") {
        if kind != "wait" {
            // What comes next is for the window that opens.
            *h.aim.lock().unwrap() = None;
            h.shown = Default::default();
        }
        return for_real(app, h, s);
    }
    app.status("Working");
    let place = if matches!(kind, "click" | "scroll" | "move" | "drag") {
        let v = h.view.context("call look first")?;
        let p = v.to_screen(s["x"].as_f64().context("x is missing")?, s["y"].as_f64().context("y is missing")?)?;
        let (w, at) = h.shown.at(p).context("there is no window at that spot. Look again")?;
        Some((p, w, at))
    } else {
        None
    };
    let target = place.map(|p| p.1).or_else(|| quiet::aimed(&h.aim)).or_else(|| h.shown.front());
    let process = target.map(screen::process_name).unwrap_or_default();
    // Reacting has to be fast, and is mostly for games.
    let real = s["real"] == true || pointer::quick() || h.real.lock().unwrap().contains(&process);
    let own = !real && match kind {
        "click" => s["button"] != "middle",
        "scroll" => true,
        "type" => quiet::has_box(&h.aim),
        "key" => s["ms"].is_null() && quiet::has_box(&h.aim) && quiet::takes_key(s["keys"].as_str().unwrap_or("")),
        _ => false,
    };
    if own {
        if let Some((p, w, at)) = place {
            pointer::glide(p);
            if kind == "click" {
                quiet::aim(&h.aim, w, at);
                return pointer::pressed(|| quiet::step(app, &h.aim, h.view, s, false));
            }
            // Scrolling leaves the text box that was clicked as it is.
            let once = quiet::Desk::default();
            quiet::aim(&once, w, at);
            return quiet::step(app, &once, h.view, s, false);
        }
        return quiet::step(app, &h.aim, h.view, s, false);
    }

    let user = screen::foreground();
    let busy = target.is_some_and(|t| t != user) && !screen::is_ours(user) && screen::user_idle() < Duration::from_secs(5);
    yield_to_user(app)?;
    if let Some((p, w, _)) = place {
        clear_of_panel(app, p)?;
        ensure!(screen::window_at(p) == w, "the user has another window over that spot now. Look again, or work behind it with look and window");
        quiet::aim(&h.aim, w, screen::window_rect(w));
    } else if let Some(t) = target.filter(|t| *t != user) {
        // Keys go to the window in front. Do not cut into a word the user is typing.
        let start = Instant::now();
        while screen::user_idle() < Duration::from_millis(500) {
            ensure!(!h.over(app), "the plan changed, so this was not done");
            ensure!(start.elapsed() < Duration::from_secs(15), "this needs the keyboard, and the user keeps using it. Try again later, or do it with clicks");
            app.status("Waiting for the keyboard");
            sleep(Duration::from_millis(30));
        }
        screen::may_activate();
        screen::activate(t);
        sleep(Duration::from_millis(120));
        ensure!(screen::foreground() == t, "that window could not be brought to the front");
    }
    let done = for_real(app, h, s);
    if kind == "key" {
        // It may have opened or switched to something else.
        if target != Some(screen::foreground()) {
            *h.aim.lock().unwrap() = None;
        }
    }
    // Give the front back, but not while a menu is open, which would close it.
    if busy && s["button"] != "right" && target == Some(screen::foreground()) {
        screen::may_activate();
        screen::activate(user);
    }
    if done.is_ok() && s["real"] == true && !process.is_empty() {
        h.real.lock().unwrap().insert(process);
    }
    done
}

/// One step with the real mouse and keyboard.
fn for_real(app: &App, h: &Hands, s: &Value) -> Result<String> {
    ensure!(!h.over(app), "the plan changed, so this was not done");
    app.status("Working");
    let get = |k: &str| s[k].as_str().unwrap_or("");
    let (risky, why) = (s["risky"].as_bool().unwrap_or(false), get("why"));
    let view = h.view;
    let point = |x: &str, y: &str| -> Result<POINT> {
        let v = view.context("call look first")?;
        v.to_screen(s[x].as_f64().context("x is missing")?, s[y].as_f64().context("y is missing")?)
    };

    let said = match get("do") {
        "click" => {
            let p = point("x", "y")?;
            clear_of_panel(app, p)?;
            let button = s["button"].as_str().unwrap_or("left");
            let clicks = s["clicks"].as_u64().unwrap_or(1) as u32;
            let c = screen::control_at(p);
            let label = if c.name.trim().is_empty() { get("target") } else { &c.name };
            let verb = match (button, clicks) {
                ("right", _) => "Right-click",
                (_, 2) => "Double-click",
                _ => "Click",
            };
            let what = format!("{verb} \"{}\" {}", clip(label, 80), place(&c));
            pointer::glide(p);
            // A right click only opens a menu. The menu item is checked when it is clicked.
            let verdict = if button == "right" && !risky { Verdict::Go } else { risk::click(&c, get("target"), risky, why) };
            if permit(app, verdict, &what)? {
                clear_of_panel(app, p)?;
                ensure!(same(&screen::control_at(p), &c), "the screen changed while waiting, so the click was not made");
            }
            hands_on(app, h, p, || {
                ensure!(same(&screen::control_at(p), &c), "the screen changed just before the click, so it was not made");
                pointer::pressed(|| screen::click(p, button, clicks))
            })?;
            what
        }
        "move" => {
            // Hovering needs the real mouse, so it stays there.
            let p = point("x", "y")?;
            clear_of_panel(app, p)?;
            pointer::glide(p);
            screen::move_to(p)?;
            "Moved the mouse".into()
        }
        "drag" => {
            let (a, b) = (point("x", "y")?, point("to_x", "to_y")?);
            clear_of_panel(app, a)?;
            clear_of_panel(app, b)?;
            let (from, to) = (screen::control_at(a), screen::control_at(b));
            let what = format!("Drag \"{}\" onto \"{}\" {}", clip(&from.name, 50), clip(&to.name, 50), place(&to));
            let verdict = match risk::click(&to, get("target"), risky, why) {
                // Dropping files in a folder window can move them.
                Verdict::Go if to.process == "explorer" => Verdict::Ask("dropping here can move files".into()),
                v => v,
            };
            if permit(app, verdict, &what)? {
                clear_of_panel(app, a)?;
                clear_of_panel(app, b)?;
                let still = same(&screen::control_at(a), &from) && same(&screen::control_at(b), &to);
                ensure!(still, "the screen changed while waiting, so nothing was dragged");
            }
            hands_on(app, h, a, || screen::drag(a, b))?;
            pointer::glide(b);
            what
        }
        "scroll" => {
            let p = point("x", "y")?;
            clear_of_panel(app, p)?;
            let n = s["amount"].as_i64().unwrap_or(3) as i32;
            hands_on(app, h, p, || screen::scroll(p, n))?;
            format!("Scrolled {}", if n >= 0 { "down" } else { "up" })
        }
        kind @ ("type" | "key") => {
            refocus(app);
            ensure!(!screen::is_ours(screen::foreground()), "no other window has the focus. Click where the text should go");
            let c = screen::focused();
            let held = s["ms"].as_u64().map(|ms| ms.min(10_000));
            let (what, verdict) = if kind == "type" {
                let t = get("text");
                let what = format!("Type \"{}\" {}", clip(t, 300), place(&c));
                (what, risk::typing(&c, t, risky, why))
            } else if let Some(ms) = held {
                screen::parse_keys(get("keys"))?;
                let what = format!("Hold {} for {:.1} s {}", get("keys"), ms as f64 / 1000.0, place(&c));
                (what, risk::hold(&c, get("keys"), risky, why))
            } else {
                screen::parse_keys(get("keys"))?;
                (format!("Press {} {}", get("keys"), place(&c)), risk::key(&c, get("keys"), risky, why))
            };
            if permit(app, verdict, &what)? {
                refocus(app);
                ensure!(same(&screen::focused(), &c), "the focus changed while waiting, so nothing was typed");
            }
            app.injecting.store(true, Ordering::SeqCst);
            let start = screen::foreground();
            let r = if kind == "type" {
                // Also stop if another window takes the focus halfway through.
                screen::type_text(get("text"), || h.over(app) || screen::foreground() != start)
                    .context("typing stopped partway: you pressed Stop or another window came to the front")
            } else if let Some(ms) = held {
                screen::hold(get("keys"), Duration::from_millis(ms), || h.over(app) || screen::foreground() != start)
            } else {
                screen::key(get("keys"))
            };
            sleep(Duration::from_millis(60));
            app.injecting.store(false, Ordering::SeqCst);
            r?;
            if held.is_some() && h.over(app) { format!("{what}, let go early") } else { what }
        }
        "open_app" => return open_app(app, None, s, risky, why),
        "open_url" => {
            let what = format!("Open {}", clip(get("url"), 200));
            permit(app, risk::url(get("url"), risky, why), &what)?;
            open(get("url"))?;
            sleep(Duration::from_millis(1200));
            what
        }
        "wait" => {
            let end = Instant::now() + Duration::from_millis(s["ms"].as_u64().unwrap_or(1000).min(10_000));
            while Instant::now() < end && !h.over(app) {
                sleep(Duration::from_millis(20));
            }
            return Ok("Waited".into());
        }
        other => bail!("unknown step \"{other}\""),
    };
    Ok(said)
}

pub fn open(url: &str) -> Result<()> {
    use windows::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};
    use windows::core::{HSTRING, w};
    let r = unsafe { ShellExecuteW(None, w!("open"), &HSTRING::from(url), None, None, SW_SHOWNORMAL) };
    ensure!(r.0 as usize > 32, "could not open the link");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(c: &mut BufReader<TcpStream>, name: &str, args: Value) -> (bool, String) {
        let m = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": name, "arguments": args}});
        c.get_mut().write_all(format!("{m}\n").as_bytes()).unwrap();
        let mut l = String::new();
        c.read_line(&mut l).unwrap();
        let v: Value = serde_json::from_str(&l).unwrap();
        let r = &v["result"];
        (r["isError"] == true, r["content"][0]["text"].as_str().unwrap_or("").to_string())
    }
    fn connect(port: u16, token: &str) -> BufReader<TcpStream> {
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        writeln!(s, "{token}").unwrap();
        BufReader::new(s)
    }

    #[test]
    fn wrong_secret_is_cut_off_and_stop_is_final() {
        let app = App::default();
        let port = serve(app.clone(), "right".into()).unwrap();
        let mut bad = connect(port, "wrong");
        let _ = writeln!(bad.get_mut(), "{}", json!({"jsonrpc": "2.0", "id": 1, "method": "ping"}));
        assert_eq!(bad.read_line(&mut String::new()).unwrap_or(0), 0);

        let mut c = connect(port, "right");
        let wait = json!({"steps": [{"do": "bogus", "risky": false}]});
        writeln!(c.get_mut(), "{}", json!({"jsonrpc": "2.0", "id": 1, "method": "ping"})).unwrap();
        c.read_line(&mut String::new()).unwrap();
        app.halt();
        assert!(call(&mut c, "act", wait.clone()).1.contains("Stop"));
        app.resume();
        // A connection from before the stop stays refused.
        assert!(call(&mut c, "act", wait).1.contains("Stop"));
    }

    #[test]
    fn the_claude_app_must_be_let_in() {
        let app = App::default();
        let port = serve(app.clone(), "k".into()).unwrap();
        let mut c = connect(port, "k app");
        let mut attempt = |answer: Option<bool>| {
            let a = app.clone();
            let t = std::thread::spawn(move || {
                let start = Instant::now();
                while start.elapsed().as_millis() < 700 {
                    if a.lock().pending.is_some() {
                        if let Some(yes) = answer {
                            a.answer(yes);
                        } else {
                            a.halt();
                        }
                        return true;
                    }
                    sleep(Duration::from_millis(5));
                }
                false
            });
            let r = call(&mut c, "nothing", json!({})).1;
            (t.join().unwrap(), r)
        };
        assert!(attempt(Some(false)).1.contains("did not allow"));
        assert_eq!(attempt(Some(true)), (true, "unknown tool".into()));
        // Let in once, it is not asked again...
        assert_eq!(attempt(Some(true)), (false, "unknown tool".into()));
        // ...until the user presses Stop.
        app.halt();
        assert!(attempt(None).1.contains("did not allow"));
        assert_eq!(attempt(Some(true)), (true, "unknown tool".into()));
        // It cannot cut in on a task given in Paraglide itself.
        app.lock().busy = true;
        assert!(attempt(None).1.contains("busy"));
    }

    #[test]
    fn a_question_dies_with_the_call_that_asked_it() {
        for leave in [false, true] {
            let app = App::default();
            let port = serve(app.clone(), "k".into()).unwrap();
            let mut c = connect(port, "k app");
            let m = json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": {"name": "look", "arguments": {}}});
            writeln!(c.get_mut(), "{m}").unwrap();
            while app.lock().pending.is_none() {
                sleep(Duration::from_millis(5));
            }
            if leave {
                drop(c);
            } else {
                let m = json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 7}});
                writeln!(c.get_mut(), "{m}").unwrap();
            }
            let start = Instant::now();
            while app.lock().pending.is_some() {
                assert!(start.elapsed().as_secs() < 3, "the question stayed open");
                sleep(Duration::from_millis(5));
            }
        }
    }

    #[test]
    fn the_user_can_let_every_chat_in() {
        let app = App::default();
        let new = || Conn { from_app: true, chatgpt: AtomicBool::new(false), era: AtomicU64::new(app.era.load(Ordering::SeqCst)), welcome: AtomicBool::new(false), running: Mutex::default(), talks: Mutex::default(), quiet: AtomicU32::new(0) };
        app.lock().always_welcome = true;
        let conn = new();
        admit(&app, &conn).unwrap();
        // Stop still means stop: it has to ask again.
        app.halt();
        std::thread::scope(|s| {
            let t = s.spawn(|| admit(&app, &conn).is_err());
            until("question", || app.lock().pending.is_some());
            app.answer(false);
            assert!(t.join().unwrap());
        });
    }

    #[test]
    fn the_user_can_switch_the_stops_off() {
        let app = App::default();
        let refused = || permit(&app, Verdict::Refuse("password box".into()), "type").is_err();
        app.lock().no_stops = true;
        assert!(!permit(&app, Verdict::Ask("risky".into()), "click Send").unwrap());
        // Passwords stay off limits.
        assert!(refused());
        // Switched on again, it waits for an answer.
        app.lock().no_stops = false;
        let a = app.clone();
        let t = std::thread::spawn(move || permit(&a, Verdict::Ask("risky".into()), "click Send"));
        until("question", || app.lock().pending.is_some());
        app.answer(false);
        assert!(t.join().unwrap().is_err());
    }

    fn until(what: &str, f: impl Fn() -> bool) {
        let start = Instant::now();
        while !f() {
            assert!(start.elapsed().as_secs() < 4, "waited too long: {what}");
            sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn messages_go_to_the_picked_app() {
        let app = App::default();
        let port = serve(app.clone(), "k".into()).unwrap();
        let (mut claude, mut chatgpt) = (connect(port, "k app"), connect(port, "k app"));
        for (c, name) in [(&mut claude, "claude-ai"), (&mut chatgpt, "codex-mcp-client")] {
            writeln!(c.get_mut(), "{}", json!({"jsonrpc": "2.0", "method": "paraglide/client", "params": {"name": name}})).unwrap();
        }
        app.lock().brain = Brain::ChatGpt;
        app.lock().inbox.push("open Notepad".into());
        assert!(call(&mut claude, "talk", json!({})).1.contains("set to ChatGPT"));
        assert!(call(&mut chatgpt, "talk", json!({})).1.contains("open Notepad"));
        app.lock().brain = Brain::Claude;
        assert!(call(&mut chatgpt, "talk", json!({})).1.contains("set to Claude"));
    }

    #[test]
    fn messages_typed_here_reach_the_claude_app() {
        let app = App::default();
        let port = serve(app.clone(), "k".into()).unwrap();
        let mut c = connect(port, "k app");
        // Typed before Claude listens: kept.
        app.lock().inbox.push("open Notepad".into());
        assert_eq!(call(&mut c, "talk", json!({})).1, "The user said in Paraglide:\nopen Notepad");
        assert!(app.app_active() && app.lock().via_app);

        // Added while Claude works: comes with the next result.
        let a = app.clone();
        let yes = std::thread::spawn(move || {
            until("question", || a.lock().pending.is_some());
            a.lock().inbox.push("no, WordPad".into());
            a.answer(true);
        });
        let m = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "none", "arguments": {}}});
        writeln!(c.get_mut(), "{m}").unwrap();
        let mut l = String::new();
        c.read_line(&mut l).unwrap();
        yes.join().unwrap();
        assert!(l.contains("The user added in Paraglide") && l.contains("no, WordPad"), "{l}");

        // After Stop, a new message lets Claude go on without asking again.
        app.halt();
        let a = app.clone();
        let t = std::thread::spawn(move || {
            until("listening", || a.lock().listener.is_some());
            assert!(!a.app_active());
            a.lock().inbox.push("try again".into());
        });
        assert!(call(&mut c, "talk", json!({"say": "Stopped."})).1.contains("try again"));
        t.join().unwrap();
        assert!(app.lock().log.iter().any(|(w, t)| *w == Who::Claude && t == "Stopped."));
        assert_eq!(call(&mut c, "none", json!({})).1, "unknown tool");

        // A new effort level goes along once.
        app.lock().new_effort = Some("high");
        app.lock().inbox.push("one".into());
        assert!(call(&mut c, "talk", json!({})).1.contains("slider in Paraglide to high"));
        {
            let mut s = app.lock();
            (s.new_effort, s.quick) = (Some("low"), true);
            s.inbox.push("fast".into());
        }
        assert!(call(&mut c, "talk", json!({})).1.contains("switched on speed mode"));
        app.lock().inbox.push("two".into());
        assert_eq!(call(&mut c, "talk", json!({})).1, "The user said in Paraglide:\ntwo");
    }

    #[test]
    fn a_cancelled_wait_keeps_the_message_and_stops_nothing() {
        let app = App::default();
        let port = serve(app.clone(), "k".into()).unwrap();
        let mut c = connect(port, "k app");
        let m = json!({"jsonrpc": "2.0", "id": 9, "method": "tools/call", "params": {"name": "talk", "arguments": {}}});
        writeln!(c.get_mut(), "{m}").unwrap();
        until("listening", || app.lock().listener.is_some());
        let m = json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 9}});
        writeln!(c.get_mut(), "{m}").unwrap();
        until("wait ended", || app.lock().listener.is_none());
        app.lock().inbox.push("hello".into());
        sleep(Duration::from_millis(150));
        assert_eq!(app.lock().inbox.len(), 1);
        assert!(!app.stopped());
        // The newest chat to listen gets the message; an older one is told to stop.
        app.lock().inbox.clear();
        let mut d = connect(port, "k app");
        let old = std::thread::spawn(move || call(&mut c, "talk", json!({})).1);
        until("first", || app.lock().listeners == 2);
        let new = std::thread::spawn(move || call(&mut d, "talk", json!({})).1);
        until("second", || app.lock().listeners == 3);
        app.lock().inbox.push("hi".into());
        assert!(new.join().unwrap().contains("hi"));
        // The first reply on this connection may be the cancelled call's.
        let _ = old.join().unwrap();
    }

    #[test]
    fn waiting_ends_by_itself() {
        let app = App::default();
        let id = json!(1);
        let conn = Conn { from_app: true, chatgpt: AtomicBool::new(false), era: AtomicU64::new(0), welcome: AtomicBool::new(true), running: Mutex::new(vec![id.clone()]), talks: Mutex::default(), quiet: AtomicU32::new(0) };
        let msg = json!({"id": 1, "params": {"arguments": {}}});
        for i in 1..=QUIET {
            let r = talk(&app, &conn, &msg, Duration::from_millis(1));
            assert_eq!(r.contains("Stop calling"), i == QUIET, "{i}: {r}");
        }
    }

    #[test]
    fn the_user_can_cut_in() {
        let app = App::default();
        app.lock().busy = true;
        let port = serve(app.clone(), "k".into()).unwrap();
        let mut c = connect(port, "k");
        for background in [false, true] {
            let start = Instant::now();
            let a = app.clone();
            let t = std::thread::spawn(move || {
                sleep(Duration::from_millis(200));
                a.lock().extra.push("the other way".into());
                a.spoke.store(true, Ordering::SeqCst);
            });
            let long = json!({"do": "wait", "ms": 8000, "risky": false});
            // Asked for or not: what takes long never keeps the model waiting.
            let mut said = call(&mut c, "act", json!({"background": background, "steps": [long, long]})).1;
            {
                // Either answer may be the one that carries it.
                said += &call(&mut c, "look", json!({"ms": 5000})).1;
            }
            t.join().unwrap();
            assert!(said.contains("user said something") && start.elapsed().as_secs() < 2, "{said} {:?}", start.elapsed());
            // It heard that, so the next steps run as usual.
            assert!(!app.spoke.load(Ordering::SeqCst) && app.lock().extra.is_empty());
            assert!(!call(&mut c, "act", json!({"steps": [{"do": "wait", "ms": 1, "risky": false}]})).1.contains("said something"));
        }
    }

    /// Holds a key in the "Reaction test" window and lets go when the user says something.
    #[test]
    #[ignore]
    fn a_held_key_is_let_go() {
        use windows::Win32::UI::WindowsAndMessaging::FindWindowW;
        use windows::core::w;
        screen::com();
        let app = App::default();
        app.lock().busy = true;
        let port = serve(app.clone(), "k".into()).unwrap();
        let mut c = connect(port, "k");
        app.lock().no_stops = true; // it does not know this window, so it would ask
        let win = unsafe { FindWindowW(None, w!("Reaction test")) }.expect("open the test window first");
        screen::activate(win);
        sleep(Duration::from_millis(400));
        let a = app.clone();
        let t = std::thread::spawn(move || {
            sleep(Duration::from_millis(1500));
            a.lock().extra.push("stop walking".into());
            a.spoke.store(true, Ordering::SeqCst);
        });
        call(&mut c, "act", json!({"steps": [{"do": "key", "keys": "2", "ms": 8000, "risky": false}]}));
        let (_, said) = call(&mut c, "look", json!({"ms": 5000}));
        t.join().unwrap();
        println!("{said}");
        assert!(said.contains("let go early"));
    }

    #[test]
    fn a_new_plan_replaces_the_running_one() {
        let app = App::default();
        app.lock().busy = true;
        let port = serve(app.clone(), "k".into()).unwrap();
        let mut c = connect(port, "k");
        let wait = |ms: u32| json!({"do": "wait", "ms": ms, "risky": false});
        let steps = |s: Value| json!({"background": true, "steps": s});
        let start = Instant::now();
        let t = call(&mut c, "act", json!({"steps": [wait(1), wait(9000)]})).1;
        assert!(t.contains("Started") && t.contains("step 2 of 2, wait for 9.0 s"), "{t}");
        // It can look while that goes on, and hears what was done.
        let t = call(&mut c, "look", json!({"ms": 100})).1;
        assert!(t.contains("1. Waited") && t.contains("still going on"), "{t}");
        // The new one starts at once.
        let (_, t) = call(&mut c, "act", steps(json!([wait(20)])));
        assert!(t.contains("All steps are done"), "{t}");
        assert!(!call(&mut c, "look", json!({})).1.contains("background"));
        // The background is not a target.
        let mut h = Hands { seen: Some(Picture { px: vec![255; 100 * 50 * 4], width: 100 }), ..Default::default() };
        let v = View { left: 0, top: 0, width: 100, height: 50, shown_w: 100, shown_h: 50 };
        let white = json!({"when": "appears", "like": [5, 5]});
        assert!(rule(&h, v, &white).err().unwrap().to_string().contains("#ffffff fills 100%"));
        h.seen.as_mut().unwrap().px[..4 * 100 * 40].fill(0);
        assert!(rule(&h, v, &json!({"when": "appears", "colour": "#ffffff"})).is_ok());
        // Ending it on purpose, with the turn, and with Stop.
        call(&mut c, "act", steps(json!([wait(9000)])));
        assert!(!call(&mut c, "look", json!({"stop": true})).1.contains("still going on"));
        call(&mut c, "act", steps(json!([wait(9000), wait(9000)])));
        app.turn.fetch_add(1, Ordering::SeqCst);
        assert!(call(&mut c, "look", json!({"ms": 3000})).1.contains("ended early"));
        call(&mut c, "act", steps(json!([wait(9000)])));
        app.halt();
        app.resume();
        assert!(call(&mut c, "look", json!({})).0);
        // Each start gets half a second to be done by then. The waits alone would take 45.
        assert!(start.elapsed().as_secs() < 8, "took {:?}", start.elapsed());
    }

    /// Hits red squares that pop up in a window called "Reaction test". It writes down how long each one was there.
    #[test]
    #[ignore]
    fn real_reactions() {
        use windows::Win32::UI::WindowsAndMessaging::FindWindowW;
        use windows::core::w;
        screen::dpi_aware();
        screen::com();
        pointer::start();
        let app = App::default();
        let port = serve(app.clone(), "t".into()).unwrap();
        let mut c = connect(port, "t");
        let win = unsafe { FindWindowW(None, w!("Reaction test")) }.expect("open the test window first");
        app.last_window.store(win.0 as isize, Ordering::SeqCst);
        screen::activate(win);
        sleep(Duration::from_millis(400));
        assert!(!call(&mut c, "look", json!({})).0);
        let hit = json!({"do": "click", "target": "red square", "risky": false});
        let (bad, t) = call(&mut c, "react", json!({"ms": 20000, "rules": [{"when": "appears", "colour": "#ff0000", "region": [0, 0, 700, 600], "times": 12, "steps": [hit]}]}));
        let mut t = t;
        while t.contains("still going on") {
            t = call(&mut c, "look", json!({"ms": 5000})).1;
        }
        println!("{t}");
        assert!(!bad && t.contains("Finished") && t.contains("fired 12 of 12"));
        // Only waiting, and a wrong rule.
        let (_, t) = call(&mut c, "react", json!({"ms": 300, "rules": [{"when": "appears", "colour": "#00ff00", "region": [0, 0, 700, 600]}]}));
        assert!(t.contains("time is up"), "{t}");
        assert!(call(&mut c, "react", json!({"rules": [{"when": "appears"}]})).0);
    }

    /// Clicks for real in the test window whose title is "Freefall test". Moves the mouse.
    /// The window's title lists what was pressed.
    #[test]
    #[ignore]
    fn real_clicks_in_the_test_window() {
        use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, GetWindowRect, HWND_TOPMOST, SW_RESTORE, SWP_NOSIZE, SWP_SHOWWINDOW, SetWindowPos, ShowWindow};
        use windows::core::w;
        screen::dpi_aware();
        screen::com();
        pointer::start();
        let app = App::default();
        let port = serve(app.clone(), "t".into()).unwrap();
        let mut c = connect(port, "t");
        let win = unsafe { FindWindowW(None, w!("Freefall test")) }.expect("open the test window first");
        app.last_window.store(win.0 as isize, Ordering::SeqCst);
        unsafe {
            let _ = ShowWindow(win, SW_RESTORE);
            let flags = SWP_NOSIZE | SWP_SHOWWINDOW;
            SetWindowPos(win, Some(HWND_TOPMOST), 700, 300, 0, 0, flags).unwrap();
        }
        sleep(Duration::from_millis(600));
        let mut r = RECT::default();
        unsafe { GetWindowRect(win, &mut r) }.unwrap();
        let all = screen::monitors();
        let m = all.iter().position(|m| r.left >= m.left && r.left < m.right && r.top >= m.top && r.top < m.bottom).unwrap();
        assert!(!call(&mut c, "look", json!({"monitor": m})).0);
        let v = View::new(all[m]);
        let at = |fx: f64, fy: f64| {
            let (x, y) = (r.left as f64 + (r.right - r.left) as f64 * fx, r.top as f64 + (r.bottom - r.top) as f64 * fy);
            let p = POINT { x: x as i32, y: y as i32 };
            let top = screen::window_at(p);
            assert_eq!(top, win, "covered at {p:?} by {:?}, window at {r:?}", screen::control_at(p));
            ((x - v.left as f64) * v.shown_w as f64 / v.width as f64, (y - v.top as f64) * v.shown_h as f64 / v.height as f64)
        };
        let click = |p: (f64, f64)| json!({"do": "click", "x": p.0, "y": p.1, "target": "a button", "risky": false});
        let (hello, send, text, pass) = (at(0.25, 0.30), at(0.75, 0.30), at(0.5, 0.55), at(0.5, 0.80));

        // Harmless: runs without a question.
        let (_, t) = call(&mut c, "act", json!({"steps": [click(hello), click(text), {"do": "type", "text": "h\u{e9}llo", "risky": false}]}));
        println!("{t}");
        assert!(!t.contains("NOT DONE"), "{t}");
        assert_eq!(screen::title(win), "Freefall test|hello|text=h\u{e9}llo");

        // Risky: waits, although Claude said it was not risky.
        for (yes, title) in [(false, "Freefall test|hello|text=h\u{e9}llo"), (true, "Freefall test|hello|text=h\u{e9}llo|SEND")] {
            let a = app.clone();
            let title_before = screen::title(win);
            let t = std::thread::spawn(move || {
                let start = Instant::now();
                while a.lock().pending.is_none() {
                    if start.elapsed().as_secs() > 6 {
                        return ("no question was asked".into(), String::new());
                    }
                    sleep(Duration::from_millis(20));
                }
                sleep(Duration::from_millis(500));
                let what = a.lock().pending.as_ref().unwrap().what.clone();
                let title_waiting = screen::title(HWND(a.last_window.load(Ordering::SeqCst) as *mut _));
                a.answer(yes);
                (what, title_waiting)
            });
            let (_, out) = call(&mut c, "act", json!({"steps": [click(send)]}));
            let (what, waiting) = t.join().unwrap();
            println!("asked: {what} -> {out}");
            assert!(what.contains("Send"));
            assert_eq!(waiting, title_before, "nothing may happen before the answer");
            assert_eq!(screen::title(win), title);
        }

        // Passwords are refused.
        let secret = json!({"steps": [click(pass), {"do": "type", "text": "x", "risky": false}]});
        let (_, mut t) = call(&mut c, "act", secret.clone());
        if t.contains("the screen changed just before the click") {
            // Nothing was done. Try again, as the model would.
            t = call(&mut c, "act", secret).1;
        }
        println!("{t}");
        assert!(t.contains("password box"), "{t}");

        // The user's mouse stays where it was, and a click by the user makes Claude look again.
        let mine = POINT { x: r.left - 40, y: r.top + 20 };
        screen::move_to(mine).unwrap();
        let (_, t) = call(&mut c, "act", json!({"steps": [click(hello)]}));
        assert!(!t.contains("NOT DONE"), "{t}");
        let now = screen::cursor();
        println!("mouse was at {mine:?}, now {now:?}");
        assert!((now.x - mine.x).abs() < 200 && (now.y - mine.y).abs() < 200, "the mouse was not given back");
        app.user_clicked.store(true, Ordering::SeqCst);
        let (_, t) = call(&mut c, "act", json!({"steps": [click(hello)]}));
        assert!(t.contains("user clicked"), "{t}");
    }

    #[test]
    fn a_search_shows_in_the_panel_until_the_answer() {
        let app = App::default();
        let port = serve(app.clone(), "k".into()).unwrap();
        let mut c = connect(port, "k app");
        assert_eq!(call(&mut c, "searching", json!({"for": "tallest\ntower"})).1, "Shown.");
        assert_eq!(app.lock().lookup.as_ref().unwrap().0, "tallesttower");
        app.log(Who::Claude, "Burj Khalifa");
        assert!(app.lock().lookup.is_none());
    }

    /// Puts the test window on the main monitor, with a window of the user's in front.
    fn ready(win: HWND) {
        use windows::Win32::UI::WindowsAndMessaging::*;
        let m = screen::monitors()[0];
        unsafe { SetWindowPos(win, None, m.left + 200, m.top + 150, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE) }.unwrap();
        if screen::foreground() == win {
            let other = quiet::windows().into_iter().map(|w| w.0).find(|w| *w != win).expect("no other window is open");
            screen::may_activate();
            screen::activate(other);
        }
        sleep(Duration::from_millis(300));
    }

    /// Needs the test window. Works in it while it is below everything else.
    #[test]
    #[ignore = "needs the test window"]
    fn works_behind_the_users_windows() {
        use windows::Win32::UI::WindowsAndMessaging::*;
        use windows::core::w;
        screen::dpi_aware();
        screen::com();
        let app = App::default();
        let port = serve(app.clone(), "t".into()).unwrap();
        let mut c = connect(port, "t");
        app.lock().alongside = true;
        let win = unsafe { FindWindowW(None, w!("Freefall test")) }.expect("open the test window first");
        ready(win);
        unsafe { SetWindowPos(win, Some(HWND_BOTTOM), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE) }.unwrap();
        sleep(Duration::from_millis(300));
        let user = screen::foreground();
        assert_ne!(user, win);
        // Without a look it does not know where a key would go.
        let (_, t) = call(&mut c, "act", json!({"steps": [{"do": "key", "keys": "f24", "risky": false}]}));
        assert!(t.contains("look first"), "{t}");
        let (bad, t) = call(&mut c, "look", json!({"window": "freefall TEST"}));
        assert!(!bad && t.contains("Freefall test"), "{t}");
        let mut r = RECT::default();
        unsafe { GetWindowRect(win, &mut r) }.unwrap();
        let v = View::new(r);
        let at = |fx: f64, fy: f64| (v.shown_w as f64 * fx, v.shown_h as f64 * fy);
        println!("covered: {}", screen::window_at(v.to_screen(at(0.5, 0.55).0, at(0.5, 0.55).1).unwrap()) != win);
        let click = |p: (f64, f64)| json!({"do": "click", "x": p.0, "y": p.1, "target": "a button", "risky": false});
        let write = |t: &str| json!({"do": "type", "text": t, "risky": false});
        let (hello, send, text, pass) = (at(0.25, 0.30), at(0.75, 0.30), at(0.5, 0.55), at(0.5, 0.80));
        let start = Instant::now();
        let (_, t) = call(&mut c, "act", json!({"steps": [click(hello), click(text), write("h\u{e9}llo")]}));
        println!("{t}\n{:?}", start.elapsed());
        assert!(!t.contains("NOT DONE"), "{t}");
        assert_eq!(screen::title(win), "Freefall test|hello|text=h\u{e9}llo");
        // Risky ones still ask, and a password box stays off limits.
        let a = app.clone();
        let asked = std::thread::spawn(move || {
            until("question", || a.lock().pending.is_some());
            a.answer(false);
        });
        assert!(call(&mut c, "act", json!({"steps": [click(send)]})).1.contains("did not allow"));
        asked.join().unwrap();
        let (_, t) = call(&mut c, "act", json!({"steps": [click(pass), write("x")]}));
        assert!(t.contains("password"), "{t}");
        assert!(call(&mut c, "act", json!({"steps": [{"do": "key", "keys": "ctrl+s", "risky": false}]})).1.contains("does not work behind"));
        assert!(call(&mut c, "act", json!({"steps": [{"do": "drag", "x": 1, "y": 1, "to_x": 5, "to_y": 5, "risky": false}]})).1.contains("does not work behind"));
        assert_eq!(screen::title(win), "Freefall test|hello|text=h\u{e9}llo");
        println!("front unchanged: {}", screen::foreground() == user);
        assert_ne!(screen::foreground(), win);
        // Switched off, a step must not land on whatever is there now.
        app.lock().alongside = false;
        assert!(call(&mut c, "act", json!({"steps": [click(hello)]})).1.contains("switched off"));
    }

    /// Needs the test window. The user keeps their mouse, their window and their clicks.
    #[test]
    #[ignore = "needs the test window"]
    fn works_beside_the_user() {
        use windows::Win32::UI::WindowsAndMessaging::*;
        use windows::core::w;
        screen::dpi_aware();
        screen::com();
        let app = App::default();
        let port = serve(app.clone(), "t".into()).unwrap();
        let mut c = connect(port, "t");
        app.lock().alongside = true;
        let win = unsafe { FindWindowW(None, w!("Freefall test")) }.expect("open the test window first");
        ready(win);
        let level = |l: HWND| unsafe { SetWindowPos(win, Some(l), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE) }.unwrap();
        level(HWND_TOPMOST);
        sleep(Duration::from_millis(300));
        let (_, t) = call(&mut c, "look", json!({}));
        assert!(t.contains("does not stop you"), "{t}");
        let mut r = RECT::default();
        unsafe { GetWindowRect(win, &mut r) }.unwrap();
        let v = View::new(screen::monitors()[0]);
        let scale = v.shown_w as f64 / v.width as f64;
        let at = |fx: f64, fy: f64| (((r.left - v.left) as f64 + (r.right - r.left) as f64 * fx) * scale, ((r.top - v.top) as f64 + (r.bottom - r.top) as f64 * fy) * scale);
        let click = |p: (f64, f64)| json!({"do": "click", "x": p.0, "y": p.1, "target": "a button", "risky": false});
        let write = |t: &str| json!({"do": "type", "text": t, "risky": false});
        let (hello, send, text, pass) = (at(0.25, 0.30), at(0.75, 0.30), at(0.5, 0.55), at(0.5, 0.80));
        let used = || screen::TIMES.load(Ordering::Relaxed);
        let sent = used();
        screen::BUSY.store(true, Ordering::Relaxed);
        // The user clicks all the time, which used to stop it.
        let (a, end) = (app.clone(), Arc::new(AtomicBool::new(false)));
        let e = end.clone();
        let user = std::thread::spawn(move || {
            while !e.load(Ordering::SeqCst) {
                a.user_clicked.store(true, Ordering::SeqCst);
                sleep(Duration::from_millis(3));
            }
        });
        let start = Instant::now();
        let (_, t) = call(&mut c, "act", json!({"steps": [click(hello), click(text), write("one")]}));
        println!("{t}\n{:?}", start.elapsed());
        assert!(!t.contains("NOT DONE"), "{t}");
        assert_eq!(screen::title(win), "Freefall test|hello|text=one");
        // The user puts their windows over it.
        let before = quiet::shown();
        level(HWND_NOTOPMOST);
        level(HWND_BOTTOM);
        sleep(Duration::from_millis(200));
        // This act belongs to the screenshot from before, where the window was on top.
        let p = v.to_screen(text.0, text.1).unwrap();
        println!("covered now: {}", screen::window_at(p) != win);
        // Checked first, so that nothing is ever sent to a window of the user's.
        assert!(before.at(p).unwrap().0 == win, "it would go to {}", screen::title(before.at(p).unwrap().0));
        let (_, t) = call(&mut c, "act", json!({"steps": [click(text), write(" two")]}));
        println!("{t}");
        assert!(screen::title(win).ends_with("text=one two"), "{} {t}", screen::title(win));
        // Not one real click or key, and nothing taken to the front.
        assert_eq!(used(), sent);
        assert_ne!(screen::foreground(), win);
        level(HWND_TOPMOST);
        sleep(Duration::from_millis(200));
        call(&mut c, "look", json!({}));
        // Risky ones still ask, and a password box stays off limits.
        let a = app.clone();
        let asked = std::thread::spawn(move || {
            until("question", || a.lock().pending.is_some());
            a.answer(false);
        });
        assert!(call(&mut c, "act", json!({"steps": [click(send)]})).1.contains("did not allow"));
        asked.join().unwrap();
        assert!(call(&mut c, "act", json!({"steps": [click(pass), write("x")]})).1.contains("password"));
        // With the real mouse, when it asks for that. Not in the middle of what the user does.
        if std::env::var_os("PARAGLIDE_REAL").is_some() {
            let mine = screen::cursor();
            let mut step = click(hello);
            step["real"] = json!(true);
            let (_, t) = call(&mut c, "act", json!({"steps": [step]}));
            println!("{t}\nmouse {mine:?}, then {:?}", screen::cursor());
            assert!(!t.contains("NOT DONE") && used() != sent, "{t}");
        }
        // Stop still stops.
        end.store(true, Ordering::SeqCst);
        user.join().unwrap();
        app.halt();
        assert!(call(&mut c, "act", json!({"steps": [click(hello)]})).0);
    }

    #[test]
    #[ignore = "draws on the real screen for a moment"]
    fn draws_on_the_real_screen() {
        use windows::Win32::UI::WindowsAndMessaging::*;
        use windows::core::w;
        screen::dpi_aware();
        screen::com();
        draw::start();
        let app = App::default();
        let port = serve(app.clone(), "t".into()).unwrap();
        let mut c = connect(port, "t");
        let square = json!({"shapes": [{"shape": "box", "points": [[300, 300], [500, 400]], "fill": true}], "seconds": 60});
        assert!(call(&mut c, "draw", square.clone()).1.contains("look first"));
        call(&mut c, "look", json!({}));
        let front = screen::foreground();
        let p = View::new(screen::monitors()[0]).to_screen(400.0, 350.0).unwrap();
        let below = screen::window_at(p);
        let start = Instant::now();
        let (bad, t) = call(&mut c, "draw", square);
        println!("answered after {:?}: {t}", start.elapsed());
        assert!(!bad);
        sleep(Duration::from_millis(1200));
        let win = unsafe { FindWindowW(None, w!("Paraglide drawing")) }.unwrap();
        assert!(unsafe { IsWindowVisible(win) }.as_bool() && draw::showing());
        // Clicks go to what is below, and the user keeps their window.
        assert!(!screen::is_ours(screen::window_at(p)));
        println!("same below: {}, same in front: {}", below == screen::window_at(p), front == screen::foreground());
        app.halt();
        assert!(!draw::showing());
        until("fade", || !unsafe { IsWindowVisible(win) }.as_bool());
    }
}
