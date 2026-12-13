//! shadcn/ui color tokens (neutral base color).

use gpui::{Hsla, rgb, rgba};

#[derive(Clone, Copy)]
pub struct Theme {
    pub popover: Hsla,
    pub popover_foreground: Hsla,
    pub muted_foreground: Hsla,
    pub destructive: Hsla,
    pub border: Hsla,
    /// Outline button.
    pub button_border: Hsla,
    pub button_bg: Hsla,
    pub button_hover: Hsla,
    /// Ghost button hover.
    pub ghost_hover: Hsla,
}

impl Theme {
    pub fn dark() -> Self {
        Self {
            popover: rgb(0x171717).into(),
            popover_foreground: rgb(0xfafafa).into(),
            muted_foreground: rgb(0xa1a1a1).into(),
            destructive: rgb(0xff6467).into(),
            border: rgba(0xffffff1a).into(),
            button_border: rgba(0xffffff26).into(),
            button_bg: rgba(0xffffff0b).into(),
            button_hover: rgba(0xffffff14).into(),
            ghost_hover: rgba(0xffffff14).into(),
        }
    }

    pub fn light() -> Self {
        Self {
            popover: rgb(0xffffff).into(),
            popover_foreground: rgb(0x0a0a0a).into(),
            muted_foreground: rgb(0x737373).into(),
            destructive: rgb(0xe7000b).into(),
            border: rgb(0xe5e5e5).into(),
            button_border: rgb(0xe5e5e5).into(),
            button_bg: rgb(0xffffff).into(),
            button_hover: rgb(0xf5f5f5).into(),
            ghost_hover: rgb(0xf5f5f5).into(),
        }
    }
}
