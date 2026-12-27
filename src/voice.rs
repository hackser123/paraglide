//! Free speech recognition. Whisper is used when it is installed (see whisper.rs).
//! Otherwise this uses what comes with Windows.
//!
//! The good recognizer is the one behind Win+H. It needs "Online speech recognition"
//! turned on in Windows settings. Without it, the older offline one is used.

use crate::shared::{App, Who};
use anyhow::{Context, Result};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use windows::Foundation::{TimeSpan, TypedEventHandler};
use windows::Media::SpeechRecognition::{SpeechRecognizerState, *};
use windows::Win32::Media::Speech::*;
use windows::Win32::System::Com::*;
use windows::core::{HSTRING, Interface, PCWSTR, PWSTR, w};

#[derive(Debug, PartialEq)]
pub enum Heard {
    Yes,
    No,
    Stop,
    Say(String),
}

/// Sorts out what was said. While a question is open, only a clear phrase counts as yes.
pub fn understand(text: &str, question_open: bool) -> Option<Heard> {
    let t = text.trim();
    let plain: String = t.to_lowercase().chars().filter(|c| c.is_alphanumeric() || *c == ' ').collect();
    let plain = plain.trim();
    if plain.is_empty() {
        return None;
    }
    if matches!(plain, "stop" | "stop it" | "stop now" | "stop stop") {
        return Some(Heard::Stop);
    }
    if question_open {
        return match plain {
            "allow" | "allow it" | "approve" | "yes allow it" | "yes do it" | "yes go ahead" => Some(Heard::Yes),
            "no" | "dismiss" | "deny" | "dont" | "dont do it" | "no dont" | "cancel" => Some(Heard::No),
            // Anything else is not an answer. Keep it as a message, and keep waiting.
            _ => Some(Heard::Say(t.into())),
        };
    }
    Some(Heard::Say(t.into()))
}

/// True while a reply is read aloud, so the microphone does not take it for the user.
pub static SPEAKING: AtomicBool = AtomicBool::new(false);
static SPEECH: AtomicU64 = AtomicU64::new(0);

/// Reads text aloud with the Windows voice. A newer call, or `hush`, cuts it off.
pub fn speak(text: String) {
    let turn = SPEECH.fetch_add(1, Ordering::SeqCst) + 1;
    std::thread::spawn(move || {
        crate::screen::com();
        let say = || -> windows::core::Result<()> {
            unsafe {
                let v: ISpVoice = CoCreateInstance(&SpVoice, None, CLSCTX_INPROC_SERVER)?;
                crate::sound::route(&v);
                SPEAKING.store(true, Ordering::SeqCst);
                v.Speak(&HSTRING::from(text), (SPF_ASYNC.0 | SPF_IS_NOT_XML.0) as u32, None)?;
                loop {
                    std::thread::sleep(std::time::Duration::from_millis(60));
                    let mut now = SPVOICESTATUS::default();
                    v.GetStatus(&mut now, std::ptr::null_mut())?;
                    if SPEECH.load(Ordering::SeqCst) != turn || now.dwRunningState == SPRS_DONE.0 as u32 {
                        break;
                    }
                }
                Ok(())
            }
        };
        let _ = say();
        if SPEECH.load(Ordering::SeqCst) == turn {
            // The end of the sentence can still be in the microphone.
            std::thread::sleep(std::time::Duration::from_millis(500));
            SPEAKING.store(false, Ordering::SeqCst);
        }
    });
}
pub fn hush() {
    SPEECH.fetch_add(1, Ordering::SeqCst);
    SPEAKING.store(false, Ordering::SeqCst);
}

/// Each time listening is switched on or off this goes up, which ends older listeners.
static RUN: AtomicU64 = AtomicU64::new(0);

pub fn off(app: &App) {
    RUN.fetch_add(1, Ordering::SeqCst);
    let mut s = app.lock();
    s.listening = false;
    s.level = 0.0;
    // What was said just before muting is still being worked out.
    if !crate::whisper::unfinished() {
        s.heard.clear();
    }
}

/// `held`: for as long as a key is held. All that is said becomes one message.
pub fn on(app: App, out: Sender<String>, held: bool) {
    let run = RUN.fetch_add(1, Ordering::SeqCst) + 1;
    app.lock().listening = true;
    std::thread::spawn(move || {
        crate::screen::com();
        let live = || RUN.load(Ordering::SeqCst) == run;
        if crate::whisper::installed() {
            match crate::whisper::listen(&app, &out, &live, held) {
                Ok(()) => return,
                Err(e) if live() => app.log(Who::Note, format!("{e:#}. Using Windows dictation instead.")),
                Err(_) => return,
            }
        }
        if let Err(e) = online(&app, &out, &live, held) {
            if !live() {
                return;
            }
            let why = if e.downcast_ref::<windows::core::Error>().is_some_and(|e| e.code().0 as u32 == 0x8004_5509) {
                "Online speech recognition is off in Windows settings (Privacy & security > Speech)".to_string()
            } else {
                format!("Windows dictation did not start ({e:#})")
            };
            app.log(
                Who::Note,
                format!("{why}. Using the older offline recognizer, which mishears more, so check the text before you send it."),
            );
            app.lock().unsure = true;
            if let Err(e) = offline(None, &out, &live) {
                app.log(Who::Note, format!("Voice is not available: {e:#}"));
            }
        }
        if live() {
            off(&app);
            app.repaint();
        }
    });
}

