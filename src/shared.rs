//! State shared between the window, the agent, the voice thread and the tools.

use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq)]
pub enum Who {
    You,
    Claude,
    Action,
    Note,
}

pub struct Pending {
    pub what: String,
    pub why: String,
    pub reply: Sender<bool>,
}

#[derive(Default)]
pub struct State {
    pub log: Vec<(Who, String)>,
    /// The bubble on screen, and when it appeared.
    pub caption: Option<(Who, String, Instant)>,
    /// What is being looked up on the web, and the sites that were found.
    pub lookup: Option<(String, String)>,
    pub status: String,
    pub pending: Option<Pending>,
    pub draft: String,
    pub heard: String,
    pub listening: bool,
    /// How loud the microphone is now, from 0 to 1.
    pub level: f32,
    pub busy: bool,
    /// When the Claude app last used the tools.
    pub app_used: Option<Instant>,
    /// The Claude app is answering a message typed here.
    pub app_turn: bool,
    /// Messages typed here go to a chat in the Claude app.
    pub via_app: bool,
    pub inbox: Vec<String>,
    /// Which model messages go to.
    pub brain: crate::brain::Brain,
    /// The models of `brain` to pick from: what they are called, and what to show.
    pub models: Vec<(String, String)>,
    /// What the user added while ChatGPT or Ollama was working.
    pub extra: Vec<String>,
    /// An effort level the chat in the Claude app has not been told yet.
    pub new_effort: Option<&'static str>,
    /// Speed mode: every model thinks as little as it can.
    pub quick: bool,
    /// Which chat is waiting for messages. The newest one wins.
    pub listener: Option<u64>,
    pub listeners: u64,
    /// The address of the chat that takes messages now, and which connection it uses.
    pub linked: Option<String>,
    pub linked_by: usize,
    /// The chat a message was just typed into. The next one to listen is that chat.
    pub posted: Option<String>,
    /// When the last wait ended with no message. Claude calls again a moment later.
    pub gap: Option<Instant>,
    pub need_login: bool,
    /// The program for `brain` is not installed.
    pub missing: bool,
    pub ask_everything: bool,
    /// The user lets every Claude chat use the computer without asking first. Only the panel can set this.
    pub always_welcome: bool,
    /// The user switched off the stops for risky steps. Only the panel can set this.
    pub no_stops: bool,
    /// The user uses the computer as well, so work in a window behind theirs.
    pub alongside: bool,
    pub auto_send: bool,
    /// The offline recognizer is in use. It mishears, so its text waits in the box.
    pub unsure: bool,
    /// Shortcuts pressed anywhere in Windows.
    pub toggle_window: bool,
    /// Paraglide was opened again, so bring this one up.
    pub show: bool,
    pub toggle_voice: bool,
    /// Held down to talk. None: push to talk is off.
    pub talk_keys: Vec<u16>,
    /// The user is choosing new keys for that.
    pub picking: bool,
    /// Set by the tools when the panel covers the spot Claude wants to click.
    pub move_away: Option<(i32, i32)>,
}

impl State {
    pub fn app_active(&self) -> bool {
        // It can think for a while between steps when it is answering a message.
        let limit = if self.app_turn { 180 } else { 25 };
        self.app_used.is_some_and(|t| t.elapsed() < Duration::from_secs(limit))
    }
}

#[derive(Default)]
pub struct Shared {
    state: Mutex<State>,
    pub stop: AtomicBool,
    /// Goes up with every Stop. Tool calls from before it are refused for good.
    pub era: AtomicU64,
    /// Goes up when a turn of the model is over. What it left running then ends.
    pub turn: AtomicU64,
    /// The user said something that the model has not heard yet. What is running lets go at once.
    pub spoke: AtomicBool,
    /// The push to talk keys are down.
    pub held: AtomicBool,
    /// Held while a tool call runs.
    pub acting: Mutex<()>,
    pub ctx: OnceLock<eframe::egui::Context>,
    /// The last window in front that is not ours, so typing goes back to it.
    pub last_window: AtomicIsize,
    /// The user clicked in another app since Claude's last step.
    pub user_clicked: AtomicBool,
    /// True while we press keys, or click, so it is not taken for the user.
    pub injecting: AtomicBool,
}

