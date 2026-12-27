//! Speech recognition on this computer, with Whisper. No sound leaves it.
//!
//! The program and the voice model are in %USERPROFILE%\.paraglide-voice.

use crate::shared::{App, Who};
use crate::voice::{Heard, SPEAKING, understand};
use anyhow::{Context, Result, bail, ensure};
use std::ffi::c_void;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::sleep;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::JobObjects::*;

const RATE: usize = 16_000;
/// 20 ms of sound.
const FRAME: usize = RATE / 50;

fn folder() -> PathBuf {
    PathBuf::from(std::env::var_os("USERPROFILE").unwrap_or_default()).join(".paraglide-voice")
}
fn program() -> PathBuf {
    folder().join("program").join("Release").join("whisper-server.exe")
}
fn model() -> PathBuf {
    // The fast one, or the slower and more accurate one if only that is there.
    let fast = folder().join("base.en.bin");
    if fast.is_file() { fast } else { folder().join("small.en.bin") }
}
pub fn installed() -> bool {
    program().is_file() && model().is_file()
}

/// The running recognizer. It ends together with Paraglide, even after a crash.
struct Server {
    child: Child,
    job: HANDLE,
    port: u16,
    path: String,
}
// The handle is only closed once, in drop.
unsafe impl Send for Server {}

impl Server {
    fn start() -> Result<Server> {
        const NO_WINDOW: u32 = 0x0800_0000;
        let port = TcpListener::bind("127.0.0.1:0")?.local_addr()?.port();
        let path = format!("/{:x}", std::process::id() as u64 * 7919 + port as u64);
        let threads = std::thread::available_parallelism().map_or(4, |n| n.get() / 2).clamp(2, 8);
        let child = Command::new(program())
            .args(["--host", "127.0.0.1", "--port", &port.to_string(), "--inference-path", &path])
            .args(["--threads", &threads.to_string(), "--language", "en", "--suppress-nst", "--model"])
            .arg(model())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(NO_WINDOW)
            .spawn()
            .context("could not start the voice program")?;
        let job = unsafe {
            let job = CreateJobObjectW(None, None)?;
            let mut limit = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limit.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let _ = SetInformationJobObject(job, JobObjectExtendedLimitInformation, &limit as *const _ as *const c_void, size_of_val(&limit) as u32);
            let _ = AssignProcessToJobObject(job, HANDLE(child.as_raw_handle()));
            job
        };
        let mut s = Server { child, job, port, path };
        let start = Instant::now();
        while TcpStream::connect(("127.0.0.1", port)).is_err() {
            ensure!(s.child.try_wait()?.is_none(), "the voice program closed by itself");
            ensure!(start.elapsed().as_secs() < 30, "the voice program took too long to start");
            sleep(Duration::from_millis(100));
        }
        Ok(s)
    }

    fn text(&self, sound: &[f32]) -> Result<String> {
        let wav = wav(sound);
        // Looking only at as much time as there is sound makes short sentences much faster.
        let context = (sound.len() * 50 / RATE + 100).min(1500);
        let mut body = vec![];
        for (name, value) in [("response_format", "json"), ("temperature", "0"), ("audio_ctx", &context.to_string())] {
            write!(body, "--paraglide\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n")?;
        }
        write!(body, "--paraglide\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.wav\"\r\nContent-Type: audio/wav\r\n\r\n")?;
        body.extend(wav);
        write!(body, "\r\n--paraglide--\r\n")?;
        let mut c = TcpStream::connect(("127.0.0.1", self.port))?;
        c.set_read_timeout(Some(Duration::from_secs(40)))?;
        write!(
            c,
            "POST {} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\nContent-Type: multipart/form-data; boundary=paraglide\r\nContent-Length: {}\r\n\r\n",
            self.path,
            body.len()
        )?;
        c.write_all(&body)?;
        let mut answer = vec![];
        c.read_to_end(&mut answer)?;
        let answer = String::from_utf8_lossy(&answer);
        let (head, body) = answer.split_once("\r\n\r\n").context("no answer from the voice program")?;
        ensure!(head.starts_with("HTTP/1.1 200"), "the voice program answered {}", head.lines().next().unwrap_or(""));
        let v: serde_json::Value = serde_json::from_str(body.trim())?;
        Ok(clean(v["text"].as_str().context("no text in the answer")?))
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = unsafe { CloseHandle(self.job) };
    }
}

