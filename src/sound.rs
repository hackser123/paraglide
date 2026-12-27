//! Which microphone and speaker are used.
//!
//! Windows dictation always listens to the default microphone, so picking another one changes the
//! default in Windows. The speaker is only for Paraglide's own voice.

use anyhow::{Result, ensure};
use std::ffi::c_void;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Media::Audio::Endpoints::IAudioMeterInformation;
use windows::Win32::Media::Audio::*;
use windows::Win32::Media::Speech::*;
use windows::Win32::System::Com::StructuredStorage::{PropVariantClear, PropVariantToStringAlloc};
use windows::Win32::System::Com::*;
use windows::core::{GUID, HRESULT, HSTRING, IUnknown, Interface, PCWSTR, PWSTR, w};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Device {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, Default)]
pub struct Devices {
    /// The microphones have been looked up.
    pub ready: bool,
    pub mics: Vec<Device>,
    /// The microphone Windows uses.
    pub mic: String,
    pub speakers: Vec<Device>,
    /// How loud the microphone is now, from 0 to 1.
    pub level: f32,
}

/// The speaker Paraglide talks through. None follows Windows.
pub static SPEAKER: Mutex<Option<String>> = Mutex::new(None);

unsafe fn take(p: PWSTR) -> String {
    unsafe {
        let s = if p.is_null() { String::new() } else { p.to_string().unwrap_or_default() };
        CoTaskMemFree(Some(p.0 as *const c_void));
        s
    }
}

fn devices() -> windows::core::Result<IMMDeviceEnumerator> {
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
}

fn mics() -> Result<(Vec<Device>, String)> {
    const NAME: PROPERTYKEY = PROPERTYKEY { fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0), pid: 14 };
    unsafe {
        let e = devices()?;
        let all = e.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE)?;
        let mut out = vec![];
        for i in 0..all.GetCount()? {
            let d = all.Item(i)?;
            let mut v = d.OpenPropertyStore(STGM_READ)?.GetValue(&NAME)?;
            let name = PropVariantToStringAlloc(&v).map(|p| take(p)).unwrap_or_default();
            let _ = PropVariantClear(&mut v);
            out.push(Device { id: take(d.GetId()?), name });
        }
        let now = e.GetDefaultAudioEndpoint(eCapture, eConsole).and_then(|d| d.GetId()).map(|p| take(p)).unwrap_or_default();
        Ok((out, now))
    }
}

fn speakers() -> Result<Vec<Device>> {
    unsafe {
        let cat: ISpObjectTokenCategory = CoCreateInstance(&SpObjectTokenCategory, None, CLSCTX_INPROC_SERVER)?;
        cat.SetId(w!("HKEY_LOCAL_MACHINE\\SOFTWARE\\Microsoft\\Speech\\AudioOutput"), false)?;
        let all = cat.EnumTokens(PCWSTR::null(), PCWSTR::null())?;
        let mut n = 0;
        all.GetCount(&mut n)?;
        let mut out = vec![];
        for i in 0..n {
            let t = all.Item(i)?;
            out.push(Device { id: take(t.GetId()?), name: take(t.GetStringValue(PCWSTR::null())?) });
        }
        Ok(out)
    }
}

/// Makes a microphone the default in Windows, as its own Sound settings do.
pub fn pick_mic(id: &str) -> Result<()> {
    // Windows has no public way to do this. Sound tools have used this one since Windows 7.
    const CLIENT: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);
    const POLICY: GUID = GUID::from_u128(0xf8679f50_850a_41cf_9c72_430f290290c8);
    const SET_DEFAULT: usize = 13;
    type SetDefault = unsafe extern "system" fn(*mut c_void, PCWSTR, i32) -> HRESULT;
    ensure!(mics()?.0.iter().any(|m| m.id == id), "that microphone is not connected");
    let id = HSTRING::from(id);
    unsafe {
        let made: IUnknown = CoCreateInstance(&CLIENT, None, CLSCTX_ALL)?;
        let mut p = std::ptr::null_mut();
        made.query(&POLICY, &mut p).ok()?;
        let policy = IUnknown::from_raw(p);
        let table = *(policy.as_raw() as *const *const *const c_void);
        let set: SetDefault = std::mem::transmute(*table.add(SET_DEFAULT));
        for role in [eConsole, eMultimedia, eCommunications] {
            set(policy.as_raw(), PCWSTR(id.as_ptr()), role.0).ok()?;
        }
    }
    Ok(())
}

/// Points a voice at the picked speaker. If that one is unplugged, the voice stays on the Windows default.
pub fn route(voice: &ISpVoice) {
    let Some(id) = SPEAKER.lock().unwrap().clone() else { return };
    unsafe {
        let token: windows::core::Result<ISpObjectToken> = CoCreateInstance(&SpObjectToken, None, CLSCTX_INPROC_SERVER);
        if let Ok(t) = token
            && t.SetId(None, &HSTRING::from(id), false).is_ok()
            && voice.SetOutput(&t, true).is_err()
        {
            let _ = voice.SetOutput(None, true);
        }
    }
}

/// Keeps a microphone open, because Windows only measures one that is in use. Nothing is recorded.
struct Meter {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    meter: IAudioMeterInformation,
}

