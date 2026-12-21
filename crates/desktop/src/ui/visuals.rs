//! Shared colors, theme construction and icon glyphs.
use super::*;

#[derive(Clone, Copy)]
pub(in super::super) struct Palette {
    pub background: Color,
    pub sidebar: Color,
    pub foreground: Color,
    pub secondary: Color,
    pub muted: Color,
    pub accent: Color,
    pub border: Color,
    pub card: Color,
}
impl Palette {
    /// The foreground at `alpha` over the page background, resolved to an opaque colour: iced
    /// blends translucent colours in linear light, so CSS's sRGB ink ladder would read too bright.
    pub fn ink(&self, alpha: f32) -> Color {
        appearance::srgb_mix(self.background, self.foreground, alpha)
    }
}
pub(super) const fn hex(value: u32) -> Color {
    Color::from_rgb(
        ((value >> 16) & 255) as f32 / 255.0,
        ((value >> 8) & 255) as f32 / 255.0,
        (value & 255) as f32 / 255.0,
    )
}
pub(in super::super) fn palette(dark: bool) -> Palette {
    appearance::palette(dark)
}
pub(in super::super) fn theme_for(dark: bool) -> Theme {
    let p = palette(dark);
    let palette = iced::theme::Palette {
        background: p.background,
        text: p.foreground,
        primary: shell_art::accent().fill(),
        success: if dark { hex(0x3fb950) } else { hex(0x1f8a65) },
        danger: if dark { hex(0xf85149) } else { hex(0xcf222e) },
        warning: hex(0xc08532),
    };
    Theme::custom_with_fn(
        if dark { "Nous Dark" } else { "Nous Light" },
        palette,
        move |palette| {
            // Iced derives its surface steps by lightening the base in Oklch with the hue kept, which
            // on the navy stage turns every field, scrollbar and pick list saturated blue. The
            // redesign's steps are its neutral ink ladder over the ground, mixed in sRGB.
            use iced::theme::palette::{Background, Extended, Pair, Secondary};
            let mut extended = Extended::generate(palette);
            let step = |alpha: f32| Pair::new(p.ink(alpha), p.foreground);
            extended.background = Background {
                base: Pair::new(p.background, p.foreground),
                weakest: step(0.03),
                weaker: step(0.05),
                weak: step(0.07),
                neutral: step(0.09),
                strong: step(0.12),
                stronger: step(0.16),
                strongest: step(0.22),
            };
            extended.secondary = Secondary {
                base: Pair::new(p.ink(0.45), p.foreground),
                weak: step(0.10),
                strong: Pair::new(p.ink(0.6), p.foreground),
            };
            extended
        },
    )
}

