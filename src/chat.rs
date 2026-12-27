//! Sends messages to whichever chat is open in the Claude app or the ChatGPT app, by typing them into its message box.

use crate::brain::Brain;
use crate::screen;
use crate::shared::{App, Who};
use anyhow::{Context, Result, ensure};
use std::sync::atomic::Ordering;
use std::thread::sleep;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, Interface};

/// The chat that is open in the app.
struct Open {
    window: HWND,
    text_box: IUIAutomationElement,
    /// Its address, which is different for every chat.
    address: String,
}

fn windows_of(brain: Brain) -> Vec<HWND> {
    unsafe extern "system" fn each(w: HWND, list: LPARAM) -> BOOL {
        let list = unsafe { &mut *(list.0 as *mut Vec<HWND>) };
        if unsafe { IsWindowVisible(w) }.as_bool() && screen::class(w) == "Chrome_WidgetWin_1" {
            list.push(w);
        }
        true.into()
    }
    // In front first.
    let mut list = vec![];
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut list as *mut _ as isize));
    }
    let name = brain.name().to_lowercase();
    list.retain(|w| screen::process_name(*w).to_lowercase() == name);
    list
}

/// The app only describes its contents to Windows once something has asked for them.
fn wake(w: HWND) {
    unsafe extern "system" fn each(w: HWND, _: LPARAM) -> BOOL {
        const CLIENT: isize = -4;
        for what in [CLIENT, 1] {
            unsafe { SendMessageTimeoutW(w, WM_GETOBJECT, WPARAM(0), LPARAM(what), SMTO_ABORTIFHUNG, 300, None) };
        }
        true.into()
    }
    unsafe {
        // A minimized app may not describe its contents at all.
        if IsIconic(w).as_bool() {
            let _ = ShowWindow(w, SW_SHOWNOACTIVATE);
        }
        let _ = each(w, LPARAM(0));
        let _ = EnumChildWindows(Some(w), Some(each), LPARAM(0));
    }
}

fn value(e: &IUIAutomationElement) -> String {
    unsafe { e.GetCurrentPattern(UIA_ValuePatternId) }
        .and_then(|p| p.cast::<IUIAutomationValuePattern>())
        .and_then(|p| unsafe { p.CurrentValue() })
        .map(|s| String::from_utf16_lossy(&s))
        .unwrap_or_default()
}

/// What is written in the box, without the marks an empty box has.
fn written(e: &IUIAutomationElement) -> String {
    value(e).replace(['\u{fffc}', '\u{200b}', '\u{feff}'], "").trim().to_string()
}

fn look_in(uia: &IUIAutomation, window: HWND) -> Result<Open> {
    unsafe {
        let is = |kind: UIA_CONTROLTYPE_ID| uia.CreatePropertyCondition(UIA_ControlTypePropertyId, &VARIANT::from(kind.0));
        let all = uia.CreateOrCondition(&is(UIA_DocumentControlTypeId)?, &is(UIA_EditControlTypeId)?)?;
        let found = uia.ElementFromHandle(window)?.FindAll(TreeScope_Descendants, &all)?;
        let (mut address, mut text_box) = (String::new(), None);
        for i in 0..found.Length()? {
            let e = found.GetElement(i)?;
            let kind = e.CurrentControlType()?;
            if kind == UIA_DocumentControlTypeId && address.is_empty() {
                address = value(&e).split(['?', '#']).next().unwrap_or("").to_string();
                // In the ChatGPT app every chat has the same address, but not the same title.
                if !address.starts_with("http") {
                    address = format!("{address}#{}", String::from_utf16_lossy(&e.CurrentName()?));
                }
            }
            if kind == UIA_EditControlTypeId && String::from_utf16_lossy(&e.CurrentClassName()?).contains("ProseMirror") {
                // With chats side by side, take the one being used.
                let used = e.CurrentHasKeyboardFocus().is_ok_and(|b| b.as_bool());
                if used || text_box.is_none() {
                    text_box = Some(e);
                }
            }
        }
        Ok(Open { window, text_box: text_box.context("no message box")?, address })
    }
}

/// Opens the ChatGPT app. It only describes its chats to other programs when started like this.
fn open_chatgpt() -> Result<()> {
    use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
    use windows::Win32::UI::Shell::{AO_NONE, ApplicationActivationManager, IApplicationActivationManager};
    use windows::core::w;
    let opener: IApplicationActivationManager = unsafe { CoCreateInstance(&ApplicationActivationManager, None, CLSCTX_ALL) }?;
    unsafe { opener.ActivateApplication(w!("OpenAI.Codex_2p2nqsd0c76g0!App"), w!("--force-renderer-accessibility"), AO_NONE) }.context("The ChatGPT app is not installed")?;
    Ok(())
}

