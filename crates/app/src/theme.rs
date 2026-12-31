//! Colours and type. Only the treemap is colourful; the rest follows Windows 11.

use crate::disk::AGES;
use crate::kinds::COUNT;
use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Rect, Stroke, StrokeKind,
    Theme,
};
use fx_shell::Contrast;
use std::sync::{Arc, RwLock};

const fn hex(rgb: u32) -> Color32 {
    Color32::from_rgb((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8)
}

#[derive(Clone, PartialEq, Debug)]
pub struct Palette {
    /// Panels around the treemap.
    pub window: Color32,
    /// Behind the treemap: what shows in the gaps.
    pub ground: Color32,
    /// Folder frames, from the outermost in. Deeper ones repeat the last two.
    pub frames: [Color32; 4],
    pub text: Color32,
    pub quiet: Color32,
    pub line: Color32,
    pub hover: Color32,
    pub selected: Color32,
    /// Windows' default accent colour, for selection and focus.
    pub accent: Color32,
    /// Bars in lists.
    pub bar: Color32,
    /// Around whatever has a background, if that alone is not clear enough.
    pub edge: Option<Color32>,
    /// Indexed by `Kind`. Any two may touch in a treemap, so every pair was
    /// checked for normal vision, protanopia, deuteranopia and tritanopia.
    pub kinds: [Color32; COUNT],
    /// Newest first. Old files stand out most.
    pub ages: [Color32; AGES],
}

impl Palette {
    /// The part of a bar that is not full.
    pub fn track(&self) -> Color32 {
        if self.edge.is_some() { self.line } else { mix(self.window, self.text, 0.14) }
    }

    /// Text that leads somewhere.
    pub fn link(&self) -> Color32 {
        if self.edge.is_some() { self.text } else { self.accent }
    }

    /// In a contrast theme, a link has no colour of its own to know it by.
    pub fn link_text(&self, text: String) -> egui::RichText {
        let text = egui::RichText::new(text).color(self.link());
        if self.edge.is_some() { text.underline() } else { text }
    }

    /// Around what has the keyboard. Not the same as around what is selected.
    pub fn focus(&self) -> Color32 {
        self.edge.unwrap_or(self.accent)
    }
}

//                 program  video    media    document archive  game     other
const DARK: Palette = Palette {
    window: hex(0x202020),
    ground: hex(0x181818),
    frames: [hex(0x323232), hex(0x3c3c3c), hex(0x464646), hex(0x3c3c3c)],
    text: hex(0xffffff),
    quiet: hex(0xb4b4b4),
    line: hex(0x353535),
    hover: hex(0x2d2d2d),
    selected: hex(0x37393b),
    accent: hex(0x4cc2ff),
    bar: hex(0x8a8a8a),
    edge: None,
    kinds: [
        hex(0x51c6b1),
        hex(0x2d82d1),
        hex(0xbf5d8f),
        hex(0x908213),
        hex(0xfb915d),
        hex(0xbf9aff),
        hex(0x515356),
    ],
    ages: [hex(0x1757ac), hex(0x2370cd), hex(0x338ced), hex(0x6aabf1), hex(0x9dc8f7), hex(0xcce3fd)],
};

const LIGHT: Palette = Palette {
    window: hex(0xf3f3f3),
    ground: hex(0xffffff),
    frames: [hex(0xe4e4e4), hex(0xd8d8d8), hex(0xcccccc), hex(0xd8d8d8)],
    text: hex(0x1a1a1a),
    quiet: hex(0x5d5d5d),
    line: hex(0xe0e0e0),
    hover: hex(0xeaeaea),
    selected: hex(0xe2e6ea),
    accent: hex(0x005fb8),
    bar: hex(0x8a8a8a),
    edge: None,
    kinds: [
        hex(0x027b60),
        hex(0x3799f2),
        hex(0xdf6aa7),
        hex(0xa09602),
        hex(0xb7440e),
        hex(0x7955a4),
        hex(0xbcbec0),
    ],
    ages: [hex(0x84b9f3), hex(0x519ced), hex(0x257de0), hex(0x1b64be), hex(0x0f4a96), hex(0x0a2c5c)],
};

/// The one for a contrast theme of Windows, which goes before the others.
static CONTRAST: RwLock<Option<&Palette>> = RwLock::new(None);

pub fn palette(dark: bool) -> &'static Palette {
    if let Some(palette) = *CONTRAST.read().expect("no panic") {
        return palette;
    }
    if dark { &DARK } else { &LIGHT }
}

pub fn has_contrast() -> bool {
    CONTRAST.read().expect("no panic").is_some()
}

/// Uses the colours of a contrast theme from now on, or those of the app again.
/// Gives the theme that is closest to it.
pub fn follow(ctx: &egui::Context, contrast: Option<Contrast>) -> Option<Theme> {
    let palette = contrast.map(for_contrast);
    let closest = palette.as_ref().map(|p| if is_dark(p.window) { Theme::Dark } else { Theme::Light });
    // It stays in memory for good, but nobody changes it often enough for that to matter.
    *CONTRAST.write().expect("no panic") = palette.map(|p| &*Box::leak(Box::new(p)));
    apply_palettes(ctx);
    closest
}

