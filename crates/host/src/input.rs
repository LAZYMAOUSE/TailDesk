//! 使用 SendInput 注入滑鼠與鍵盤事件。
//!
//! 注意：Windows UIPI 限制——若要控制「以系統管理員執行」的視窗，Host 也必須以系統管理員執行。

use crate::keymap::code_to_vk;
use std::collections::HashSet;
use std::mem::size_of;
use taildesk_proto::{ClientMsg, MonitorInfo};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;

pub struct Injector {
    pressed_keys: HashSet<(u16, bool)>,
    pressed_buttons: HashSet<u8>,
}

impl Injector {
    pub fn new() -> Self {
        Self { pressed_keys: HashSet::new(), pressed_buttons: HashSet::new() }
    }

    /// 處理輸入類訊息；回傳 false 代表不是輸入訊息
    /// `area`：目前畫面對應到虛擬桌面的範圍（客戶端座標相對於它）
    pub fn handle(&mut self, msg: &ClientMsg, area: MonitorInfo) -> bool {
        match msg {
            ClientMsg::Move { x, y } => self.move_abs(*x, *y, area),
            ClientMsg::Button { b, down } => self.button(*b, *down),
            ClientMsg::Wheel { dx, dy } => self.wheel(*dx, *dy),
            ClientMsg::Key { code, down } => {
                if let Some((vk, ext)) = code_to_vk(code) {
                    self.key(vk, ext, *down);
                }
            }
            ClientMsg::Text { s } => self.text(s),
            ClientMsg::ReleaseAll => self.release_all(),
            _ => return false,
        }
        true
    }

    fn move_abs(&mut self, x: i32, y: i32, area: MonitorInfo) {
        // 轉成虛擬桌面座標，再正規化到 0..65535（多螢幕用 VIRTUALDESK）
        let vx = (area.x + x.clamp(0, area.w as i32 - 1)) as i64;
        let vy = (area.y + y.clamp(0, area.h as i32 - 1)) as i64;
        let v = crate::capture::virtual_rect();
        let nx = ((vx - v.x as i64) * 65535 / (v.w as i64 - 1).max(1)) as i32;
        let ny = ((vy - v.y as i64) * 65535 / (v.h as i64 - 1).max(1)) as i32;
        send(&[mouse(MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK, nx, ny, 0)]);
    }

    fn button(&mut self, b: u8, down: bool) {
        let flag = match (b, down) {
            (0, true) => MOUSEEVENTF_LEFTDOWN,
            (0, false) => MOUSEEVENTF_LEFTUP,
            (1, true) => MOUSEEVENTF_RIGHTDOWN,
            (1, false) => MOUSEEVENTF_RIGHTUP,
            (2, true) => MOUSEEVENTF_MIDDLEDOWN,
            (2, false) => MOUSEEVENTF_MIDDLEUP,
            _ => return,
        };
        if down {
            self.pressed_buttons.insert(b);
        } else {
            self.pressed_buttons.remove(&b);
        }
        send(&[mouse(flag, 0, 0, 0)]);
    }

    fn wheel(&mut self, dx: i32, dy: i32) {
        let mut v = Vec::with_capacity(2);
        if dy != 0 {
            v.push(mouse(MOUSEEVENTF_WHEEL, 0, 0, dy.clamp(-12000, 12000)));
        }
        if dx != 0 {
            v.push(mouse(MOUSEEVENTF_HWHEEL, 0, 0, dx.clamp(-12000, 12000)));
        }
        if !v.is_empty() {
            send(&v);
        }
    }

    fn key(&mut self, vk: u16, extended: bool, down: bool) {
        if down {
            self.pressed_keys.insert((vk, extended));
        } else {
            self.pressed_keys.remove(&(vk, extended));
        }
        send(&[key_input(vk, extended, down)]);
    }

    fn text(&mut self, s: &str) {
        let mut v = Vec::with_capacity(s.len() * 2);
        for ch in s.chars() {
            match ch {
                '\n' => {
                    v.push(key_input(0x0D, false, true));
                    v.push(key_input(0x0D, false, false));
                }
                '\r' => {}
                '\t' => {
                    v.push(key_input(0x09, false, true));
                    v.push(key_input(0x09, false, false));
                }
                _ => {
                    let mut buf = [0u16; 2];
                    for unit in ch.encode_utf16(&mut buf) {
                        v.push(unicode_input(*unit, true));
                        v.push(unicode_input(*unit, false));
                    }
                }
            }
        }
        // 分批送出，避免一次塞太多
        for chunk in v.chunks(64) {
            send(chunk);
        }
    }

    pub fn release_all(&mut self) {
        let keys: Vec<_> = self.pressed_keys.drain().collect();
        for (vk, ext) in keys {
            send(&[key_input(vk, ext, false)]);
        }
        let buttons: Vec<_> = self.pressed_buttons.iter().copied().collect();
        for b in buttons {
            self.button(b, false);
        }
    }
}

impl Drop for Injector {
    fn drop(&mut self) {
        self.release_all();
    }
}

fn send(inputs: &[INPUT]) {
    unsafe {
        SendInput(inputs.len() as u32, inputs.as_ptr(), size_of::<INPUT>() as i32);
    }
}

fn mouse(flags: MOUSE_EVENT_FLAGS, dx: i32, dy: i32, data: i32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT { dx, dy, mouseData: data as _, dwFlags: flags, time: 0, dwExtraInfo: 0 },
        },
    }
}

fn key_input(vk: u16, extended: bool, down: bool) -> INPUT {
    let scan = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) } as u16;
    let mut flags: KEYBD_EVENT_FLAGS = 0;
    if !down {
        flags |= KEYEVENTF_KEYUP;
    }
    if extended {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT { wVk: vk, wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: 0 },
        },
    }
}

fn unicode_input(unit: u16, down: bool) -> INPUT {
    let mut flags = KEYEVENTF_UNICODE;
    if !down {
        flags |= KEYEVENTF_KEYUP;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT { wVk: 0, wScan: unit, dwFlags: flags, time: 0, dwExtraInfo: 0 },
        },
    }
}
