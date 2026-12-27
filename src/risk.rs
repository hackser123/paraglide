//! Decides which actions must stop and wait for the user.
//!
//! This runs in the app, not in the model, so Claude cannot skip it. Claude can
//! only make it stricter, by flagging an action as risky itself.

/// What Windows says about the control an action would hit.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Control {
    pub name: String,
    pub kind: Kind,
    pub window: String,
    pub process: String,
    pub password: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Kind {
    Button,
    Link,
    MenuItem,
    CheckBox,
    Edit,
    ComboBox,
    Document,
    ListItem,
    Tab,
    Text,
    #[default]
    Other,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Verdict {
    Go,
    Ask(String),
    Refuse(String),
}

const RISKY: &[&str] = &[
    // reaches other people
    "send", "submit", "post", "publish", "tweet", "reply", "share", "invite", "call", "join", "upload",
    // money
    "buy", "purchase", "order", "pay", "checkout", "check out", "subscribe", "donate", "transfer", "withdraw",
    "deposit", "bid", "sell", "trade", "bet", "book", "reserve",
    // loses something
    "delete", "remove", "erase", "discard", "trash", "recycle", "empty", "clear", "overwrite", "replace", "reset",
    "format", "don't save", "revert", "unsubscribe", "cancel subscription", "leave",
    // changes the computer or an account
    "install", "uninstall", "run", "download", "update now", "shut down", "restart", "sign out", "log out", "sign in",
    "log in", "login", "sign up", "register", "create account", "turn off", "turn on", "enable", "disable", "block",
    // gives consent
    "allow", "accept", "agree", "authorize", "authorise", "grant", "approve", "confirm", "yes", "ok", "trust",
    // code hosting
    "merge", "deploy", "push",
];

const TERMINALS: &[&str] =
    &["windowsterminal", "cmd", "powershell", "pwsh", "conhost", "openconsole", "mintty", "powershell_ise", "regedit"];
const EDITORS: &[&str] = &["notepad", "winword", "wordpad", "soffice.bin", "obsidian", "onenote"];

fn risky_word(text: &str) -> Option<&'static str> {
    let clean: String = text
        .to_lowercase()
        .replace('\u{2019}', "'")
        .chars()
        .map(|c| if c.is_alphanumeric() || c == '\'' { c } else { ' ' })
        .collect();
    let padded = format!(" {} ", clean.split_whitespace().collect::<Vec<_>>().join(" "));
    RISKY.iter().copied().find(|w| padded.contains(&format!(" {w} ")))
}

fn is_terminal(c: &Control) -> bool {
    TERMINALS.contains(&c.process.as_str()) || (c.process == "explorer" && c.window == "Run")
}

fn flagged(claude_says_risky: bool, why: &str) -> Option<Verdict> {
    claude_says_risky.then(|| {
        Verdict::Ask(if why.is_empty() { "Claude flagged this as risky".into() } else { format!("Claude flagged this: {why}") })
    })
}

/// `target` is Claude's own description of what it is clicking.
pub fn click(c: &Control, target: &str, claude_says_risky: bool, why: &str) -> Verdict {
    if let Some(v) = flagged(claude_says_risky, why) {
        return v;
    }
    // Putting the cursor in a text box does nothing by itself.
    if matches!(c.kind, Kind::Edit | Kind::ComboBox) {
        return Verdict::Go;
    }
    // Headlines and file names can contain any word, so long names only count on real controls.
    let is_control = matches!(c.kind, Kind::Button | Kind::MenuItem | Kind::CheckBox);
    let short = c.name.split_whitespace().count() <= 5;
    if c.kind != Kind::Document && (is_control || short) {
        if let Some(w) = risky_word(&c.name) {
            return Verdict::Ask(format!("the control is labelled \"{}\" (matches \"{w}\")", clip(&c.name, 80)));
        }
    }
    if let Some(w) = risky_word(target) {
        return Verdict::Ask(format!("Claude describes it as \"{}\" (matches \"{w}\")", clip(target, 80)));
    }
    if is_control && c.name.trim().is_empty() && target.trim().is_empty() {
        return Verdict::Ask("nothing says what this button does".into());
    }
    Verdict::Go
}

pub fn typing(c: &Control, text: &str, claude_says_risky: bool, why: &str) -> Verdict {
    if c.password {
        return Verdict::Refuse("This is a password box. Ask the user to type the password themselves.".into());
    }
    if is_terminal(c) {
        return Verdict::Ask("this types into a command line".into());
    }
    if let Some(v) = flagged(claude_says_risky, why) {
        return v;
    }
    if text.contains(['\n', '\r']) {
        return enter(c);
    }
    Verdict::Go
}