fn online(app: &App, out: &Sender<String>, live: &dyn Fn() -> bool, held: bool) -> Result<()> {
    let r = SpeechRecognizer::new()?;
    let topic = SpeechRecognitionTopicConstraint::Create(SpeechRecognitionScenario::Dictation, &HSTRING::from("dictation"))?;
    r.Constraints()?.Append(&topic)?;
    // Otherwise Windows stops after five quiet seconds, and misses words while it starts again.
    let hour = TimeSpan { duration: 3600 * 10_000_000 };
    r.Timeouts()?.SetInitialSilenceTimeout(hour)?;
    r.Timeouts()?.SetBabbleTimeout(TimeSpan { duration: 0 })?;
    r.CompileConstraintsAsync()?.join()?;
    app.lock().unsure = false;
    let heard_any = Arc::new(AtomicBool::new(false));
    let session = r.ContinuousRecognitionSession()?;
    session.SetAutoStopSilenceTimeout(hour)?;

    let tx = out.clone();
    session.ResultGenerated(&TypedEventHandler::<_, SpeechContinuousRecognitionResultGeneratedEventArgs>::new(move |_, a| {
        if let Some(a) = a.as_ref() {
            let res = a.Result()?;
            if cfg!(test) {
                println!("result {:?} {:?}", res.Confidence(), String::from_utf16_lossy(&res.Text()?));
            }
            if matches!(res.Confidence()?, SpeechRecognitionConfidence::High | SpeechRecognitionConfidence::Medium) {
                let _ = tx.send(String::from_utf16_lossy(&res.Text()?));
            }
        }
        Ok(())
    }))?;
    let (a2, any) = (app.clone(), heard_any.clone());
    r.HypothesisGenerated(&TypedEventHandler::<_, SpeechRecognitionHypothesisGeneratedEventArgs>::new(move |_, a| {
        if let Some(a) = a.as_ref() {
            any.store(true, Ordering::SeqCst);
            a2.lock().heard = String::from_utf16_lossy(&a.Hypothesis()?.Text()?);
            a2.repaint();
        }
        Ok(())
    }))?;
    session.Completed(&TypedEventHandler::<_, SpeechContinuousRecognitionCompletedEventArgs>::new(move |_, a| {
        if cfg!(test) && let Some(a) = a.as_ref() {
            println!("ended: {:?}", a.Status());
        }
        Ok(())
    }))?;
    session.StartAsync()?.join()?;
    let (start, mut told) = (std::time::Instant::now(), false);
    while live() {
        std::thread::sleep(std::time::Duration::from_millis(100));
        if !told && start.elapsed().as_secs() >= 12 && !heard_any.load(Ordering::SeqCst) {
            told = true;
            app.log(Who::Note, format!("I haven't heard any words yet. Windows is using \"{}\". If that's the wrong one, change it in Settings > System > Sound > Input.", microphone()));
        }
        // Windows ends the session now and then. Start it again.
        if r.State()? == SpeechRecognizerState::Idle && live() {
            #[cfg(test)]
            println!("restarted after {:?}", start.elapsed());
            session.StartAsync()?.join()?;
        }
    }
    // After push to talk, what was said still counts.
    let _ = if held { session.StopAsync() } else { session.CancelAsync() }.and_then(|a| a.join());
    Ok(())
}

/// The name of the microphone Windows uses. Windows cuts it at 31 letters.
fn microphone() -> String {
    use windows::Win32::Media::Audio::{WAVEINCAPSW, waveInGetDevCapsW};
    let mut c = WAVEINCAPSW::default();
    unsafe { waveInGetDevCapsW(0, &mut c, size_of::<WAVEINCAPSW>() as u32) };
    let name = c.szPname;
    let end = name.iter().position(|c| *c == 0).unwrap_or(name.len());
    String::from_utf16_lossy(&name[..end])
}