fn wav(sound: &[f32]) -> Vec<u8> {
    let size = sound.len() as u32 * 2;
    let mut w = Vec::with_capacity(44 + size as usize);
    w.extend(b"RIFF");
    w.extend((36 + size).to_le_bytes());
    w.extend(b"WAVEfmt ");
    w.extend(16u32.to_le_bytes());
    w.extend(1u16.to_le_bytes());
    w.extend(1u16.to_le_bytes());
    w.extend((RATE as u32).to_le_bytes());
    w.extend((RATE as u32 * 2).to_le_bytes());
    w.extend(2u16.to_le_bytes());
    w.extend(16u16.to_le_bytes());
    w.extend(b"data");
    w.extend(size.to_le_bytes());
    // Quiet microphones are made louder.
    let peak = sound.iter().fold(0f32, |a, b| a.max(b.abs()));
    let gain = (0.6 / peak.max(0.001)).clamp(1.0, 40.0);
    w.extend(sound.iter().flat_map(|v| ((v * gain).clamp(-1.0, 1.0) * 32767.0).round().to_le_bytes_i16()));
    w
}
trait I16 {
    fn to_le_bytes_i16(self) -> [u8; 2];
}
impl I16 for f32 {
    fn to_le_bytes_i16(self) -> [u8; 2] {
        (self as i16).to_le_bytes()
    }
}

/// Removes notes such as [BLANK_AUDIO] or (music), and what Whisper makes up from noise.
fn clean(text: &str) -> String {
    let (mut out, mut depth) = (String::new(), 0);
    for c in text.chars() {
        match c {
            '[' | '(' | '*' if depth == 0 => depth = 1,
            ']' | ')' | '*' => depth = 0,
            _ if depth == 0 => out.push(c),
            _ => {}
        }
    }
    let out = out.split_whitespace().collect::<Vec<_>>().join(" ");
    let plain: String = out.to_lowercase().chars().filter(|c| c.is_alphanumeric() || *c == ' ').collect();
    if matches!(plain.trim(), "" | "you" | "thank you" | "thanks for watching" | "thank you for watching" | "bye" | "so" | "uh" | "um") {
        return String::new();
    }
    out
}

/// Cuts the sound into sentences, by listening for what stands out from the background.
struct Splitter {
    floor: f32,
    last_in: f32,
    last_out: f32,
    /// Kept from just before the talking starts.
    before: Vec<f32>,
    sound: Vec<f32>,
    loud: usize,
    quiet: usize,
    voiced: usize,
    talking: bool,
    /// Pauses do not end a sentence.
    whole: bool,
    /// From 0 to 1, for the icon.
    level: f32,
}

impl Splitter {
    fn new() -> Self {
        Splitter { floor: 0.004, last_in: 0.0, last_out: 0.0, before: vec![], sound: vec![], loud: 0, quiet: 0, voiced: 0, talking: false, whole: false, level: 0.0 }
    }

    /// For push to talk: all of it is one message, up to a minute.
    fn whole(whole: bool) -> Self {
        Splitter { whole, ..Splitter::new() }
    }