// Sorted by the stable icon name. Keep the fallback for unknown names.
const GLYPHS: &[(&str, char)] = &[
    ("account", '\u{eb99}'),
    ("add", '\u{ea60}'),
    ("archive", '\u{ea98}'),
    ("arrow-both", '\u{ea99}'),
    ("arrow-down", '\u{ea9a}'),
    ("arrow-left", '\u{ea9b}'),
    ("arrow-right", '\u{ea9c}'),
    ("arrow-swap", '\u{ebcb}'),
    ("arrow-up", '\u{eaa1}'),
    ("bell", '\u{eaa2}'),
    ("bell-slash", '\u{ec08}'),
    ("check", '\u{eab2}'),
    ("check-all", '\u{ebb1}'),
    ("chevron-down", '\u{eab4}'),
    ("chevron-left", '\u{eab5}'),
    ("chevron-right", '\u{eab6}'),
    ("chevron-up", '\u{eab7}'),
    ("circle-filled", '\u{ea71}'),
    ("clock", '\u{ea82}'),
    ("close", '\u{ea76}'),
    ("cloud", '\u{ebaa}'),
    ("comment", '\u{ea6b}'),
    ("comment-discussion", '\u{eac7}'),
    ("copy", '\u{ebcc}'),
    ("dash", '\u{eacc}'),
    ("dashboard", '\u{eacd}'),
    ("debug-pause", '\u{ead1}'),
    ("desktop-download", '\u{ea78}'),
    ("edit", '\u{ea73}'),
    ("ellipsis", '\u{ea7c}'),
    ("error", '\u{ea87}'),
    ("extensions", '\u{eae6}'),
    ("eye", '\u{ea70}'),
    ("eye-closed", '\u{eae7}'),
    ("file", '\u{ea7b}'),
    ("file-media", '\u{eaea}'),
    ("files", '\u{eaf0}'),
    ("folder", '\u{ea83}'),
    ("folder-opened", '\u{eaf7}'),
    ("git-branch", '\u{ec6f}'),
    ("globe", '\u{eb01}'),
    ("graph-line", '\u{ebe2}'),
    ("hash", '\u{ea90}'),
    ("home", '\u{eb06}'),
    ("hubot", '\u{eb08}'),
    ("layers", '\u{ebd2}'),
    ("layout", '\u{ebeb}'),
    ("layout-sidebar-left", '\u{ebf3}'),
    ("layout-sidebar-right", '\u{ebf4}'),
    ("library", '\u{eb9c}'),
    ("link", '\u{eb15}'),
    ("link-external", '\u{eb14}'),
    ("list-filter", '\u{eb83}'),
    ("list-unordered", '\u{eb17}'),
    ("loading", '\u{eb19}'),
    ("mic", '\u{ec12}'),
    ("multiple-windows", '\u{eb78}'),
    ("new-folder", '\u{ea80}'),
    ("newline", '\u{ebea}'),
    ("organization", '\u{ea7e}'),
    ("pinned", '\u{eba0}'),
    ("play", '\u{eb2c}'),
    ("plug", '\u{eb2d}'),
    ("primitive-square", '\u{ea72}'),
    ("pulse", '\u{eb31}'),
    ("refresh", '\u{eb37}'),
    ("remote", '\u{eb3a}'),
    ("robot", '\u{ec20}'),
    ("root-folder", '\u{eb46}'),
    ("ruby", '\u{eb48}'),
    ("save", '\u{eb4b}'),
    ("screen-full", '\u{eb4c}'),
    ("screen-normal", '\u{eb4d}'),
    ("search", '\u{ea6d}'),
    ("settings", '\u{eb52}'),
    ("settings-gear", '\u{eb51}'),
    ("shield", '\u{eb53}'),
    ("smiley", '\u{eb54}'),
    ("sparkle", '\u{ec10}'),
    ("symbol-misc", '\u{eb63}'),
    ("terminal", '\u{ea85}'),
    ("three-bars", '\u{eb6a}'),
    ("tools", '\u{eb6d}'),
    ("trash", '\u{ea81}'),
    ("unmute", '\u{eb75}'),
    ("warning", '\u{ea6c}'),
    ("watch", '\u{eb7c}'),
    ("window", '\u{eb7f}'),
    ("zap", '\u{ea86}'),
    ("zoom-in", '\u{eb81}'),
    ("zoom-out", '\u{eb82}'),
];

fn glyph(name: &str) -> char {
    GLYPHS
        .binary_search_by_key(&name, |(key, _)| *key)
        .map_or('\u{ea71}', |index| GLYPHS[index].1)
}

pub(in super::super) fn icon<'a>(name: &str, size: u16, color: Color) -> widget::Text<'a> {
    let glyph = glyph(name);
    text(glyph.to_string())
        .font(Font::with_name("codicon"))
        .size(u32::from(size))
        .color(color)
}

#[test]
fn icon_names_are_unique_sorted_and_searchable() {
    assert!(GLYPHS.windows(2).all(|pair| pair[0].0 < pair[1].0));
    for &(key, value) in GLYPHS {
        assert_eq!(glyph(key), value);
    }
    assert_eq!(glyph("missing"), '\u{ea71}');
}
