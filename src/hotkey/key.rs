use std::fmt;

use super::combo::{ModType, Side};

const UNKNOWN_WIRE_PREFIX: u16 = 0x8000;

/// Platform-neutral key identity used by the hotkey core.
///
/// Platform providers map OS-specific keycodes to this enum at the boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Key {
    F(u8),
    Char(char),
    Digit(u8),
    Space,
    Tab,
    Escape,
    Return,
    Delete,
    Backspace,
    ArrowUp,
    ArrowDown,
    ArrowLeft,
    ArrowRight,
    Punct(char),
    Modifier(ModType, Side),
    Unknown(u16),
}

impl Key {
    pub fn modifier(self) -> Option<(ModType, Side)> {
        match self {
            Self::Modifier(ty, side) => Some((ty, side)),
            _ => None,
        }
    }

    pub fn wire_code(self) -> u16 {
        match self {
            Self::F(n @ 1..=20) => 0x0100 + n as u16,
            Self::Char(c @ 'a'..='z') => c as u16,
            Self::Digit(n @ 0..=9) => b'0' as u16 + n as u16,
            Self::Space => 0x0020,
            Self::Tab => 0x0009,
            Self::Escape => 0x001b,
            Self::Return => 0x000d,
            Self::Delete => 0x007f,
            Self::Backspace => 0x0008,
            Self::ArrowUp => 0x0201,
            Self::ArrowDown => 0x0202,
            Self::ArrowLeft => 0x0203,
            Self::ArrowRight => 0x0204,
            Self::Punct(c) => c as u16,
            Self::Modifier(ModType::Cmd, Side::Left) => 0x0301,
            Self::Modifier(ModType::Cmd, Side::Right) => 0x0302,
            Self::Modifier(ModType::Ctrl, Side::Left) => 0x0303,
            Self::Modifier(ModType::Ctrl, Side::Right) => 0x0304,
            Self::Modifier(ModType::Opt, Side::Left) => 0x0305,
            Self::Modifier(ModType::Opt, Side::Right) => 0x0306,
            Self::Modifier(ModType::Shift, Side::Left) => 0x0307,
            Self::Modifier(ModType::Shift, Side::Right) => 0x0308,
            Self::Unknown(code) => UNKNOWN_WIRE_PREFIX | code,
            _ => 0xffff,
        }
    }

    pub fn from_wire_code(code: u16) -> Self {
        if code & UNKNOWN_WIRE_PREFIX != 0 {
            return Self::Unknown(code & !UNKNOWN_WIRE_PREFIX);
        }
        match code {
            0x0101..=0x0114 => Self::F((code - 0x0100) as u8),
            0x0061..=0x007a => Self::Char(char::from_u32(code as u32).unwrap()),
            0x0030..=0x0039 => Self::Digit((code - 0x0030) as u8),
            0x0020 => Self::Space,
            0x0009 => Self::Tab,
            0x001b => Self::Escape,
            0x000d => Self::Return,
            0x007f => Self::Delete,
            0x0008 => Self::Backspace,
            0x0201 => Self::ArrowUp,
            0x0202 => Self::ArrowDown,
            0x0203 => Self::ArrowLeft,
            0x0204 => Self::ArrowRight,
            0x0301 => Self::Modifier(ModType::Cmd, Side::Left),
            0x0302 => Self::Modifier(ModType::Cmd, Side::Right),
            0x0303 => Self::Modifier(ModType::Ctrl, Side::Left),
            0x0304 => Self::Modifier(ModType::Ctrl, Side::Right),
            0x0305 => Self::Modifier(ModType::Opt, Side::Left),
            0x0306 => Self::Modifier(ModType::Opt, Side::Right),
            0x0307 => Self::Modifier(ModType::Shift, Side::Left),
            0x0308 => Self::Modifier(ModType::Shift, Side::Right),
            code @ (0x0021 | 0x0027 | 0x002c | 0x002d | 0x002e | 0x002f | 0x003b | 0x003d
            | 0x005b | 0x005c | 0x005d | 0x0060) => {
                Self::Punct(char::from_u32(code as u32).unwrap())
            }
            other => Self::Unknown(other),
        }
    }
}