/// Enter often means "send" or "submit", so it is only free where it clearly is not.
fn enter(c: &Control) -> Verdict {
    if is_terminal(c) {
        return Verdict::Ask("Enter would run a command".into());
    }
    let name = c.name.to_lowercase();
    let lookup = ["search", "address", "url", "find"].iter().any(|w| name.contains(w));
    if (matches!(c.kind, Kind::Edit | Kind::ComboBox) && lookup) || c.process == "searchhost" {
        return Verdict::Go;
    }
    if EDITORS.contains(&c.process.as_str()) && matches!(c.kind, Kind::Edit | Kind::Document) {
        return Verdict::Go;
    }
    Verdict::Ask("Enter may send or submit this".into())
}

/// Only shortcuts known to be harmless go through. Everything else asks.
pub fn key(c: &Control, combo: &str, claude_says_risky: bool, why: &str) -> Verdict {
    if let Some(v) = flagged(claude_says_risky, why) {
        return v;
    }
    let combo = combo.to_lowercase().replace(' ', "");
    let editing = matches!(c.kind, Kind::Edit | Kind::ComboBox) || EDITORS.contains(&c.process.as_str());
    const SAFE: &[&str] = &[
        "tab", "shift+tab", "esc", "up", "down", "left", "right", "home", "end", "pageup", "pagedown", "f5", "f11", "win",
        "ctrl+a", "ctrl+c", "ctrl+f", "ctrl+l", "ctrl+t", "ctrl+n", "ctrl+s", "ctrl+z", "ctrl+y", "ctrl+b", "ctrl+i",
        "ctrl+u", "ctrl+tab", "ctrl+shift+tab", "ctrl+home", "ctrl+end", "ctrl+left", "ctrl+right", "ctrl+shift+left",
        "ctrl+shift+right", "shift+left", "shift+right", "shift+up", "shift+down", "shift+home", "shift+end", "alt+tab",
        "alt+left", "alt+right", "win+d", "win+e", "win+s", "win+left", "win+right", "win+up", "win+down",
    ];
    if is_terminal(c) && !matches!(combo.as_str(), "ctrl+a" | "esc" | "win" | "alt+tab" | "win+d") {
        return Verdict::Ask(format!("this presses {combo} in a command line"));
    }
    match combo.as_str() {
        "enter" => enter(c),
        "space" if editing => Verdict::Go,
        "space" => match click(c, "", false, "") {
            Verdict::Go if matches!(c.kind, Kind::Button | Kind::CheckBox | Kind::MenuItem) => {
                Verdict::Ask(format!("Space would press \"{}\"", clip(&c.name, 80)))
            }
            v => v,
        },
        "backspace" | "delete" | "ctrl+v" | "ctrl+x" | "ctrl+backspace" if editing => Verdict::Go,
        k if SAFE.contains(&k) => Verdict::Go,
        k => Verdict::Ask(format!("{k} is not on the list of harmless keys")),
    }
}

/// Holding keys is how you walk in a game. Only there, and only the keys for moving, looking and using things.
pub fn hold(c: &Control, combo: &str, claude_says_risky: bool, why: &str) -> Verdict {
    const MOVES: &[&str] = &["w", "a", "s", "d", "e", "space", "shift", "up", "down", "left", "right"];
    let game = c.process == "robloxplayerbeta" && !matches!(c.kind, Kind::Edit | Kind::ComboBox);
    if game && combo.to_lowercase().replace(' ', "").split('+').all(|k| MOVES.contains(&k)) {
        return flagged(claude_says_risky, why).unwrap_or(Verdict::Go);
    }
    key(c, combo, claude_says_risky, why)
}

pub fn url(u: &str, claude_says_risky: bool, why: &str) -> Verdict {
    let Some(rest) = u.strip_prefix("https://").or_else(|| u.strip_prefix("http://")) else {
        return Verdict::Refuse("Only http and https links can be opened.".into());
    };
    if u.chars().any(|c| c.is_whitespace() || c.is_control() || c == '"') {
        return Verdict::Refuse("That is not a valid link.".into());
    }
    if let Some(v) = flagged(claude_says_risky, why) {
        return v;
    }
    let host = rest.split(['/', '?', '#']).next().unwrap_or("").to_lowercase();
    let search = ["www.google.com", "www.bing.com", "duckduckgo.com", "www.youtube.com"].contains(&host.as_str());
    // A query string can carry private data to a site, or trigger something there.
    if rest.contains('?') && !search {
        return Verdict::Ask(format!("the link sends extra data to {host}"));
    }
    Verdict::Go
}