fn find(brain: Brain, mut patience: Duration) -> Result<Open> {
    let (mut list, name) = (windows_of(brain), brain.name());
    if list.is_empty() && brain == Brain::ChatGpt && patience.as_secs() >= 3 {
        open_chatgpt()?;
        patience = Duration::from_secs(20);
        let start = Instant::now();
        while list.is_empty() && start.elapsed() < patience {
            sleep(Duration::from_millis(300));
            list = windows_of(brain);
        }
    }
    ensure!(!list.is_empty(), "The {name} app is not open. Open it, pick a chat, then try again");
    let uia = screen::automation()?;
    let start = Instant::now();
    loop {
        for w in &list {
            if let Ok(c) = look_in(&uia, *w) {
                return Ok(c);
            }
        }
        ensure!(start.elapsed() < patience || brain != Brain::ChatGpt, "I can't see a chat in the ChatGPT app. Open one. If one is open, quit the ChatGPT app (File > Exit) and send this again. I'll open it so that I can use it");
        ensure!(start.elapsed() < patience, "I can't see a chat in the {name} app. Open one, then try again");
        list.iter().for_each(|w| wake(*w));
        sleep(Duration::from_millis(250));
    }
}

/// The address of the open chat.
pub fn address(brain: Brain) -> Option<String> {
    screen::com();
    find(brain, Duration::from_millis(1500)).ok().map(|c| c.address)
}

fn message(text: &str) -> String {
    // The space at the end closes any list the box opens for / or @.
    format!("Use Paraglide: {} ", text.split_whitespace().collect::<Vec<_>>().join(" "))
}

fn write(app: &App, c: &Open, text: &str) -> Result<()> {
    ensure!(written(&c.text_box).is_empty(), "There is an unfinished message in that chat. Send or clear it first");
    unsafe {
        if IsIconic(c.window).as_bool() {
            let _ = ShowWindow(c.window, SW_RESTORE);
        }
    }
    screen::may_activate();
    screen::activate(c.window);
    unsafe { c.text_box.SetFocus() }?;
    let ready = || screen::foreground() == c.window && unsafe { c.text_box.CurrentHasKeyboardFocus() }.is_ok_and(|b| b.as_bool());
    let start = Instant::now();
    while !ready() {
        ensure!(start.elapsed().as_millis() < 1500, "I could not get to the message box in the app");
        sleep(Duration::from_millis(30));
    }
    screen::type_text(&message(text), || app.stopped() || screen::foreground() != c.window).context("The message was not finished")?;
    // The box can be a moment behind.
    let want = message(text).trim().to_string();
    let start = Instant::now();
    while written(&c.text_box) != want {
        ensure!(start.elapsed().as_millis() < 1500, "The message did not arrive as written, so I did not send it");
        sleep(Duration::from_millis(30));
    }
    ensure!(ready(), "You switched away, so I did not send the message");
    Ok(())
}

fn is_named(address: &str) -> bool {
    address.split('/').any(|s| s.len() >= 36 && s.matches('-').count() >= 4)
}

/// Types the message into the open chat and sends it.
fn post(app: &App, c: &Open, text: &str) -> Result<()> {
    // Not while Claude is clicking somewhere.
    let _turn = app.acting.lock().unwrap_or_else(|e| e.into_inner());
    let before = screen::foreground();
    app.injecting.store(true, Ordering::SeqCst);
    let done = write(app, c, text).and_then(|_| {
        {
            let mut s = app.lock();
            // The chat that was listening until now lets go.
            s.listener = None;
            s.gap = None;
            s.linked = None;
            s.posted = Some(c.address.clone());
        }
        screen::key("enter")?;
        let start = Instant::now();
        while !written(&c.text_box).is_empty() {
            ensure!(start.elapsed().as_secs() < 3, "The message is written, but the app did not send it. Press Enter there");
            sleep(Duration::from_millis(50));
        }
        Ok(())
    });
    app.injecting.store(false, Ordering::SeqCst);
    if done.is_err() {
        app.lock().posted = None;
    }
    if before != c.window && !before.is_invalid() && !screen::is_ours(before) {
        screen::activate(before);
    }
    done
}

/// Whether the open chat is the one already taking messages here.
fn is_linked(linked: Option<&str>, open: Option<&str>, active: bool) -> bool {
    match (linked, open) {
        _ if !active => false,
        (Some(l), Some(o)) => l == o,
        // The chat can't be seen, so stay with the one that listens.
        (_, None) => true,
        (None, Some(_)) => false,
    }
}