// 非修饰键只登记一次。物理键码、平台无关的 Key 和配置中的规范名称必须对应。
macro_rules! named_keys {
    ($($code:literal => $key:ident $(($arg:literal))? => $name:literal),+ $(,)?) => {
        impl Key {
            pub fn name(self) -> Option<&'static str> {
                match self {
                    $(Self::$key $(($arg))? => Some($name),)+
                    _ => None,
                }
            }
        }

        pub fn key_from_name(name: &str) -> Option<Key> {
            match name {
                "esc" => Some(Key::Escape),
                $($name => Some(Key::$key $(($arg))?),)+
                _ => None,
            }
        }

        pub fn key_from_macos_keycode(code: u16) -> Key {
            match code {
                $($code => Key::$key $(($arg))?,)+
                0x37 => Key::Modifier(ModType::Cmd, Side::Left),
                0x36 => Key::Modifier(ModType::Cmd, Side::Right),
                0x38 => Key::Modifier(ModType::Shift, Side::Left),
                0x3C => Key::Modifier(ModType::Shift, Side::Right),
                0x3A => Key::Modifier(ModType::Opt, Side::Left),
                0x3D => Key::Modifier(ModType::Opt, Side::Right),
                0x3B => Key::Modifier(ModType::Ctrl, Side::Left),
                0x3E => Key::Modifier(ModType::Ctrl, Side::Right),
                other => Key::Unknown(other),
            }
        }
    };
}

named_keys! {
    0x7A => F(1) => "f1",
    0x78 => F(2) => "f2",
    0x63 => F(3) => "f3",
    0x76 => F(4) => "f4",
    0x60 => F(5) => "f5",
    0x61 => F(6) => "f6",
    0x62 => F(7) => "f7",
    0x64 => F(8) => "f8",
    0x65 => F(9) => "f9",
    0x6D => F(10) => "f10",
    0x67 => F(11) => "f11",
    0x6F => F(12) => "f12",
    0x69 => F(13) => "f13",
    0x6B => F(14) => "f14",
    0x71 => F(15) => "f15",
    0x6A => F(16) => "f16",
    0x40 => F(17) => "f17",
    0x4F => F(18) => "f18",
    0x50 => F(19) => "f19",
    0x5A => F(20) => "f20",
    0x00 => Char('a') => "a",
    0x0B => Char('b') => "b",
    0x08 => Char('c') => "c",
    0x02 => Char('d') => "d",
    0x0E => Char('e') => "e",
    0x03 => Char('f') => "f",
    0x05 => Char('g') => "g",
    0x04 => Char('h') => "h",
    0x22 => Char('i') => "i",
    0x26 => Char('j') => "j",
    0x28 => Char('k') => "k",
    0x25 => Char('l') => "l",
    0x2E => Char('m') => "m",
    0x2D => Char('n') => "n",
    0x1F => Char('o') => "o",
    0x23 => Char('p') => "p",
    0x0C => Char('q') => "q",
    0x0F => Char('r') => "r",
    0x01 => Char('s') => "s",
    0x11 => Char('t') => "t",
    0x20 => Char('u') => "u",
    0x09 => Char('v') => "v",
    0x0D => Char('w') => "w",
    0x07 => Char('x') => "x",
    0x10 => Char('y') => "y",
    0x06 => Char('z') => "z",
    0x1D => Digit(0) => "0",
    0x12 => Digit(1) => "1",
    0x13 => Digit(2) => "2",
    0x14 => Digit(3) => "3",
    0x15 => Digit(4) => "4",
    0x17 => Digit(5) => "5",
    0x16 => Digit(6) => "6",
    0x1A => Digit(7) => "7",
    0x1C => Digit(8) => "8",
    0x19 => Digit(9) => "9",
    0x31 => Space => "space",
    0x30 => Tab => "tab",
    0x24 => Return => "return",
    0x35 => Escape => "escape",
    0x33 => Backspace => "backspace",
    0x75 => Delete => "delete",
    0x7E => ArrowUp => "up",
    0x7D => ArrowDown => "down",
    0x7B => ArrowLeft => "left",
    0x7C => ArrowRight => "right",
    0x29 => Punct(';') => ";",
    0x2B => Punct(',') => ",",
    0x2F => Punct('.') => ".",
    0x2C => Punct('/') => "/",
    0x2A => Punct('\\') => "\\",
    0x21 => Punct('[') => "[",
    0x1E => Punct(']') => "]",
    0x27 => Punct('\'') => "'",
    0x32 => Punct('`') => "`",
    0x1B => Punct('-') => "-",
    0x18 => Punct('=') => "=",
}

impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.name() {
            Some(name) => f.write_str(name),
            None => write!(f, "unknown({:#x})", self.wire_code()),
        }
    }
}