pub fn clip(s: &str, n: usize) -> String {
    if s.chars().count() <= n { s.to_string() } else { s.chars().take(n).collect::<String>() + "..." }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(name: &str, kind: Kind, process: &str) -> Control {
        Control { name: name.into(), kind, process: process.into(), ..Default::default() }
    }
    fn asks(v: Verdict) -> bool {
        matches!(v, Verdict::Ask(_))
    }

    #[test]
    fn risky_buttons_ask() {
        for n in ["Send", "Place order", "Delete", "Don\u{2019}t save", "Buy now", "Accept all", "OK", "Sign in", "Send (Ctrl+Enter)"] {
            assert!(asks(click(&c(n, Kind::Button, "chrome"), "", false, "")), "{n}");
        }
    }

    #[test]
    fn harmless_clicks_go() {
        for (n, k) in [
            ("Back", Kind::Button),
            ("Bookmarks", Kind::Button), // whole words only
            ("Sender settings", Kind::Tab),
            ("How to buy a house in a difficult market", Kind::Link),
            ("Post title", Kind::Edit),
        ] {
            assert_eq!(click(&c(n, k, "chrome"), "", false, ""), Verdict::Go, "{n}");
        }
    }

    #[test]
    fn unlabelled_control_uses_claudes_description() {
        assert!(asks(click(&c("", Kind::Other, "game"), "Buy button", false, "")));
        assert!(asks(click(&c("", Kind::Button, "game"), "", false, "")));
        assert_eq!(click(&c("", Kind::Other, "game"), "map", false, ""), Verdict::Go);
    }

    #[test]
    fn claude_cannot_talk_the_rules_down() {
        assert!(asks(click(&c("Delete", Kind::Button, "x"), "harmless icon", false, "")));
        assert!(asks(click(&c("Back", Kind::Button, "x"), "", true, "")));
    }

    #[test]
    fn passwords_are_refused_and_terminals_ask() {
        let p = Control { password: true, kind: Kind::Edit, ..Default::default() };
        assert!(matches!(typing(&p, "x", false, ""), Verdict::Refuse(_)));
        assert!(asks(typing(&c("", Kind::Edit, "windowsterminal"), "dir", false, "")));
        let run = Control { window: "Run".into(), process: "explorer".into(), kind: Kind::Edit, ..Default::default() };
        assert!(asks(typing(&run, "cmd", false, "")));
    }

    #[test]
    fn enter_depends_on_where() {
        assert_eq!(key(&c("Address and search bar", Kind::Edit, "chrome"), "enter", false, ""), Verdict::Go);
        assert_eq!(key(&c("Text editor", Kind::Document, "notepad"), "Enter", false, ""), Verdict::Go);
        assert!(asks(key(&c("Message Bob", Kind::Edit, "discord"), "enter", false, "")));
        assert!(asks(typing(&c("Message Bob", Kind::Edit, "discord"), "hi\n", false, "")));
        assert_eq!(typing(&c("Message Bob", Kind::Edit, "discord"), "hi", false, ""), Verdict::Go);
    }

    #[test]
    fn unknown_shortcuts_ask() {
        for k in ["alt+f4", "ctrl+enter", "win+r", "shift+delete", "delete", "alt+s"] {
            assert!(asks(key(&c("file.txt", Kind::ListItem, "explorer"), k, false, "")), "{k}");
        }
        assert_eq!(key(&c("", Kind::Other, "chrome"), "ctrl+t", false, ""), Verdict::Go);
        let game = c("Roblox", Kind::Other, "robloxplayerbeta");
        assert_eq!(hold(&game, "W+Space", false, ""), Verdict::Go);
        assert!(asks(hold(&game, "w", true, "buys")));
        assert!(asks(hold(&game, "w+enter", false, "")));
        assert!(asks(hold(&c("file.txt", Kind::ListItem, "explorer"), "d", false, "")));
    }

    #[test]
    fn links() {
        assert_eq!(url("https://example.com/a", false, ""), Verdict::Go);
        assert!(asks(url("https://evil.test/?d=secret", false, "")));
        assert!(matches!(url("file:///c:/x.exe", false, ""), Verdict::Refuse(_)));
    }
}