pub type App = Arc<Shared>;

/// "**[Spain won](https://...)**" becomes "Spain won". The panel shows and reads out plain text.
fn without_links(t: &str) -> String {
    let (mut out, mut rest) = (String::new(), t);
    while let Some(i) = rest.find("](http") {
        let Some(end) = rest[i..].find(')') else { break };
        let from = rest[..i].rfind('[').unwrap_or(i);
        out += &rest[..from];
        out += rest[from..i].trim_start_matches('[');
        rest = &rest[i + end + 1..];
    }
    (out + rest).replace("**", "")
}

#[cfg(test)]
#[test]
fn links_become_plain_text() {
    assert_eq!(without_links("**[Spain won](https://a.b/c)**, 1-0. [x] (y)"), "Spain won, 1-0. [x] (y)");
    assert_eq!(without_links("a [b](http://c"), "a [b](http://c");
}

impl Shared {
    pub fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub fn repaint(&self) {
        if let Some(c) = self.ctx.get() {
            c.request_repaint();
        }
    }
    pub fn log(&self, who: Who, text: impl Into<String>) {
        let text = if who == Who::Claude { without_links(&text.into()) } else { text.into() };
        let mut s = self.lock();
        if who == Who::Claude {
            s.lookup = None;
        }
        if who != Who::Action {
            s.caption = Some((who, text.clone(), Instant::now()));
        }
        s.log.push((who, text));
        drop(s);
        self.repaint();
    }
    /// Shows what is being looked up. `sites` are added once they are known.
    pub fn looking_up(&self, what: &str, sites: &str) {
        let what = what.trim();
        {
            let mut s = self.lock();
            s.lookup = (!what.is_empty()).then(|| (what.into(), sites.into()));
        }
        self.status("Looking it up");
    }
    pub fn status(&self, text: impl Into<String>) {
        self.lock().status = text.into();
        self.repaint();
    }
    /// True while the Claude app is working through us.
    pub fn app_active(&self) -> bool {
        self.lock().app_active()
    }
    pub fn stopped(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }
    /// Allows actions again, once anything still running has noticed the stop.
    pub fn resume(&self) {
        if self.stopped() {
            drop(self.acting.lock());
            self.stop.store(false, Ordering::SeqCst);
        }
    }
    /// Stops everything at once. A waiting question counts as "no".
    pub fn halt(&self) {
        crate::draw::clear();
        self.stop.store(true, Ordering::SeqCst);
        self.era.fetch_add(1, Ordering::SeqCst);
        let mut s = self.lock();
        s.pending = None;
        s.app_used = None;
        s.app_turn = false;
        drop(s);
        self.repaint();
    }
    pub fn answer(&self, yes: bool) {
        if let Some(p) = self.lock().pending.take() {
            let _ = p.reply.send(yes);
        }
        self.repaint();
    }
    /// Blocks until the user answers. There is no timeout that means "yes".
    pub fn ask(&self, what: &str, why: &str) -> bool {
        let (reply, rx) = channel();
        self.lock().pending = Some(Pending { what: what.into(), why: why.into(), reply });
        self.status("Waiting for your OK");
        if let Some(c) = self.ctx.get() {
            c.send_viewport_cmd(eframe::egui::ViewportCommand::RequestUserAttention(
                eframe::egui::UserAttentionType::Informational,
            ));
        }
        let yes = loop {
            if self.stopped() {
                break false;
            }
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(v) => break v,
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break false,
            }
        };
        self.lock().pending = None;
        self.status(if yes { "Working" } else { "Not allowed" });
        yes && !self.stopped()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask_then(f: impl FnOnce(&App)) -> bool {
        let app = App::default();
        let a = app.clone();
        let t = std::thread::spawn(move || a.ask("click Send", "risky"));
        while app.lock().pending.is_none() {
            std::thread::sleep(Duration::from_millis(5));
        }
        f(&app);
        t.join().unwrap()
    }

    #[test]
    fn answers() {
        assert!(ask_then(|a| a.answer(true)));
        assert!(!ask_then(|a| a.answer(false)));
        assert!(!ask_then(|a| a.halt()));
    }
}