/// The offline recognizer. Reads the microphone, or a WAV file in tests.
fn offline(wav: Option<&str>, out: &Sender<String>, live: &dyn Fn() -> bool) -> Result<()> {
    const RECOGNITION: u64 = 38;
    const END_STREAM: u64 = 34;
    const FLAG_CHECK: u64 = (1 << 30) | (1 << 33);
    unsafe {
        let rec: ISpRecognizer = CoCreateInstance(&SpInprocRecognizer, None, CLSCTX_INPROC_SERVER)?;
        if let Some(path) = wav {
            let s: ISpStream = CoCreateInstance(&SpStream, None, CLSCTX_INPROC_SERVER)?;
            s.BindToFile(&HSTRING::from(path), SPFM_OPEN_READONLY, None, None, 0)?;
            rec.SetInput(&s, true)?;
        } else {
            let cat: ISpObjectTokenCategory = CoCreateInstance(&SpObjectTokenCategory, None, CLSCTX_INPROC_SERVER)?;
            cat.SetId(w!("HKEY_LOCAL_MACHINE\\SOFTWARE\\Microsoft\\Speech\\AudioInput"), false)?;
            let id = cat.GetDefaultTokenId().context("no microphone found")?;
            let token: ISpObjectToken = CoCreateInstance(&SpObjectToken, None, CLSCTX_INPROC_SERVER)?;
            token.SetId(None, PCWSTR(id.0), false)?;
            CoTaskMemFree(Some(id.0 as *const _));
            rec.SetInput(&token, true)?;
        }
        let ctx = rec.CreateRecoContext()?;
        ctx.SetNotifyWin32Event()?;
        let interest = (1 << RECOGNITION) | (1 << END_STREAM) | FLAG_CHECK;
        ctx.SetInterest(interest, interest)?;
        let g = ctx.CreateGrammar(1)?;
        g.LoadDictation(None, SPLO_STATIC)?;
        g.SetDictationState(SPRS_ACTIVE)?;
        while live() {
            let _ = ctx.WaitForNotifyEvent(100);
            loop {
                let (mut ev, mut n) = (SPEVENT::default(), 0);
                ctx.GetEvents(1, &mut ev, &mut n)?;
                if n == 0 {
                    break;
                }
                match (ev._bitfield as u32 & 0xffff) as u64 {
                    RECOGNITION if ev.lParam.0 != 0 => {
                        // The event hands us ownership of the result.
                        let res = ISpRecoResult::from_raw(ev.lParam.0 as *mut _);
                        let mut p = PWSTR::null();
                        res.GetText(u32::MAX, u32::MAX, true, &mut p, None)?;
                        if !p.is_null() {
                            let _ = out.send(p.to_string().unwrap_or_default());
                            CoTaskMemFree(Some(p.0 as *const _));
                        }
                    }
                    END_STREAM if wav.is_some() => return Ok(()),
                    _ => {}
                }
            }
        }
        g.SetDictationState(SPRS_INACTIVE)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_clear_words_approve() {
        assert_eq!(understand("Yes, do it.", true), Some(Heard::Yes));
        assert_eq!(understand("Allow", true), Some(Heard::Yes));
        assert_eq!(understand("No.", true), Some(Heard::No));
        assert_eq!(understand("Stop!", true), Some(Heard::Stop));
        for t in ["yes", "I would not allow it", "do not approve", "okay so what is it"] {
            assert!(matches!(understand(t, true), Some(Heard::Say(_))), "{t}");
        }
        assert_eq!(understand("allow it", false), Some(Heard::Say("allow it".into())));
        assert_eq!(understand(" ... ", false), None);
    }

    /// Needs PARAGLIDE_WAV, a recording of someone speaking.
    #[test]
    #[ignore]
    fn offline_recognizer_hears_a_recording() {
        crate::screen::com();
        let (tx, rx) = std::sync::mpsc::channel();
        let start = std::time::Instant::now();
        offline(Some(&std::env::var("PARAGLIDE_WAV").unwrap()), &tx, &|| start.elapsed().as_secs() < 30).unwrap();
        let text = rx.try_iter().collect::<Vec<_>>().join(" ");
        println!("heard: {text}");
        assert!(text.to_lowercase().contains("computer"), "{text}");
    }

    /// Listens to the real microphone for a while. Say something to see it work.
    #[test]
    #[ignore = "uses the real microphone"]
    fn online_recognizer_keeps_listening() {
        crate::screen::com();
        let app = App::default();
        app.lock().unsure = true;
        let (tx, rx) = std::sync::mpsc::channel();
        let start = std::time::Instant::now();
        online(&app, &tx, &|| start.elapsed().as_secs() < 14, false).unwrap();
        println!("heard: {:?}", rx.try_iter().collect::<Vec<_>>());
        println!("notes: {:?}", app.lock().log.iter().map(|(_, t)| t).collect::<Vec<_>>());
        assert!(!app.lock().unsure);
    }

    #[test]
    #[ignore = "makes a sound"]
    fn speaks_to_the_end() {
        let start = std::time::Instant::now();
        speak("Paraglide can speak to the end of a sentence.".into());
        std::thread::sleep(std::time::Duration::from_millis(1500));
        assert!(SPEAKING.load(Ordering::SeqCst), "cut off");
        while SPEAKING.load(Ordering::SeqCst) && start.elapsed().as_secs() < 10 {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        println!("spoke for {:?}", start.elapsed());
        assert!(start.elapsed().as_secs() < 10);
    }
}
