//! `paraglide --bridge`: how Claude Code and the Claude app reach the tools, over stdin and stdout.

use crate::tools::{basics, envelope, failure};
use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// In the user's own folder, not AppData, because Windows gives the Claude app a private AppData.
fn link_file() -> PathBuf {
    PathBuf::from(std::env::var_os("USERPROFILE").unwrap_or_default()).join(".paraglide-link.json")
}

/// Tells bridges where the running Paraglide is.
pub fn announce(port: u16, token: &str) {
    let _ = std::fs::write(link_file(), json!({"port": port, "token": token}).to_string());
}

fn find_running() -> Option<TcpStream> {
    let v: Value = serde_json::from_slice(&std::fs::read(link_file()).ok()?).ok()?;
    let mut s = TcpStream::connect(("127.0.0.1", v["port"].as_u64()? as u16)).ok()?;
    writeln!(s, "{} app", v["token"].as_str()?).ok()?;
    // Another program may have the port of a Paraglide that has closed. Only ours answers.
    s.set_read_timeout(Some(Duration::from_secs(3))).ok()?;
    writeln!(s, "{}", json!({"jsonrpc": "2.0", "id": 0, "method": "ping"})).ok()?;
    let mut line = String::new();
    BufReader::new(s.try_clone().ok()?).read_line(&mut line).ok()?;
    s.set_read_timeout(None).ok()?;
    line.contains("result").then_some(s)
}

/// True if this is the only Paraglide. Otherwise the one already open is brought up.
pub fn only_one() -> bool {
    use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
    use windows::Win32::System::Threading::CreateMutexW;
    // Windows keeps this name taken until the program ends, even if it crashes.
    let taken = unsafe {
        let made = CreateMutexW(None, false, windows::core::w!("Local\\Paraglide is open"));
        made.is_ok() && GetLastError() == ERROR_ALREADY_EXISTS
    };
    if taken && let Some(mut s) = find_running() {
        let _ = writeln!(s, "{}", json!({"jsonrpc": "2.0", "method": "paraglide/show"}));
        std::thread::sleep(Duration::from_millis(200));
    }
    !taken
}

fn find_or_open() -> Result<TcpStream> {
    if let Some(s) = find_running() {
        return Ok(s);
    }
    // Opened by Explorer, so it is a normal app that stays open when the Claude app closes.
    std::process::Command::new("explorer.exe").arg(std::env::current_exe()?).spawn()?;
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(20) {
        std::thread::sleep(Duration::from_millis(400));
        if let Some(s) = find_running() {
            return Ok(s);
        }
    }
    anyhow::bail!("Paraglide did not open. Ask the user to open Paraglide.exe, then try again.")
}

fn say(line: &str) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

pub fn bridge() -> Result<()> {
    match std::env::var("PARAGLIDE_PORT") {
        Ok(port) => for_claude_code(port.parse()?),
        Err(_) => for_claude_app(),
    }
}

fn for_claude_code(port: u16) -> Result<()> {
    let mut to = TcpStream::connect(("127.0.0.1", port))?;
    writeln!(to, "{}", std::env::var("PARAGLIDE_TOKEN")?)?;
    let from = to.try_clone()?;
    std::thread::spawn(move || {
        for line in std::io::stdin().lines().map_while(Result::ok) {
            if writeln!(to, "{line}").is_err() {
                break;
            }
        }
        std::process::exit(0);
    });
    for line in BufReader::new(from).lines() {
        say(&line?);
    }
    Ok(())
}

/// Lists the tools by itself. Paraglide is only opened once Claude uses one.
fn for_claude_app() -> Result<()> {
    let mut link: Option<Link> = None;
    let waiting: Arc<Mutex<Vec<Value>>> = Arc::default();
    let mut client = Value::Null;
    for line in std::io::stdin().lines() {
        let line = line?;
        let Ok(msg) = serde_json::from_str::<Value>(&line) else { continue };
        let id = msg.get("id").cloned();
        if msg["method"] == "notifications/cancelled" {
            if let Some((s, _)) = &mut link {
                let _ = writeln!(s, "{line}");
            }
            continue;
        }
        let Some(id) = id else { continue };
        if msg["method"] == "initialize" {
            client = msg["params"]["clientInfo"]["name"].clone();
        }
        if msg["method"] != "tools/call" {
            say(&envelope(id, basics(&msg)).to_string());
            continue;
        }
        waiting.lock().unwrap().push(id.clone());
        let sent = link.as_mut().is_some_and(|(s, open)| open.load(Ordering::SeqCst) && writeln!(s, "{line}").is_ok());
        if !sent && let Err(e) = open(&mut link, &waiting, &client, &line) {
            waiting.lock().unwrap().retain(|w| *w != id);
            say(&envelope(id, Some(failure(format!("{e:#}")))).to_string());
        }
    }
    Ok(())
}

/// The connection, and whether Paraglide is still at the other end.
type Link = (TcpStream, Arc<AtomicBool>);

fn open(link: &mut Option<Link>, waiting: &Arc<Mutex<Vec<Value>>>, client: &Value, line: &str) -> Result<()> {
    let mut s = find_or_open()?;
    let alive = Arc::new(AtomicBool::new(true));
    let (from, waiting, a) = (s.try_clone()?, waiting.clone(), alive.clone());
    std::thread::spawn(move || {
        for line in BufReader::new(from).lines().map_while(Result::ok) {
            if let Ok(v) = serde_json::from_str::<Value>(&line) {
                waiting.lock().unwrap().retain(|w| *w != v["id"]);
            }
            say(&line);
        }
        a.store(false, Ordering::SeqCst);
        // Paraglide was closed. Answer what is still open, so Claude is not left waiting.
        for id in waiting.lock().unwrap().drain(..) {
            say(&envelope(id, Some(failure("Paraglide was closed.".into()))).to_string());
        }
    });
    writeln!(s, "{}", json!({"jsonrpc": "2.0", "method": "paraglide/client", "params": {"name": client}}))?;
    writeln!(s, "{line}").context("lost the connection to Paraglide")?;
    // If Paraglide closes, the next call opens it again.
    *link = Some((s, alive));
    Ok(())
}