fn is_dark(window: Color32) -> bool {
    contrast(window, Color32::WHITE) > contrast(window, Color32::BLACK)
}

/// Windows has only a few colours for contrast themes. The others are mixed
/// from them, or changed until they can be told apart.
fn for_contrast(theme: Contrast) -> Palette {
    let [window, text, selected] =
        [theme.window, theme.text, theme.selected].map(|[r, g, b]| Color32::from_rgb(r, g, b));
    let usual = if is_dark(window) { &DARK } else { &LIGHT };
    // As much as text needs, or nearly as much as there is.
    let least = 7.0_f32.min(contrast(text, window) * 0.8);
    let steps = |most: f32| (0..=20).map(move |i| most * i as f32 / 20.0);
    // As far away from the window as text allows.
    let behind_text = |color: Color32, most: f32| {
        let fills = steps(most).map(|t| mix(window, color, t));
        fills.take_while(|&fill| contrast(text, fill) >= least).last().unwrap_or(window)
    };
    // As close to its own colour as can be told from the window.
    let clear = |color: Color32| {
        let mut inks = steps(1.0).map(|t| mix(color, text, t));
        inks.find(|&ink| contrast(ink, window) >= 3.0).unwrap_or(text)
    };
    Palette {
        window,
        ground: window,
        frames: [0.14, 0.2, 0.26, 0.2].map(|most| behind_text(text, most)),
        text,
        quiet: text,
        line: clear(window),
        hover: behind_text(text, 0.12),
        selected: behind_text(selected, 0.4),
        accent: clear(selected),
        bar: text,
        edge: Some(text),
        kinds: usual.kinds.map(clear),
        ages: usual.ages.map(clear),
    }
}

/// The background of a row that is selected, or that the mouse is at.
pub fn plate(
    painter: &egui::Painter,
    rect: Rect,
    radius: u8,
    selected: bool,
    hovered: bool,
    palette: &Palette,
) {
    if !selected && !hovered {
        return;
    }
    painter.rect_filled(rect, radius, if selected { palette.selected } else { palette.hover });
    if let Some(edge) = palette.edge {
        let edge = Stroke::new(1.0, if selected { palette.accent } else { edge });
        painter.rect_stroke(rect, radius, edge, StrokeKind::Inside);
    }
}

/// Mixes two opaque colours: 0 gives `a`, 1 gives `b`.
pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let m = |a: u8, b: u8| (f32::from(a) + (f32::from(b) - f32::from(a)) * t).round() as u8;
    Color32::from_rgb(m(a.r(), b.r()), m(a.g(), b.g()), m(a.b(), b.b()))
}

fn luminance(c: Color32) -> f32 {
    let l = |v: u8| {
        let v = f32::from(v) / 255.0;
        if v <= 0.040_45 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * l(c.r()) + 0.7152 * l(c.g()) + 0.0722 * l(c.b())
}

pub fn contrast(a: Color32, b: Color32) -> f32 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// Black or white, whichever reads better on `fill`.
pub fn ink_on(fill: Color32) -> Color32 {
    let (dark, light) = (hex(0x101010), Color32::WHITE);
    if contrast(fill, dark) >= contrast(fill, light) { dark } else { light }
}

pub fn regular(size: f32) -> FontId {
    FontId::new(size, FontFamily::Proportional)
}

pub fn strong(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("strong".into()))
}

/// Font files with the weights to use: Windows 11, Windows 10, macOS, then Linux for development.
const FONTS: [(&str, &str, bool); 4] = [
    (r"C:\Windows\Fonts\SegUIVar.ttf", r"C:\Windows\Fonts\SegUIVar.ttf", true),
    (r"C:\Windows\Fonts\segoeui.ttf", r"C:\Windows\Fonts\seguisb.ttf", false),
    ("/System/Library/Fonts/SFNS.ttf", "/System/Library/Fonts/SFNS.ttf", true),
    (
        "/usr/share/fonts/opentype/inter/Inter-Regular.otf",
        "/usr/share/fonts/opentype/inter/Inter-SemiBold.otf",
        false,
    ),
];

fn fonts() -> FontDefinitions {
    let mut fonts = FontDefinitions::default();
    let fallback = fonts.families[&FontFamily::Proportional].clone();
    let mut strong = fallback.clone();
    for (regular, bold, variable) in FONTS {
        let (Ok(regular), Ok(bold)) = (std::fs::read(regular), std::fs::read(bold)) else { continue };
        let (mut regular, mut bold) = (FontData::from_owned(regular), FontData::from_owned(bold));
        if cfg!(target_os = "macos") {
            // Without this, the letters stand as close together as in large headings.
            for font in [&mut regular, &mut bold] {
                font.tweak.coords.push(b"opsz", 17.0);
            }
        }
        if variable {
            bold.tweak.coords.push(b"wght", 600.0);
        }
        fonts.font_data.insert("ui".into(), Arc::new(regular));
        fonts.font_data.insert("ui strong".into(), Arc::new(bold));
        fonts.families.get_mut(&FontFamily::Proportional).expect("built in").insert(0, "ui".into());
        strong.insert(0, "ui strong".into());
        break;
    }
    fonts.families.insert(FontFamily::Name("strong".into()), strong);
    fonts
}