fn send(app: &App, text: &str) -> Result<()> {
    let brain = app.lock().brain;
    let found = find(brain, Duration::from_secs(3));
    let active = |app: &App| {
        let s = app.lock();
        s.listener.is_some() || s.app_active() || s.gap.is_some_and(|t| t.elapsed().as_secs() < 20)
    };
    let linked = app.lock().linked.clone();
    // Whatever it is doing, such as holding a key, ends now.
    app.spoke.store(app.app_active(), Ordering::SeqCst);
    if is_linked(linked.as_deref(), found.as_ref().ok().map(|c| c.address.as_str()), active(app)) {
        app.lock().inbox.push(text.into());
        // Claude may have ended without listening again. Then the message goes into the chat instead.
        loop {
            sleep(Duration::from_millis(200));
            let mut s = app.lock();
            if !s.inbox.iter().any(|t| t == text) {
                return Ok(());
            }
            let idle = s.listener.is_none() && s.pending.is_none() && s.app_used.is_none_or(|t| t.elapsed().as_secs() >= 25) && s.gap.is_none_or(|t| t.elapsed().as_secs() >= 20);
            if idle {
                s.inbox.retain(|t| t != text);
                break;
            }
        }
    }
    let c = found.or_else(|_| find(brain, Duration::from_secs(3)))?;
    app.status("Sending");
    app.resume();
    post(app, &c, text)?;
    app.spoke.store(false, Ordering::SeqCst);
    app.lock().app_used = Some(Instant::now());
    app.lock().app_turn = true;
    app.status("Thinking");
    // A new chat gets its address after the first message.
    if !is_named(&c.address) {
        for _ in 0..20 {
            sleep(Duration::from_millis(250));
            if let Ok(now) = look_in(&screen::automation()?, c.window)
                && (is_named(&now.address) || (brain == Brain::ChatGpt && now.address != c.address))
            {
                let s = &mut *app.lock();
                for a in [&mut s.posted, &mut s.linked] {
                    if a.as_deref() == Some(&c.address) {
                        *a = Some(now.address.clone());
                    }
                }
                break;
            }
        }
    }
    Ok(())
}

/// Sends what the user typed or said to the open chat, without holding up the panel.
pub fn deliver(app: &App, text: &str) {
    let (app, text) = (app.clone(), text.to_string());
    std::thread::spawn(move || {
        screen::com();
        if let Err(e) = send(&app, &text) {
            app.log(Who::Note, format!("{e:#}."));
            let mut s = app.lock();
            // Nothing is lost: it goes back in the box.
            if s.draft.is_empty() {
                s.draft = text;
            }
            s.status = "Ready".into();
        }
        app.repaint();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_the_open_chat() {
        assert!(is_linked(Some("a"), Some("a"), true));
        assert!(!is_linked(Some("a"), Some("b"), true));
        assert!(!is_linked(Some("a"), Some("a"), false));
        assert!(!is_linked(None, Some("b"), true));
        assert!(is_linked(Some("a"), None, true));
        assert!(is_named("https://claude.ai/epitaxy/local_00000000-0000-4000-8000-000000000000"));
        assert!(!is_named("https://claude.ai/new"));
        assert_eq!(message(" /clear\nall "), "Use Paraglide: /clear all ");
    }

    /// Writes in the open chat, without sending, and clears it again.
    #[test]
    #[ignore = "types in the Claude app, or in the ChatGPT app with PARAGLIDE_CHAT=ChatGPT"]
    fn writes_in_the_open_chat() {
        screen::com();
        let app = App::default();
        let start = Instant::now();
        let brain = std::env::var("PARAGLIDE_CHAT").ok().and_then(|n| Brain::from_name(&n)).unwrap_or_default();
        let c = find(brain, Duration::from_secs(6)).unwrap();
        println!("found {} in {:?}", c.address, start.elapsed());
        let before = screen::foreground();
        let start = Instant::now();
        let done = write(&app, &c, "test, not sent");
        println!("written in {:?}: {done:?} {:?}", start.elapsed(), written(&c.text_box));
        if done.is_ok() {
            // Another one is refused.
            assert!(write(&app, &c, "again").is_err());
            screen::key("ctrl+a").unwrap();
            screen::key("backspace").unwrap();
            sleep(Duration::from_millis(300));
        }
        let left = written(&c.text_box);
        screen::activate(before);
        done.unwrap();
        assert_eq!(left, "");
    }
}