    /// Takes 20 ms of sound. Returns a sentence when one has ended.
    fn push(&mut self, frame: &[f32]) -> Option<Vec<f32>> {
        // Take out hum and rumble below the voice.
        let frame: Vec<f32> = frame
            .iter()
            .map(|&x| {
                self.last_out = 0.96 * (self.last_out + x - self.last_in);
                self.last_in = x;
                self.last_out
            })
            .collect();
        let rms = (frame.iter().map(|v| v * v).sum::<f32>() / frame.len() as f32).sqrt();
        self.level = ((20.0 * rms.max(1e-6).log10() + 56.0) / 38.0).clamp(0.0, 1.0);
        // The background: follows drops at once, and rises slowly.
        self.floor = if rms < self.floor { self.floor * 0.8 + rms * 0.2 } else { self.floor * if self.talking { 1.001 } else { 1.006 } }.max(0.0002);
        let loud = rms > (self.floor * 2.6).max(0.0011);

        if !self.talking {
            self.before.extend(&frame);
            let extra = self.before.len().saturating_sub(RATE * 2 / 5);
            self.before.drain(..extra);
            self.loud = if loud { self.loud + 1 } else { self.loud.saturating_sub(1) };
            if self.loud >= 4 {
                self.talking = true;
                self.sound = std::mem::take(&mut self.before);
                (self.voiced, self.quiet, self.loud) = (4, 0, 0);
            }
            return None;
        }
        self.sound.extend(&frame);
        if loud {
            self.voiced += 1;
            self.quiet = 0;
        } else {
            self.quiet += 1;
        }
        // A pause of half a second ends a sentence, and so does 25 seconds of talking.
        let (pause, longest) = if self.whole { (usize::MAX, 60) } else { (25, 25) };
        if self.quiet < pause && self.sound.len() < longest * RATE {
            return None;
        }
        self.finish()
    }

    /// Ends the sentence here. Returns it if there was enough talking in it.
    fn finish(&mut self) -> Option<Vec<f32>> {
        let sound = std::mem::take(&mut self.sound);
        (std::mem::take(&mut self.talking) && self.voiced >= 10).then_some(sound)
    }
}

/// The default microphone, as 16 kHz mono.
struct Mic {
    client: IAudioClient,
    capture: IAudioCaptureClient,
}

fn default_mic() -> Result<(IMMDevice, String)> {
    unsafe {
        let e: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let d = e.GetDefaultAudioEndpoint(eCapture, eConsole).context("no microphone found")?;
        let id = d.GetId()?;
        let name = id.to_string().unwrap_or_default();
        CoTaskMemFree(Some(id.0 as *const c_void));
        Ok((d, name))
    }
}

impl Mic {
    fn open(d: &IMMDevice) -> Result<Mic> {
        const CONVERT: u32 = 0x8000_0000 | 0x0800_0000;
        let format = WAVEFORMATEX {
            wFormatTag: 1,
            nChannels: 1,
            nSamplesPerSec: RATE as u32,
            nAvgBytesPerSec: RATE as u32 * 2,
            nBlockAlign: 2,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        unsafe {
            let client: IAudioClient = d.Activate(CLSCTX_ALL, None)?;
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, CONVERT, 5_000_000, 0, &format, None).context("could not open the microphone")?;
            let capture = client.GetService()?;
            client.Start()?;
            Ok(Mic { client, capture })
        }
    }
    fn read(&self, out: &mut Vec<f32>) -> Result<()> {
        unsafe {
            while self.capture.GetNextPacketSize()? > 0 {
                let (mut data, mut n, mut flags) = (std::ptr::null_mut(), 0, 0);
                self.capture.GetBuffer(&mut data, &mut n, &mut flags, None, None)?;
                const SILENT: u32 = 2;
                if flags & SILENT != 0 || data.is_null() {
                    out.extend(std::iter::repeat_n(0.0, n as usize));
                } else {
                    let s = std::slice::from_raw_parts(data as *const i16, n as usize);
                    out.extend(s.iter().map(|v| *v as f32 / 32768.0));
                }
                self.capture.ReleaseBuffer(n)?;
            }
        }
        Ok(())
    }
}
impl Drop for Mic {
    fn drop(&mut self) {
        let _ = unsafe { self.client.Stop() };
    }
}

