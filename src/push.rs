//! Push to talk: a key, held down in any app, that switches the microphone on for as long as it is held.
//!
//! Only the chosen keys are looked at, except for the moment in which the user picks new ones.

use crate::screen;
use crate::shared::App;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, MAPVK_VK_TO_CHAR, MapVirtualKeyW};

/// F8
pub const DEFAULT: u16 = 0x77;
const ESCAPE: u16 = 0x1B;
/// The end of the last word often comes just after letting go.
const TAIL: Duration = Duration::from_millis(200);

/// Left and right click, and the Windows keys, are needed for other things. For Ctrl, Shift and Alt
/// Windows reports the left or right one as well, which is the one we want.
fn usable(vk: u16) -> bool {
    matches!(vk, 0x04..=0x06 | 0x08..=0xFE) && !matches!(vk, 0x10..=0x12 | 0x5B | 0x5C | 0xE7)
}

fn down(vk: u16) -> bool {
    unsafe { GetAsyncKeyState(vk as i32) < 0 }
}

pub fn name(keys: &[u16]) -> String {
    let one = |vk: u16| match vk {
        0x04 => "Middle mouse".into(),
        0x05 => "Mouse 4".into(),
        0x06 => "Mouse 5".into(),
        0x08 => "Backspace".into(),
        0x09 => "Tab".into(),
        0x0D => "Enter".into(),
        0x13 => "Pause".into(),
        0x14 => "Caps Lock".into(),
        0x20 => "Space".into(),
        0x21 => "Page Up".into(),
        0x22 => "Page Down".into(),
        0x23 => "End".into(),
        0x24 => "Home".into(),
        0x25 => "Left".into(),
        0x26 => "Up".into(),
        0x27 => "Right".into(),
        0x28 => "Down".into(),
        0x2C => "Print Screen".into(),
        0x2D => "Insert".into(),
        0x2E => "Delete".into(),
        0x5D => "Menu".into(),
        0x60..=0x69 => format!("Num {}", vk - 0x60),
        0x70..=0x87 => format!("F{}", vk - 0x6F),
        0x90 => "Num Lock".into(),
        0x91 => "Scroll Lock".into(),
        0xA0 => "Left Shift".into(),
        0xA1 => "Right Shift".into(),
        0xA2 => "Left Ctrl".into(),
        0xA3 => "Right Ctrl".into(),
        0xA4 => "Left Alt".into(),
        0xA5 => "Right Alt".into(),
        _ => match char::from_u32(unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_CHAR) } & 0xFFFF).filter(|c| !c.is_control() && !c.is_whitespace()) {
            Some(c) => c.to_uppercase().collect(),
            None => format!("Key {vk}"),
        },
    };
    keys.iter().map(|k| one(*k)).collect::<Vec<String>>().join(" + ")
}

/// Waits for the user to press the keys they want.
#[derive(Default)]
struct Picker {
    /// Everything was let go once, so what is down now was pressed for this.
    ready: bool,
    keys: Vec<u16>,
}

#[derive(Debug, PartialEq)]
enum Picked {
    Waiting,
    Cancelled,
    Keys(Vec<u16>),
}

impl Picker {
    /// `now`: the keys that are down.
    fn step(&mut self, now: &[u16]) -> Picked {
        if now.contains(&ESCAPE) {
            return Picked::Cancelled;
        }
        if !self.ready {
            self.ready = now.is_empty();
            return Picked::Waiting;
        }
        if self.keys.iter().any(|k| !now.contains(k)) {
            // Ctrl, Shift and Alt first, as people write it.
            self.keys.sort_by_key(|k| (!(0xA0..=0xA5).contains(k), *k));
            return Picked::Keys(std::mem::take(&mut self.keys));
        }
        for k in now {
            if !self.keys.contains(k) && self.keys.len() < 3 {
                self.keys.push(*k);
            }
        }
        Picked::Waiting
    }
}

