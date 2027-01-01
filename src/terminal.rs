//! The Windows console is owned only for the duration of a live session.
use crate::devices::Console;
use std::io;
use windows_sys::Win32::{Foundation::HANDLE, System::Console::*};

struct ModeGuard {
    handle: HANDLE,
    original: u32,
}

impl ModeGuard {
    fn set(id: STD_HANDLE, update: impl FnOnce(u32) -> u32) -> Result<Self, String> {
        let mut original = 0;
        // SAFETY: the process owns the standard handles. The console API
        // checks their type and writes one mode word on success.
        unsafe {
            let handle = GetStdHandle(id);
            if GetConsoleMode(handle, &mut original) == 0 {
                return Err("--shell requires a Windows console on stdin and stdout".into());
            }
            if SetConsoleMode(handle, update(original)) == 0 {
                return Err(format!("console mode: {}", io::Error::last_os_error()));
            }
            Ok(Self { handle, original })
        }
    }
}

impl Drop for ModeGuard {
    fn drop(&mut self) {
        // SAFETY: restore the borrowed handle's mode, including on early return.
        unsafe { SetConsoleMode(self.handle, self.original) };
    }
}

pub struct Terminal {
    input: ModeGuard,
    _output: ModeGuard,
    high_surrogate: Option<u16>,
}

impl Terminal {
    pub fn open(poweroff: &str) -> Result<Self, String> {
        let input = ModeGuard::set(STD_INPUT_HANDLE, |m| {
            (m | ENABLE_EXTENDED_FLAGS)
                & !(ENABLE_ECHO_INPUT
                    | ENABLE_LINE_INPUT
                    | ENABLE_PROCESSED_INPUT
                    | ENABLE_MOUSE_INPUT
                    | ENABLE_QUICK_EDIT_MODE
                    | ENABLE_VIRTUAL_TERMINAL_INPUT)
        })?;
        let output = ModeGuard::set(STD_OUTPUT_HANDLE, |m| {
            m | ENABLE_PROCESSED_OUTPUT | ENABLE_VIRTUAL_TERMINAL_PROCESSING
        })?;
        eprintln!("Use {poweroff} to power off, Ctrl+] to cancel.");
        Ok(Self {
            input,
            _output: output,
            high_surrogate: None,
        })
    }

    pub fn poll(&mut self, console: &mut Console, save: bool) -> Result<bool, String> {
        let mut records = [INPUT_RECORD::default(); 64];
        let mut count = 0;
        let handle = self.input.handle;
        // SAFETY: this is the only consumer. Read no more records than
        // are pending or fit in the buffer, so an idle console never blocks.
        unsafe {
            if GetNumberOfConsoleInputEvents(handle, &mut count) == 0
                || (count > 0
                    && ReadConsoleInputW(
                        handle,
                        records.as_mut_ptr(),
                        count.min(records.len() as u32),
                        &mut count,
                    ) == 0)
            {
                return Err(format!("console input: {}", io::Error::last_os_error()));
            }
        }
        for record in &records[..count as usize] {
            if record.EventType as u32 != KEY_EVENT {
                continue;
            }
            // SAFETY: KEY_EVENT selects KeyEvent, and ReadConsoleInputW
            // supplies the Unicode member of the character union.
            let key = unsafe { record.Event.KeyEvent };
            if key.bKeyDown == 0 {
                continue;
            }
            if save && key.wVirtualKeyCode == 0x7b {
                // F12
                return Ok(true);
            }
            let code = unsafe { key.uChar.UnicodeChar };
            let ctrl = key.dwControlKeyState & (LEFT_CTRL_PRESSED | RIGHT_CTRL_PRESSED) != 0;
            let mut buf = [0; 4];
            let bytes = encode_key(
                key.wVirtualKeyCode,
                code,
                ctrl,
                &mut self.high_surrogate,
                &mut buf,
            )?;
            for _ in 0..key.wRepeatCount {
                console.enqueue(bytes)?;
            }
        }
        Ok(false)
    }
}

fn encode_key<'a>(
    vk: u16,
    code: u16,
    ctrl: bool,
    high: &mut Option<u16>,
    buf: &'a mut [u8; 4],
) -> Result<&'a [u8], String> {
    // Ctrl+] is reported either as ASCII GS or as Ctrl+VK_OEM_6.
    if code == 29 || (ctrl && vk == 0xdd) {
        return Err("shell cancelled by host".into());
    }
    Ok(match vk {
        0x25 => b"\x1b[D",
        0x26 => b"\x1b[A",
        0x27 => b"\x1b[C",
        0x28 => b"\x1b[B",
        0x2e => b"\x1b[3~",
        _ if code == 8 => b"\x7f",
        _ if code == 0 => b"",
        _ if (0xd800..=0xdbff).contains(&code) => {
            *high = Some(code);
            b""
        }
        _ => {
            let pair = high.take().into_iter().chain([code]);
            let ch = char::decode_utf16(pair)
                .last()
                .unwrap()
                .unwrap_or(char::REPLACEMENT_CHARACTER);
            ch.encode_utf8(buf).as_bytes()
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn console_editing_interrupt_escape_and_split_utf16() {
        let mut high = None;
        let mut buf = [0; 4];
        for (vk, code, ctrl, expected) in [
            (0x25, 0, false, "\x1b[D"),
            (8, 8, false, "\x7f"),
            (0x43, 3, true, "\x03"),
            (0, 0xd83d, false, ""),
            (0, 0xde00, false, "\u{1f600}"),
        ] {
            assert_eq!(
                encode_key(vk, code, ctrl, &mut high, &mut buf).unwrap(),
                expected.as_bytes()
            );
        }
        assert!(encode_key(0xdd, 0, true, &mut high, &mut buf).is_err());
        assert!(encode_key(0, 29, false, &mut high, &mut buf).is_err());
    }
}