/// One sentence that still has to be recognized.
struct Said {
    sound: Vec<f32>,
    /// It may be Claude's own voice, from the speakers.
    own_voice: bool,
    /// What `CANCELS` was when it was said.
    cancels: u64,
}

/// Goes up when the user cancels what they said.
static CANCELS: AtomicU64 = AtomicU64::new(0);
/// How many sentences still have to be recognized.
static WAITING: AtomicUsize = AtomicUsize::new(0);
/// The user is in the middle of a sentence.
static TALKING: AtomicBool = AtomicBool::new(false);

/// Something the user said is not finished yet. It goes on after they mute.
pub fn unfinished() -> bool {
    TALKING.load(Ordering::SeqCst) || WAITING.load(Ordering::SeqCst) > 0
}

/// Forgets what the user said, if it was not sent yet.
pub fn cancel(app: &App) {
    CANCELS.fetch_add(1, Ordering::SeqCst);
    app.lock().heard.clear();
    app.repaint();
}

fn queue(app: &App, tx: &Sender<Said>, sound: Vec<f32>, own_voice: bool, cancels: u64) {
    WAITING.fetch_add(1, Ordering::SeqCst);
    app.lock().heard = "Working out what you said...".into();
    if tx.send(Said { sound, own_voice, cancels }).is_err() {
        WAITING.fetch_sub(1, Ordering::SeqCst);
    }
    app.repaint();
}

/// Recognizes the sentences one by one, also those from just before the user muted.
fn work(app: &App, rx: Receiver<Said>, out: &Sender<String>, recognize: impl Fn(&[f32]) -> Result<String>) {
    for said in rx {
        let kept = || CANCELS.load(Ordering::SeqCst) == said.cancels;
        let start = Instant::now();
        let text = if kept() { recognize(&said.sound) } else { Ok(String::new()) };
        if cfg!(test) {
            println!("{:.1}s of sound took {:?}: {text:?}", said.sound.len() as f32 / RATE as f32, start.elapsed());
        }
        let text = text.unwrap_or_else(|e| {
            app.log(Who::Note, format!("Could not recognize that: {e:#}"));
            String::new()
        });
        WAITING.fetch_sub(1, Ordering::SeqCst);
        if !unfinished() {
            app.lock().heard.clear();
        }
        // While a reply was read aloud, this may be Claude's own voice. Only "stop" counts then.
        if kept() && !text.is_empty() && (!said.own_voice || understand(&text, false) == Some(Heard::Stop)) {
            let _ = out.send(text);
        }
        app.repaint();
    }
}