pub fn apply(ctx: &egui::Context) {
    ctx.set_fonts(fonts());
    apply_palettes(ctx);
}

fn apply_palettes(ctx: &egui::Context) {
    for theme in [Theme::Dark, Theme::Light] {
        let p = palette(theme == Theme::Dark);
        ctx.style_mut_of(theme, |style| {
            use egui::TextStyle::{Body, Button, Heading, Small};
            style.text_styles.insert(Body, regular(13.0));
            style.text_styles.insert(Button, regular(13.0));
            style.text_styles.insert(Small, regular(12.0));
            style.text_styles.insert(Heading, strong(20.0));
            style.spacing.item_spacing = egui::vec2(8.0, 6.0);
            style.spacing.button_padding = egui::vec2(10.0, 5.0);
            style.interaction.tooltip_delay = 0.25;
            style.interaction.selectable_labels = false;
            let v = &mut style.visuals;
            v.panel_fill = p.window;
            v.window_fill = p.window;
            v.window_stroke = Stroke::new(1.0, p.line);
            v.window_corner_radius = CornerRadius::same(8);
            v.menu_corner_radius = CornerRadius::same(6);
            v.weak_text_color = Some(p.quiet);
            v.selection.bg_fill = p.selected;
            v.selection.stroke = Stroke::new(1.0, p.text);
            if p.edge.is_some() {
                // Behind text to type.
                v.extreme_bg_color = p.window;
            }
            let w = &mut v.widgets;
            w.noninteractive.bg_stroke = Stroke::new(1.0, p.line);
            w.noninteractive.fg_stroke = Stroke::new(1.0, p.text);
            for (state, fill) in [
                (&mut w.inactive, mix(p.window, p.text, 0.06)),
                (&mut w.hovered, mix(p.window, p.text, 0.10)),
                (&mut w.active, mix(p.window, p.text, 0.04)),
                (&mut w.open, mix(p.window, p.text, 0.08)),
            ] {
                // Checkboxes and handles are small, so they need more contrast than buttons.
                state.bg_fill = mix(fill, p.text, 0.16);
                state.weak_bg_fill = fill;
                state.bg_stroke = p.edge.map_or(Stroke::NONE, |edge| Stroke::new(1.0, edge));
                state.fg_stroke = Stroke::new(1.0, p.text);
                state.corner_radius = CornerRadius::same(4);
                state.expansion = 0.0;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contrast_themes_stay_clear() {
        // Those of Windows 11, and the black and the white one of before.
        for [window, text, selected] in [
            [0x202020, 0xffffff, 0x8ee3f0],
            [0xfffaef, 0x3d3d3d, 0x903909],
            [0x2d3236, 0xffffff, 0xa1bfde],
            [0x000000, 0xffffff, 0xd6b4fd],
            [0x000000, 0xffffff, 0x1aebff],
            [0xffffff, 0x000000, 0x37006e],
        ] {
            let rgb = |color: u32| <[u8; 3]>::try_from(&color.to_be_bytes()[1..]).unwrap();
            let theme = Contrast { window: rgb(window), text: rgb(text), selected: rgb(selected) };
            let p = for_contrast(theme);
            assert_eq!((p.window, p.text, p.accent), (hex(window), hex(text), hex(selected)));
            for back in [p.hover, p.selected].iter().chain(&p.frames) {
                assert!(contrast(p.text, *back) >= 7.0, "{back:?} in {window:x}");
                assert_ne!(*back, p.window);
            }
            for fill in p.kinds.iter().chain(&p.ages).chain([&p.line, &p.accent, &p.bar]) {
                assert!(contrast(*fill, p.window) >= 3.0, "{fill:?} in {window:x}");
                assert!(contrast(ink_on(*fill), *fill) >= 4.5, "{fill:?} in {window:x}");
            }
            // All of a bar can be seen, and how much of it is full.
            assert!(contrast(p.line, p.bar) >= 1.8, "{window:x}");
        }
    }

    #[test]
    fn text_is_readable_everywhere() {
        for p in [&DARK, &LIGHT] {
            for back in [p.window, p.ground, p.hover, p.selected].iter().chain(&p.frames) {
                assert!(contrast(p.text, *back) >= 7.0, "{back:?}");
            }
            assert!(contrast(p.quiet, p.window) >= 4.5 && contrast(p.quiet, p.selected) >= 4.5);
            assert!(contrast(p.link(), p.window) >= 4.5);
            for fill in p.kinds.iter().chain(&p.ages) {
                assert!(contrast(ink_on(*fill), *fill) >= 4.5, "{fill:?} {}", contrast(ink_on(*fill), *fill));
            }
        }
    }
}
