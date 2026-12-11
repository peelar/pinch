//! Crisp neutral surfaces with acid accents; chrome stays dark in both appearances.

use rune::Color;

fn rgb(hex: u32) -> Color {
    rgba(hex << 8 | 0xff)
}

/// `0xrrggbbaa` in sRGB. Rune colours are linear-light, so decode the channels.
fn rgba(hex: u32) -> Color {
    let channel = |shift: u32| {
        let c = ((hex >> shift) & 0xff) as f32 / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    Color {
        r: channel(24),
        g: channel(16),
        b: channel(8),
        a: (hex & 0xff) as f32 / 255.0,
    }
}

#[derive(Clone, Copy)]
pub struct Theme {
    /// The window's background.
    pub tint: Color,
    pub text: Color,
    pub accent: Color,
    pub on_accent: Color,
    pub muted: Color,
    pub faint: Color,
    pub hover: Color,
    pub card: Color,
    pub border: Color,
    pub running: Color,
    pub stale: Color,
    pub danger: Color,
    pub on_danger: Color,
}

pub fn dark() -> Theme {
    Theme {
        tint: rgb(0x080a09),
        accent: rgb(0xd7ff3f),
        on_accent: rgb(0x10120d),
        text: rgb(0xf7f8f7),
        muted: rgb(0xc5c9c7),
        faint: rgb(0xa4aaa7),
        hover: rgba(0xd7ff3f20),
        card: rgb(0x171b19),
        border: rgb(0x3d4440),
        running: rgb(0xd7ff3f),
        stale: rgb(0xffb000),
        danger: rgb(0xff5269),
        on_danger: rgb(0x10120d),
    }
}

pub fn light() -> Theme {
    Theme {
        tint: rgb(0xf6f7f7),
        accent: rgb(0xd7ff3f),
        on_accent: rgb(0x10120d),
        text: rgb(0x10120d),
        muted: rgb(0x343a37),
        faint: rgb(0x4b534f),
        hover: rgba(0xc8ff0040),
        card: rgb(0xffffff),
        border: rgb(0xb9c1bc),
        running: rgb(0x287900),
        stale: rgb(0x925300),
        danger: rgb(0xc11538),
        on_danger: rgb(0xffffff),
    }
}

impl Theme {
    pub fn for_dark(dark: bool) -> Self {
        if dark { self::dark() } else { light() }
    }
}
