//! What the keys of the keyboard mean.

use x11rb::connection::Connection;
use x11rb::errors::ReplyError;
use x11rb::protocol::xproto::{ConnectionExt as _, KeyButMask};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Code {
    Tab,
    Enter,
    Escape,
    Backspace,
    Delete,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    F4,
    Char(char),
}

/// A key press.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Key {
    pub code: Code,
    /// The key itself, whatever it means.
    pub raw: u8,
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    /// The key was down already: it is held.
    pub held: bool,
}

/// The keysyms of each key.
pub(crate) struct Keymap {
    first: u8,
    per_key: usize,
    syms: Vec<u32>,
    num_lock: u16,
}

const XK_ISO_LEFT_TAB: u32 = 0xFE20;
const XK_NUM_LOCK: u32 = 0xFF7F;

impl Keymap {
    pub fn read(conn: &impl Connection) -> Result<Keymap, ReplyError> {
        let (first, last) = (conn.setup().min_keycode, conn.setup().max_keycode);
        let syms = conn.get_keyboard_mapping(first, last.saturating_sub(first).saturating_add(1))?;
        let modifiers = conn.get_modifier_mapping()?;
        let (syms, modifiers) = (syms.reply()?, modifiers.reply()?);
        let mut map =
            Keymap { first, per_key: syms.keysyms_per_keycode.max(1).into(), syms: syms.keysyms, num_lock: 0 };
        let per_modifier = modifiers.keycodes.len() / 8;
        for (i, keys) in modifiers.keycodes.chunks(per_modifier.max(1)).enumerate().take(8) {
            if keys.iter().any(|&k| k != 0 && map.sym(k, 0) == XK_NUM_LOCK) {
                map.num_lock |= 1 << i;
            }
        }
        Ok(map)
    }

    /// The keysym in `column` of a key: 0 and 1 are the first layout's without and with
    /// Shift, 2 and 3 the second's, 4 and 5 the first's with AltGr.
    fn sym(&self, key: u8, column: usize) -> u32 {
        let Some(row) = key.checked_sub(self.first) else { return 0 };
        if column >= self.per_key {
            return 0;
        }
        self.syms.get(usize::from(row) * self.per_key + column).copied().unwrap_or(0)
    }

    /// What pressing the key `raw` means with the modifiers in `state`.
    pub fn key(&self, raw: u8, state: u16, held: bool) -> Option<Key> {
        let on = |m: KeyButMask| state & u16::from(m) != 0;
        let (shift, ctrl, alt) = (on(KeyButMask::SHIFT), on(KeyButMask::CONTROL), on(KeyButMask::MOD1));
        let pick = |base: usize, shift: bool| {
            let sym = self.sym(raw, base + usize::from(shift));
            if sym != 0 {
                sym
            } else {
                self.sym(raw, base)
            }
        };
        let base = match state >> 13 & 3 {
            _ if on(KeyButMask::MOD5) => 4, // AltGr
            0 => 0,
            _ => 2,
        };
        let mut sym = pick(base, shift);
        if sym == 0 {
            sym = pick(0, shift);
        }
        // The number pad: digits with Num Lock, else arrows and the like.
        let pad = self.sym(raw, 1);
        if (0xFFAA..=0xFFB9).contains(&pad) && state & self.num_lock != 0 {
            sym = pick(0, !shift);
        }
        let mut code = meaning(sym)?;
        if let Code::Char(c) = code {
            if on(KeyButMask::LOCK) && c.is_alphabetic() {
                let mut other: Box<dyn Iterator<Item = char>> =
                    if shift { Box::new(c.to_lowercase()) } else { Box::new(c.to_uppercase()) };
                code = Code::Char(other.next().unwrap_or(c));
            }
            // Ctrl+C is the same key in a Greek or Cyrillic layout.
            if ctrl && !c.is_ascii() {
                let latin = [0, 2].iter().find_map(|&i| match meaning(self.sym(raw, i)) {
                    Some(Code::Char(c)) if c.is_ascii() => Some(c),
                    _ => None,
                });
                code = Code::Char(latin?);
            }
        }
        Some(Key { code, raw, shift: shift || sym == XK_ISO_LEFT_TAB, ctrl, alt, held })
    }
}

/// What a keysym means here.
fn meaning(sym: u32) -> Option<Code> {
    Some(match sym {
        0xFF09 | 0xFF89 | XK_ISO_LEFT_TAB => Code::Tab,
        0xFF0D | 0xFF8D => Code::Enter,
        0xFF1B => Code::Escape,
        0xFF08 => Code::Backspace,
        0xFFFF | 0xFF9F => Code::Delete,
        0xFF50 | 0xFF95 => Code::Home,
        0xFF51 | 0xFF96 => Code::Left,
        0xFF52 | 0xFF97 => Code::Up,
        0xFF53 | 0xFF98 => Code::Right,
        0xFF54 | 0xFF99 => Code::Down,
        0xFF55 | 0xFF9A => Code::PageUp,
        0xFF56 | 0xFF9B => Code::PageDown,
        0xFF57 | 0xFF9C => Code::End,
        0xFFC1 => Code::F4,
        0xFF80 => Code::Char(' '),
        // The pad's digits and signs are those characters plus 0xFF80.
        0xFFAA..=0xFFB9 => Code::Char(char::from((sym - 0xFF80) as u8)),
        0x20AC => Code::Char('€'),
        0x20..=0x7E | 0xA0..=0xFF => Code::Char(char::from(sym as u8)),
        0x0100_0100..=0x0110_FFFF => Code::Char(char::from_u32(sym - 0x0100_0000)?),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_have_a_meaning() {
        // Keycodes from 8: a, ö, the pad's 7, Tab.
        let syms = vec![
            0x61, 0x41, 0x06C6, 0x06E6, 0xE6, 0xC6, // a, A; Cyrillic; AltGr: æ
            0xF6, 0xD6, 0, 0, 0, 0, //
            0xFF95, 0xFFB7, 0, 0, 0, 0, //
            0xFF09, 0xFE20, 0, 0, 0, 0,
        ];
        let map = Keymap { first: 8, per_key: 6, syms, num_lock: 0x10 };
        let code = |raw, state| map.key(raw, state, false).map(|k| k.code);
        assert_eq!(code(8, 0), Some(Code::Char('a')));
        assert_eq!(code(8, 1), Some(Code::Char('A')));
        assert_eq!(code(8, 2), Some(Code::Char('A')));
        assert_eq!(code(8, 0x80), Some(Code::Char('æ')));
        assert_eq!(code(9, 1), Some(Code::Char('Ö')));
        assert_eq!((code(10, 0), code(10, 0x10)), (Some(Code::Home), Some(Code::Char('7'))));
        let back = map.key(11, 1, true).unwrap();
        assert!(back.code == Code::Tab && back.shift && back.held);
        assert_eq!((code(7, 0), code(200, 0)), (None, None));
    }
}