/// Listens until `live` says no, and sends each sentence.
pub fn listen(app: &App, out: &Sender<String>, live: &dyn Fn() -> bool, held: bool) -> Result<()> {
    let (mut device, mut id) = default_mic()?;
    let mut mic = Mic::open(&device)?;
    app.lock().unsure = false;

    // Recognizing runs beside listening, so nothing said meanwhile is lost.
    let (tx, rx) = channel::<Said>();
    let (app2, out2) = (app.clone(), out.clone());
    let worker = std::thread::spawn(move || {
        let server = match Server::start() {
            Ok(s) => s,
            Err(e) => {
                app2.log(Who::Note, format!("Voice is not available: {e:#}"));
                WAITING.fetch_sub(rx.try_iter().count(), Ordering::SeqCst);
                return;
            }
        };
        work(&app2, rx, &out2, |sound| server.text(sound));
    });

    let (mut cut, mut wait, mut own_voice) = (Splitter::whole(held), vec![], false);
    let (start, mut checked, mut any, mut told) = (Instant::now(), Instant::now(), false, false);
    let mut cancels = CANCELS.load(Ordering::SeqCst);
    while live() {
        sleep(Duration::from_millis(20));
        if worker.is_finished() {
            TALKING.store(false, Ordering::SeqCst);
            bail!("the voice program did not start");
        }
        let now = CANCELS.load(Ordering::SeqCst);
        if now != cancels {
            cancels = now;
            cut.finish();
        }
        let broken = mic.read(&mut wait).is_err();
        if broken || checked.elapsed().as_secs() >= 1 {
            checked = Instant::now();
            // Follow the user to another microphone.
            if let Ok((d, now)) = default_mic()
                && (broken || now != id)
            {
                (device, id) = (d, now);
                if let Ok(m) = Mic::open(&device) {
                    (mic, cut) = (m, Splitter::whole(held));
                }
            }
        }
        let whole = wait.len() / FRAME * FRAME;
        for frame in wait.drain(..whole).collect::<Vec<_>>().chunks(FRAME) {
            let was = cut.talking;
            own_voice |= SPEAKING.load(Ordering::SeqCst);
            let done = cut.push(frame);
            if cut.talking && !was {
                own_voice = SPEAKING.load(Ordering::SeqCst);
                any = true;
                app.lock().heard = "...".into();
            }
            if let Some(sound) = done {
                queue(app, &tx, sound, own_voice, cancels);
            } else if was && !cut.talking && WAITING.load(Ordering::SeqCst) == 0 {
                app.lock().heard.clear();
            }
        }
        TALKING.store(cut.talking, Ordering::SeqCst);
        app.lock().level = cut.level;
        app.repaint();
        if !told && !any && start.elapsed().as_secs() >= 12 {
            told = true;
            app.log(Who::Note, "I haven't heard you yet. Check the microphone under ... > Sound.");
        }
    }
    // The user muted. What they were saying still counts.
    let _ = mic.read(&mut wait);
    let mut last = None;
    for frame in wait.chunks_exact(FRAME) {
        last = last.or(cut.push(frame));
    }
    let last = last.or_else(|| cut.finish());
    if let Some(sound) = last.filter(|_| CANCELS.load(Ordering::SeqCst) == cancels) {
        queue(app, &tx, sound, own_voice, cancels);
    }
    TALKING.store(false, Ordering::SeqCst);
    let mut s = app.lock();
    s.level = 0.0;
    if !unfinished() {
        s.heard.clear();
    }
    drop(s);
    app.repaint();
    drop(tx);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(cut: &mut Splitter, sound: &[f32]) -> Vec<Vec<f32>> {
        sound.chunks_exact(FRAME).filter_map(|f| cut.push(f)).collect()
    }
    fn tone(seconds: f32, loud: f32) -> Vec<f32> {
        (0..(seconds * RATE as f32) as usize).map(|i| (i as f32 * 0.25).sin() * loud).collect()
    }

    #[test]
    fn cuts_sentences_out_of_the_background() {
        // Also with a quiet microphone.
        for loud in [0.3, 0.01] {
            let mut cut = Splitter::new();
            let noise = loud / 20.0;
            assert!(run(&mut cut, &tone(3.0, noise)).is_empty() && !cut.talking);
            let still = cut.level;
            assert!(run(&mut cut, &tone(1.0, loud)).is_empty() && cut.talking);
            assert!(cut.level > still + 0.3, "{still} {}", cut.level);
            let got = run(&mut cut, &tone(1.0, noise));
            assert_eq!(got.len(), 1);
            let long = got[0].len() as f32 / RATE as f32;
            assert!((1.5..2.0).contains(&long), "{long}");
            // A click is not a sentence.
            let mut click = tone(0.06, loud);
            click.extend(tone(1.5, noise));
            assert!(run(&mut cut, &click).is_empty());
        }
    }

    #[test]
    fn push_to_talk_keeps_pauses() {
        let mut cut = Splitter::whole(true);
        run(&mut cut, &tone(0.3, 0.01));
        for _ in 0..2 {
            assert!(run(&mut cut, &tone(1.0, 0.3)).is_empty());
            assert!(run(&mut cut, &tone(1.5, 0.01)).is_empty());
        }
        let long = cut.finish().unwrap().len() as f32 / RATE as f32;
        assert!((4.5..5.5).contains(&long), "{long}");
    }

    #[test]
    fn muting_keeps_the_sentence_and_the_x_drops_it() {
        // Muted in the middle of a sentence.
        let mut cut = Splitter::new();
        run(&mut cut, &tone(1.0, 0.01));
        assert!(run(&mut cut, &tone(1.0, 0.3)).is_empty());
        let sound = cut.finish().unwrap();
        assert!(sound.len() > RATE / 2 && !cut.talking && cut.finish().is_none());

        let app = App::default();
        let (tx, rx) = channel();
        let (out, got) = channel();
        let now = || CANCELS.load(Ordering::SeqCst);
        queue(&app, &tx, sound.clone(), false, now());
        assert!(unfinished() && !app.lock().heard.is_empty());
        drop(tx); // muted
        work(&app, rx, &out, |_| Ok("open Notepad".into()));
        assert_eq!(got.try_recv().unwrap(), "open Notepad");
        assert!(!unfinished() && app.lock().heard.is_empty());

        // The X, once while it is being recognized and once while it waits.
        let (tx, rx) = channel();
        queue(&app, &tx, sound.clone(), false, now());
        queue(&app, &tx, sound, false, now());
        drop(tx);
        work(&app, rx, &out, |_| {
            cancel(&app);
            Ok("delete it".into())
        });
        assert!(got.try_recv().is_err() && !unfinished());
    }

    #[test]
    fn drops_what_nobody_said() {
        assert_eq!(clean(" [BLANK_AUDIO]\n"), "");
        assert_eq!(clean(" Thank you."), "");
        assert_eq!(clean(" (music) Open  Notepad.\n"), "Open Notepad.");
    }

    /// Any longer, and push to talk would miss the first word. Nothing is kept or recognized.
    #[test]
    #[ignore = "opens the real microphone"]
    fn the_microphone_opens_quickly() {
        crate::screen::com();
        for _ in 0..3 {
            let start = Instant::now();
            let mic = Mic::open(&default_mic().unwrap().0).unwrap();
            let opened = start.elapsed();
            let mut sound = vec![];
            while sound.is_empty() && start.elapsed().as_secs() < 2 {
                sleep(Duration::from_millis(2));
                mic.read(&mut sound).unwrap();
            }
            println!("open after {opened:?}, first sound after {:?}", start.elapsed());
            assert!(start.elapsed().as_millis() < 400);
        }
    }

    /// Needs PARAGLIDE_WAV, a 16 kHz recording of someone speaking.
    #[test]
    #[ignore = "needs the voice program"]
    fn recognizes_a_recording() {
        let raw = std::fs::read(std::env::var("PARAGLIDE_WAV").unwrap()).unwrap();
        // As quiet as a bad microphone.
        let mut sound: Vec<f32> = raw[46..].chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0 * 0.03).collect();
        sound.extend(vec![0.0; RATE]);
        let start = Instant::now();
        let s = Server::start().unwrap();
        println!("started in {:?}", start.elapsed());
        let got = run(&mut Splitter::new(), &sound);
        assert!(!got.is_empty());
        let mut all = String::new();
        for g in got {
            let start = Instant::now();
            let t = s.text(&g).unwrap();
            println!("{:.1}s took {:?}: {t}", g.len() as f32 / RATE as f32, start.elapsed());
            all += &t.to_lowercase();
        }
        assert!(all.contains("open the computer settings") && all.contains("night light"), "{all}");
        // Push to talk: twice, with a pause in between, is one message.
        let twice = [sound.clone(), sound].concat();
        let mut cut = Splitter::whole(true);
        assert!(run(&mut cut, &twice).is_empty());
        let t = s.text(&cut.finish().unwrap()).unwrap().to_lowercase();
        println!("held: {t}");
        assert_eq!(t.matches("night light").count(), 2, "{t}");
    }
}
