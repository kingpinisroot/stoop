//! Colors and shapes. Surfaces are only distinguished from each other by brightness, not by borders.

use iced::{
    Background, Border, Color, Font, Shadow, Theme,
    border::rounded,
    font::Weight,
    overlay::menu,
    theme::Palette,
    widget::{button, container, pick_list, progress_bar, scrollable, text_input, toggler},
};

pub const BASE: Color = Color::from_rgb8(0x14, 0x11, 0x1B);
pub const SURFACE: Color = Color::from_rgb8(0x1E, 0x1A, 0x28);
pub const RAISED: Color = Color::from_rgb8(0x2C, 0x26, 0x3B);
pub const HOVER: Color = Color::from_rgb8(0x38, 0x31, 0x4B);
pub const TEXT: Color = Color::from_rgb8(0xED, 0xE9, 0xF6);
pub const MUTED: Color = Color::from_rgb8(0xA7, 0x9F, 0xBA);
pub const ACCENT: Color = Color::from_rgb8(0xA7, 0x8B, 0xFA);
pub const DEEP: Color = Color::from_rgb8(0x5B, 0x3F, 0xD6);
pub const AMBER: Color = Color::from_rgb8(0xF5, 0xB4, 0x54);
pub const DANGER: Color = Color::from_rgb8(0xC9, 0x34, 0x3A);
pub const DANGER_TEXT: Color = Color::from_rgb8(0xFF, 0x9A, 0x9C);
pub const GREEN: Color = Color::from_rgb8(0x7F, 0xD8, 0xA8);

pub const FONT: Font = Font::with_name("Adwaita Sans");
pub const BOLD: Font = Font { weight: Weight::Semibold, ..FONT };

pub fn theme() -> Theme {
    let palette = Palette { background: BASE, text: TEXT, primary: ACCENT, success: GREEN, warning: AMBER, danger: DANGER };
    Theme::custom("stoop", palette)
}

pub fn window(_: &Theme) -> container::Style {
    container::Style { background: Some(BASE.into()), border: rounded(16), text_color: Some(TEXT), ..Default::default() }
}

pub fn card(_: &Theme) -> container::Style {
    container::Style { background: Some(SURFACE.into()), border: rounded(14), ..Default::default() }
}

/// Small badge. The color is never alone, there is always a word in it too.
pub fn badge(color: Color) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(color.scale_alpha(0.16).into()),
        text_color: Some(color),
        border: rounded(6),
        ..Default::default()
    }
}

/// Button from a surface, a lighter one on hover and a text color.
pub fn fill(normal: Color, hovered: Color, text: Color, radius: f32) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let (background, text) = match status {
            button::Status::Active => (normal, text),
            button::Status::Hovered | button::Status::Pressed => (hovered, text),
            button::Status::Disabled => (normal, text.scale_alpha(0.45)),
        };
        button::Style {
            background: Some(background.into()),
            text_color: text,
            border: rounded(radius),
            shadow: Shadow::default(),
            snap: true,
        }
    }
}

pub fn input(_: &Theme, status: text_input::Status) -> text_input::Style {
    let focused = matches!(status, text_input::Status::Focused { .. });
    text_input::Style {
        background: SURFACE.into(),
        // The border only appears with keyboard focus.
        border: Border { color: if focused { ACCENT } else { Color::TRANSPARENT }, width: 1.5, radius: 12.into() },
        icon: MUTED,
        placeholder: MUTED,
        value: TEXT,
        selection: DEEP,
    }
}

/// A text field on a card
pub fn field(theme: &Theme, status: text_input::Status) -> text_input::Style {
    let mut style = input(theme, status);
    (style.background, style.border.radius) = (RAISED.into(), 9.into());
    if matches!(status, text_input::Status::Disabled) {
        (style.value, style.placeholder) = (style.value.scale_alpha(0.45), style.placeholder.scale_alpha(0.45));
    }
    style
}

pub fn picker(_: &Theme, status: pick_list::Status) -> pick_list::Style {
    let background = if matches!(status, pick_list::Status::Active) { RAISED } else { HOVER };
    pick_list::Style { text_color: TEXT, placeholder_color: MUTED, handle_color: MUTED, background: background.into(), border: rounded(8) }
}

pub fn menu(_: &Theme) -> menu::Style {
    menu::Style {
        background: RAISED.into(),
        border: rounded(8),
        text_color: TEXT,
        selected_text_color: TEXT,
        selected_background: DEEP.into(),
        shadow: Shadow { color: Color::BLACK.scale_alpha(0.4), offset: [0.0, 4.0].into(), blur_radius: 16.0 },
    }
}

/// Text next to the floating orb. It must be readable on any window.
pub fn bubble(_: &Theme) -> container::Style {
    container::Style { background: Some(SURFACE.into()), text_color: Some(TEXT), border: rounded(14), ..Default::default() }
}

/// The answer below the floating orb. The rim sets it apart from a dark window.
pub fn answer(theme: &Theme) -> container::Style {
    container::Style { border: Border { color: HOVER, width: 1.0, radius: 14.into() }, ..bubble(theme) }
}

pub fn switch(_: &Theme, status: toggler::Status) -> toggler::Style {
    let (on, dim) = match status {
        toggler::Status::Active { is_toggled } | toggler::Status::Hovered { is_toggled } => (is_toggled, 1.0),
        toggler::Status::Disabled { is_toggled } => (is_toggled, 0.45),
    };
    toggler::Style {
        background: if on { ACCENT } else { HOVER }.scale_alpha(dim).into(),
        background_border_width: 0.0,
        background_border_color: Color::TRANSPARENT,
        foreground: if on { BASE } else { MUTED }.scale_alpha(dim).into(),
        foreground_border_width: 0.0,
        foreground_border_color: Color::TRANSPARENT,
        text_color: Some(TEXT.scale_alpha(dim)),
        border_radius: None,
        padding_ratio: 0.18,
    }
}

pub fn progress(_: &Theme) -> progress_bar::Style {
    progress_bar::Style { background: RAISED.into(), bar: ACCENT.into(), border: rounded(3) }
}

pub fn scroll(theme: &Theme, status: scrollable::Status) -> scrollable::Style {
    let mut style = scrollable::default(theme, status);
    style.container = container::Style::default();
    for rail in [&mut style.vertical_rail, &mut style.horizontal_rail] {
        rail.background = None;
        rail.scroller.background = Background::Color(HOVER);
    }
    style
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_is_readable_on_every_surface() {
        let pairs = [
            (TEXT, BASE),
            (TEXT, SURFACE),
            (TEXT, RAISED),
            (TEXT, HOVER),
            (Color::WHITE, DANGER),
            (TEXT, DEEP),
            (MUTED, BASE),
            (MUTED, SURFACE),
            (MUTED, RAISED),
            (AMBER, SURFACE),
            (AMBER, BASE),
            (GREEN, SURFACE),
            (GREEN, BASE),
            (GREEN, RAISED),
            (ACCENT, RAISED),
            (ACCENT, HOVER),
            (DANGER_TEXT, RAISED),
            (DANGER_TEXT, HOVER),
            (DANGER_TEXT, SURFACE),
            (DANGER_TEXT, BASE),
            (BASE, ACCENT),
        ];
        for (text, background) in pairs {
            let contrast = text.relative_contrast(background);
            assert!(contrast >= 4.5, "{text} on {background}: {contrast:.1}");
        }
    }
}