/// Watches the keys for as long as the program runs.
pub fn watch(app: App) {
    std::thread::spawn(move || {
        let mut picker: Option<Picker> = None;
        // They have to be let go after they were picked, before they count.
        let mut armed = false;
        let mut let_go: Option<Instant> = None;
        loop {
            std::thread::sleep(Duration::from_millis(10));
            let (keys, picking) = {
                let s = app.lock();
                (s.talk_keys.clone(), s.picking)
            };
            if picking {
                let now: Vec<u16> = (0..=0xFE).filter(|k| usable(*k) && down(*k)).collect();
                let picked = picker.get_or_insert_default().step(&now);
                if picked != Picked::Waiting {
                    let mut s = app.lock();
                    s.picking = false;
                    if let Picked::Keys(k) = picked {
                        s.talk_keys = k;
                    }
                    drop(s);
                    armed = false;
                    app.repaint();
                }
                app.held.store(false, Ordering::SeqCst);
                continue;
            }
            picker = None;
            let all = !keys.is_empty() && keys.iter().all(|k| down(*k));
            let held = app.held.load(Ordering::SeqCst);
            if !all {
                armed = true;
            }
            if all && !held {
                // Keys that Paraglide presses for the model are not the user talking.
                if armed && !(app.injecting.load(Ordering::SeqCst) && screen::pressed_by_us(&keys)) {
                    app.held.store(true, Ordering::SeqCst);
                    app.repaint();
                }
                let_go = None;
            } else if held && !all {
                if let_go.get_or_insert_with(Instant::now).elapsed() >= TAIL {
                    let_go = None;
                    app.held.store(false, Ordering::SeqCst);
                    app.repaint();
                }
            } else {
                let_go = None;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Presses F20, which no app uses, for real.
    #[test]
    #[ignore = "presses a key"]
    fn follows_the_real_key() {
        const F20: u16 = 0x83;
        let app = App::default();
        app.lock().talk_keys = vec![F20];
        watch(app.clone());
        std::thread::sleep(Duration::from_millis(100));
        let held = || app.held.load(Ordering::SeqCst);
        let press = |ms: u64| std::thread::spawn(move || screen::hold_code(F20, Duration::from_millis(ms)));
        let (start, t) = (Instant::now(), press(700));
        while !held() && start.elapsed().as_millis() < 500 {
            std::thread::sleep(Duration::from_millis(1));
        }
        println!("noticed after {:?}", start.elapsed());
        assert!(held());
        t.join().unwrap();
        assert!(held(), "the end of the last word would be lost");
        std::thread::sleep(Duration::from_millis(300));
        assert!(!held());
        // Pressed for the model.
        app.injecting.store(true, Ordering::SeqCst);
        let t = press(200);
        std::thread::sleep(Duration::from_millis(120));
        assert!(!held());
        t.join().unwrap();
        app.injecting.store(false, Ordering::SeqCst);
        // Picking another one, which only counts from the next press.
        app.lock().picking = true;
        std::thread::sleep(Duration::from_millis(60));
        std::thread::spawn(|| screen::hold_code(0x82, Duration::from_millis(100))).join().unwrap();
        std::thread::sleep(Duration::from_millis(60));
        assert!(app.lock().talk_keys == [0x82] && !app.lock().picking && !held());
    }

    #[test]
    fn picks_what_is_pressed_together() {
        let mut p = Picker::default();
        // Still down from before, such as Enter on the button.
        assert_eq!(p.step(&[0x0D]), Picked::Waiting);
        assert_eq!(p.step(&[]), Picked::Waiting);
        assert_eq!(p.step(&[0x56]), Picked::Waiting);
        assert_eq!(p.step(&[0x56, 0xA2]), Picked::Waiting);
        assert_eq!(p.step(&[0xA2]), Picked::Keys(vec![0xA2, 0x56]));
        assert_eq!(name(&[0xA2, 0x56]), "Left Ctrl + V");
        // Escape keeps the old ones.
        let mut p = Picker::default();
        p.step(&[]);
        assert_eq!(p.step(&[ESCAPE]), Picked::Cancelled);
        assert_eq!(name(&[DEFAULT]), "F8");
        assert_eq!(name(&[0x05]), "Mouse 4");
        for k in [0x01, 0x02, 0x11, 0x5B] {
            assert!(!usable(k));
        }
        assert!(usable(0xA3) && usable(0x05) && usable(0x41));
    }
}