impl Meter {
    fn open(id: &str) -> Result<Meter> {
        unsafe {
            let d = devices()?.GetDevice(&HSTRING::from(id))?;
            let client: IAudioClient = d.Activate(CLSCTX_ALL, None)?;
            let format = client.GetMixFormat()?;
            let ready = client.Initialize(AUDCLNT_SHAREMODE_SHARED, 0, 2_000_000, 0, format, None);
            CoTaskMemFree(Some(format as *const c_void));
            ready?;
            let capture = client.GetService()?;
            client.Start()?;
            Ok(Meter { client, capture, meter: d.Activate(CLSCTX_ALL, None)? })
        }
    }
    fn level(&self) -> f32 {
        unsafe {
            // Throw the sound away.
            while self.capture.GetNextPacketSize().is_ok_and(|n| n > 0) {
                let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0, 0);
                if self.capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None).is_err() || self.capture.ReleaseBuffer(frames).is_err() {
                    break;
                }
            }
            self.meter.GetPeakValue().unwrap_or(0.0)
        }
    }
}

impl Drop for Meter {
    fn drop(&mut self) {
        let _ = unsafe { self.client.Stop() };
    }
}

/// Keeps the list and the level up to date until the returned value is dropped.
pub fn watch(changed: impl Fn() + Send + 'static) -> Arc<Mutex<Devices>> {
    let shared = Arc::new(Mutex::new(Devices::default()));
    let weak = Arc::downgrade(&shared);
    std::thread::spawn(move || {
        crate::screen::com();
        let (mut meter, mut on) = (None, String::new());
        for tick in 0u64.. {
            let Some(shared) = weak.upgrade() else { return };
            if tick % 10 == 0 {
                let (mics, mic) = mics().unwrap_or_default();
                {
                    let mut s = shared.lock().unwrap();
                    (s.mics, s.mic, s.ready) = (mics, mic.clone(), true);
                }
                changed();
                if mic != on {
                    meter = Meter::open(&mic).ok();
                    on = mic;
                }
                let speakers = speakers().unwrap_or_default();
                shared.lock().unwrap().speakers = speakers;
            }
            shared.lock().unwrap().level = meter.as_ref().map_or(0.0, Meter::level);
            drop(shared);
            changed();
            std::thread::sleep(Duration::from_millis(50));
        }
    });
    shared
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "uses the real sound devices"]
    fn lists_measures_and_picks() {
        crate::screen::com();
        let w = watch(|| {});
        let mut loudest = 0f32;
        for _ in 0..40 {
            std::thread::sleep(Duration::from_millis(50));
            loudest = loudest.max(w.lock().unwrap().level);
        }
        let d = w.lock().unwrap().clone();
        println!("{d:#?}\nloudest {loudest}");
        assert!(d.mics.iter().any(|m| m.id == d.mic && !m.name.is_empty()) && !d.speakers.is_empty());
        assert!(loudest > 0.0);
        // Picking the one already in use changes nothing.
        pick_mic(&d.mic).unwrap();
        assert_eq!(mics().unwrap().1, d.mic);
        assert!(pick_mic("nothing").is_err());
        // Every speaker can be opened, without playing anything.
        for s in &d.speakers {
            *SPEAKER.lock().unwrap() = Some(s.id.clone());
            let v: ISpVoice = unsafe { CoCreateInstance(&SpVoice, None, CLSCTX_INPROC_SERVER) }.unwrap();
            route(&v);
            let got = unsafe { v.GetOutputObjectToken().and_then(|t| t.GetId()).map(|p| take(p)) }.unwrap();
            println!("{} -> {}", s.name, got == s.id);
            assert_eq!(got, s.id);
        }
        *SPEAKER.lock().unwrap() = None;
    }

    /// Says a sentence through the laptop speakers and shows what each microphone and the recognizer get.
    #[test]
    #[ignore = "makes a sound and uses the real microphones"]
    fn hears_a_spoken_sentence() {
        crate::screen::com();
        // PARAGLIDE_MIC picks a microphone by the start of its name, and leaves it picked.
        if let Ok(want) = std::env::var("PARAGLIDE_MIC") {
            pick_mic(&mics().unwrap().0.iter().find(|m| m.name.starts_with(&want)).unwrap().id).unwrap();
        }
        let (all, now) = mics().unwrap();
        let meters: Vec<_> = all.iter().map(|m| (m, Meter::open(&m.id))).collect();
        let app = crate::shared::App::default();
        let (tx, rx) = std::sync::mpsc::channel();
        crate::voice::on(app.clone(), tx, false);
        std::thread::sleep(Duration::from_millis(3500));
        let quiet: Vec<f32> = meters.iter().map(|(_, m)| m.as_ref().map_or(-1.0, |m| m.level())).collect();
        *SPEAKER.lock().unwrap() = speakers().unwrap().into_iter().find(|s| s.name.starts_with("Speakers (Realtek")).map(|s| s.id);
        crate::voice::speak("Please open the computer settings and turn on the night light.".into());
        let (mut loud, mut words) = (vec![0f32; meters.len()], vec![]);
        for _ in 0..200 {
            std::thread::sleep(Duration::from_millis(50));
            for (l, (_, m)) in loud.iter_mut().zip(&meters) {
                *l = l.max(m.as_ref().map_or(-1.0, |m| m.level()));
            }
            let h = app.lock().heard.clone();
            if words.last() != Some(&h) {
                words.push(h);
            }
        }
        for (i, (m, _)) in meters.iter().enumerate() {
            println!("{} quiet {:.4} loudest {:.4} {}", m.name, quiet[i], loud[i], if m.id == now { "<- in use" } else { "" });
        }
        let s = app.lock();
        println!("while speaking: {words:?}\nfinal: {:?}\nlistening {} notes {:?}", rx.try_iter().collect::<Vec<_>>(), s.listening, s.log.iter().map(|l| &l.1).collect::<Vec<_>>());
        drop(s);
        crate::voice::off(&app);
        *SPEAKER.lock().unwrap() = None;
    }
}
