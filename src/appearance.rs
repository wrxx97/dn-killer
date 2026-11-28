use gpui::{App, Global, Rgba, rgb, rgba};
use gpui_component::Theme;

use crate::config::Settings;

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct WindowStyle {
    opacity: u8,
    font_color: u32,
}

impl Global for WindowStyle {}

impl WindowStyle {
    pub fn current(cx: &App) -> Self {
        *cx.global::<Self>()
    }

    pub fn apply(settings: &Settings, cx: &mut App) {
        let style = Self {
            opacity: settings.opacity,
            font_color: settings.font_color,
        };
        let previous = cx.try_global::<Self>().copied();
        if previous == Some(style) {
            return;
        }
        cx.set_global(style);
        if previous.is_none_or(|previous| previous.font_color != style.font_color) {
            let foreground = style.foreground();
            let text = foreground.into();
            let light_text =
                foreground.r * 0.2126 + foreground.g * 0.7152 + foreground.b * 0.0722 >= 0.5;
            Theme::update(cx, |theme| {
                theme.foreground = text;
                theme.muted_foreground = text;
                theme.accent_foreground = text;
                theme.secondary_foreground = text;
                theme.popover_foreground = text;
                theme.list_highlight_foreground = text;
                theme.button_foreground = text;
                theme.button_primary_foreground = text;
                theme.button_danger_foreground = text;
                // Keep primary action labels legible with the configured text color.
                let [normal, hover, active] = if light_text {
                    [0x284978, 0x31588f, 0x203d66]
                } else {
                    [0xcde3ff, 0xe1eeff, 0xb8d5fa]
                };
                theme.button_primary = rgb(normal).into();
                theme.button_primary_hover = rgb(hover).into();
                theme.button_primary_active = rgb(active).into();
            });
        } else {
            cx.refresh_windows();
        }
    }

    pub fn background(self) -> Rgba {
        self.surface(0x111824ff)
    }

    pub fn foreground(self) -> Rgba {
        rgb(self.font_color)
    }

    pub fn surface(self, color: u32) -> Rgba {
        let alpha = (color & 0xff) * u32::from(self.opacity) / 100;
        rgba((color & !0xff) | alpha)
    }
}
