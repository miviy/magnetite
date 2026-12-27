//! The built-in themes. Each one is a handful of colours (`Colors`); the
//! rest of the look (hover and pressed shades, stripes, code backgrounds) is
//! mixed from them in `theme::visuals`, so a theme can't forget one.
//!
//! Besides Magnetite's own, the themes use the colours of well-known
//! open palettes, credited here and in `docs/credits.md`:
//! * Catppuccin (Latte, Frappé, Macchiato, Mocha), MIT, github.com/catppuccin/catppuccin
//! * Nord, MIT, github.com/nordtheme/nord
//! * Dracula, MIT, github.com/dracula/dracula-theme
//! * Gruvbox, MIT, github.com/morhetz/gruvbox
//! * Solarized, MIT, github.com/altercation/solarized
//! * Rosé Pine, MIT, github.com/rose-pine/rose-pine-theme
//! * Tokyo Night, MIT, github.com/enkia/tokyo-night-vscode-theme
//!
//! Where a palette has no colour for a part (cards in a light theme, say),
//! the nearest shade between two of its colours is used.

use eframe::egui::Color32;

use super::{Colors, Theme};

pub(super) const fn hex(v: u32) -> Color32 {
    Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
}

#[allow(clippy::too_many_arguments)]
const fn colors(
    base: u32,
    sidebar: u32,
    surface: u32,
    field: u32,
    border: u32,
    text: u32,
    muted: u32,
    accent: u32,
    success: u32,
    warning: u32,
    danger: u32,
) -> Colors {
    Colors {
        base: hex(base),
        sidebar: hex(sidebar),
        surface: hex(surface),
        field: hex(field),
        border: hex(border),
        text: hex(text),
        muted: hex(muted),
        accent: hex(accent),
        success: hex(success),
        warning: hex(warning),
        danger: hex(danger),
        // Every theme says its own (`code`).
        keyword: hex(accent),
        string: hex(success),
        number: hex(warning),
        function: hex(accent),
        types: hex(warning),
        comment: hex(muted),
    }
}

impl Colors {
    /// The colours of code, as editors with this palette use them.
    const fn code(self, keyword: u32, string: u32, number: u32, function: u32, types: u32, comment: u32) -> Colors {
        Colors {
            keyword: hex(keyword),
            string: hex(string),
            number: hex(number),
            function: hex(function),
            types: hex(types),
            comment: hex(comment),
            ..self
        }
    }
}

/// The id of the light theme Magnetite starts with.
pub const DEFAULT_LIGHT: &str = "magnetite-light";
/// The id of the dark theme Magnetite starts with.
pub const DEFAULT_DARK: &str = "magnetite-dark";

const CATPPUCCIN: &str = "Catppuccin (MIT)";

/// Every built-in theme: Magnetite's own first, then by palette.
pub const THEMES: &[Theme] = &[
    Theme {
        id: DEFAULT_LIGHT,
        name: "Magnetite Light",
        dark: false,
        credit: "",
        colors: colors(0xfafaf9, 0xf1f1ef, 0xffffff, 0xffffff, 0xdfdfdd, 0x252628, 0x5f636a, 0x4b5eab, 0x167449, 0x925600, 0xbb3541)
            .code(0x7a3bc2, 0x1a7a48, 0xb0500f, 0x2a5cc4, 0x0c7680, 0x6f6f7c),
        accents: &[
            ("Iris", 0x4b5eab),
            ("Blue", 0x3b6ae3),
            ("Teal", 0x158a86),
            ("Green", 0x2f8a4e),
            ("Amber", 0xb27406),
            ("Orange", 0xd25e1f),
            ("Red", 0xd03c31),
            ("Pink", 0xc93b7f),
            ("Violet", 0x7454d6),
            ("Graphite", 0x4f5966),
        ],
    },
    Theme {
        id: DEFAULT_DARK,
        name: "Magnetite Dark",
        dark: true,
        credit: "",
        colors: colors(0x1d1e20, 0x161719, 0x27282b, 0x252629, 0x343538, 0xe8e8e7, 0xadafb6, 0xa6b8ed, 0x7bd1ab, 0xeeb96f, 0xf58e92)
            .code(0xc3a3ff, 0x8ed8a4, 0xf2a977, 0x82b1ff, 0x68cfd6, 0x8e8e9b),
        accents: &[
            ("Iris", 0xa6b8ed),
            ("Blue", 0x7391f5),
            ("Teal", 0x3fb6b2),
            ("Green", 0x5cbf7e),
            ("Amber", 0xe5ad4f),
            ("Orange", 0xf0885a),
            ("Red", 0xef6b63),
            ("Pink", 0xe86fa8),
            ("Violet", 0xa98bf0),
            ("Silver", 0xa9b4c2),
        ],
    },
    Theme {
        id: "sandstone",
        name: "Sandstone",
        dark: false,
        credit: "",
        colors: colors(0xfffbf5, 0xf5eee4, 0xfffdf9, 0xfffdf9, 0xe4dbce, 0x342a25, 0x70625b, 0xa24725, 0x38724b, 0x8d580f, 0xb82942)
            .code(0x864473, 0x3b6b39, 0x9b4c1f, 0x30608a, 0x126b67, 0x786b5f),
        accents: &[
            ("Clay", 0xa24725),
            ("Ochre", 0x8d580f),
            ("Olive", 0x566925),
            ("Bay", 0x126b67),
            ("Denim", 0x30608a),
            ("Plum", 0x864473),
            ("Poppy", 0xaf3041),
        ],
    },
    Theme {
        id: "mist",
        name: "Mist",
        dark: false,
        credit: "",
        colors: colors(0xf7fafc, 0xe7eff4, 0xffffff, 0xffffff, 0xd4dfe7, 0x203145, 0x54677e, 0x205ca3, 0x116b57, 0x935509, 0xba3446)
            .code(0x6147a8, 0x116b57, 0x963c5e, 0x205ca3, 0x006877, 0x62778b),
        accents: &[
            ("Cobalt", 0x205ca3),
            ("Lagoon", 0x006877),
            ("Juniper", 0x116b57),
            ("Slate", 0x485975),
            ("Iris", 0x6147a8),
            ("Berry", 0x963c5e),
            ("Copper", 0xa24f28),
        ],
    },
    Theme {
        id: "evergreen",
        name: "Evergreen",
        dark: true,
        credit: "",
        colors: colors(0x15211f, 0x0d1716, 0x1f302d, 0x192a28, 0x344743, 0xe3f1eb, 0xa4bbb2, 0x87dbc0, 0xafd981, 0xf7c37f, 0xff8d93)
            .code(0xd4abef, 0xbadb84, 0xf7c37f, 0x90c9f5, 0x87dbc0, 0x91aba1),
        accents: &[
            ("Mint", 0x87dbc0),
            ("Fern", 0xafd981),
            ("Honey", 0xf7c37f),
            ("Apricot", 0xffaf83),
            ("Coral", 0xff8d93),
            ("Orchid", 0xd4abef),
            ("Sky", 0x90c9f5),
        ],
    },
    Theme {
        id: "velvet",
        name: "Velvet",
        dark: true,
        credit: "",
        colors: colors(0x211c26, 0x17131c, 0x2f2835, 0x28212f, 0x43394c, 0xf6ecfa, 0xb9abbe, 0xf3a6cd, 0x8fdab8, 0xf7c589, 0xff8c9a)
            .code(0xe4abfa, 0x8fdab8, 0xf7c589, 0xa6c5ff, 0xf3a6cd, 0xa998b4),
        accents: &[
            ("Peony", 0xf3a6cd),
            ("Lilac", 0xd0adff),
            ("Periwinkle", 0xa6c5ff),
            ("Sea glass", 0x8fdab8),
            ("Butter", 0xefe29d),
            ("Peach", 0xffb492),
            ("Rose", 0xff8c9a),
        ],
    },
    Theme {
        id: "catppuccin-latte",
        name: "Catppuccin Latte",
        dark: false,
        credit: CATPPUCCIN,
        colors: colors(0xeff1f5, 0xe6e9ef, 0xf7f8fa, 0xf9fafb, 0xccd0da, 0x4c4f69, 0x6c6f85, 0x8839ef, 0x40a02b, 0xdf8e1d, 0xd20f39)
            .code(0x8839ef, 0x40a02b, 0xfe640b, 0x1e66f5, 0xdf8e1d, 0x7c7f93),
        accents: &[
            ("Rosewater", 0xdc8a78),
            ("Flamingo", 0xdd7878),
            ("Pink", 0xea76cb),
            ("Mauve", 0x8839ef),
            ("Red", 0xd20f39),
            ("Maroon", 0xe64553),
            ("Peach", 0xfe640b),
            ("Yellow", 0xdf8e1d),
            ("Green", 0x40a02b),
            ("Teal", 0x179299),
            ("Sky", 0x04a5e5),
            ("Sapphire", 0x209fb5),
            ("Blue", 0x1e66f5),
            ("Lavender", 0x7287fd),
        ],
    },
    Theme {
        id: "catppuccin-frappe",
        name: "Catppuccin Frapp\u{e9}",
        dark: true,
        credit: CATPPUCCIN,
        colors: colors(0x303446, 0x292c3c, 0x383c50, 0x232634, 0x414559, 0xc6d0f5, 0xa5adce, 0xca9ee6, 0xa6d189, 0xe5c890, 0xe78284)
            .code(0xca9ee6, 0xa6d189, 0xef9f76, 0x8caaee, 0xe5c890, 0x949cbb),
        accents: &[
            ("Rosewater", 0xf2d5cf),
            ("Flamingo", 0xeebebe),
            ("Pink", 0xf4b8e4),
            ("Mauve", 0xca9ee6),
            ("Red", 0xe78284),
            ("Maroon", 0xea999c),
            ("Peach", 0xef9f76),
            ("Yellow", 0xe5c890),
            ("Green", 0xa6d189),
            ("Teal", 0x81c8be),
            ("Sky", 0x99d1db),
            ("Sapphire", 0x85c1dc),
            ("Blue", 0x8caaee),
            ("Lavender", 0xbabbf1),
        ],
    },
    Theme {
        id: "catppuccin-macchiato",
        name: "Catppuccin Macchiato",
        dark: true,
        credit: CATPPUCCIN,
        colors: colors(0x24273a, 0x1e2030, 0x2b2f44, 0x181926, 0x363a4f, 0xcad3f5, 0xa5adcb, 0xc6a0f6, 0xa6da95, 0xeed49f, 0xed8796)
            .code(0xc6a0f6, 0xa6da95, 0xf5a97f, 0x8aadf4, 0xeed49f, 0x939ab7),
        accents: &[
            ("Rosewater", 0xf4dbd6),
            ("Flamingo", 0xf0c6c6),
            ("Pink", 0xf5bde6),
            ("Mauve", 0xc6a0f6),
            ("Red", 0xed8796),
            ("Maroon", 0xee99a0),
            ("Peach", 0xf5a97f),
            ("Yellow", 0xeed49f),
            ("Green", 0xa6da95),
            ("Teal", 0x8bd5ca),
            ("Sky", 0x91d7e3),
            ("Sapphire", 0x7dc4e4),
            ("Blue", 0x8aadf4),
            ("Lavender", 0xb7bdf8),
        ],
    },
    Theme {
        id: "catppuccin-mocha",
        name: "Catppuccin Mocha",
        dark: true,
        credit: CATPPUCCIN,
        colors: colors(0x1e1e2e, 0x181825, 0x262637, 0x11111b, 0x313244, 0xcdd6f4, 0xa6adc8, 0xcba6f7, 0xa6e3a1, 0xf9e2af, 0xf38ba8)
            .code(0xcba6f7, 0xa6e3a1, 0xfab387, 0x89b4fa, 0xf9e2af, 0x9399b2),
        accents: &[
            ("Rosewater", 0xf5e0dc),
            ("Flamingo", 0xf2cdcd),
            ("Pink", 0xf5c2e7),
            ("Mauve", 0xcba6f7),
            ("Red", 0xf38ba8),
            ("Maroon", 0xeba0ac),
            ("Peach", 0xfab387),
            ("Yellow", 0xf9e2af),
            ("Green", 0xa6e3a1),
            ("Teal", 0x94e2d5),
            ("Sky", 0x89dceb),
            ("Sapphire", 0x74c7ec),
            ("Blue", 0x89b4fa),
            ("Lavender", 0xb4befe),
        ],
    },
    Theme {
        id: "nord-light",
        name: "Nord Light",
        dark: false,
        credit: "Nord (MIT)",
        colors: colors(0xeceff4, 0xe5e9f0, 0xf5f7fa, 0xf8f9fb, 0xd8dee9, 0x2e3440, 0x4c566a, 0x5e81ac, 0x5f7f45, 0xb07d2b, 0xbf616a)
            .code(0x5e81ac, 0x5f7f45, 0x8f5f88, 0x2f7d93, 0x3f7f7d, 0x6b7689),
        accents: &[
            ("Frost", 0x8fbcbb),
            ("Glacier", 0x88c0d0),
            ("Ice", 0x81a1c1),
            ("Deep frost", 0x5e81ac),
            ("Aurora red", 0xbf616a),
            ("Aurora orange", 0xd08770),
            ("Aurora yellow", 0xebcb8b),
            ("Aurora green", 0xa3be8c),
            ("Aurora purple", 0xb48ead),
        ],
    },
    Theme {
        id: "nord",
        name: "Nord",
        dark: true,
        credit: "Nord (MIT)",
        colors: colors(0x2e3440, 0x292e39, 0x353b49, 0x252a33, 0x434c5e, 0xd8dee9, 0x9199aa, 0x88c0d0, 0xa3be8c, 0xebcb8b, 0xbf616a)
            .code(0x81a1c1, 0xa3be8c, 0xb48ead, 0x88c0d0, 0x8fbcbb, 0x7b88a1),
        accents: &[
            ("Frost", 0x8fbcbb),
            ("Glacier", 0x88c0d0),
            ("Ice", 0x81a1c1),
            ("Deep frost", 0x5e81ac),
            ("Aurora red", 0xbf616a),
            ("Aurora orange", 0xd08770),
            ("Aurora yellow", 0xebcb8b),
            ("Aurora green", 0xa3be8c),
            ("Aurora purple", 0xb48ead),
        ],
    },
    Theme {
        id: "dracula",
        name: "Dracula",
        dark: true,
        credit: "Dracula (MIT)",
        colors: colors(0x282a36, 0x21222c, 0x303341, 0x1e1f29, 0x44475a, 0xf8f8f2, 0x9aa2c8, 0xbd93f9, 0x50fa7b, 0xf1fa8c, 0xff5555)
            .code(0xff79c6, 0xf1fa8c, 0xbd93f9, 0x50fa7b, 0x8be9fd, 0x7f8cc0),
        accents: &[
            ("Purple", 0xbd93f9),
            ("Pink", 0xff79c6),
            ("Cyan", 0x8be9fd),
            ("Green", 0x50fa7b),
            ("Orange", 0xffb86c),
            ("Red", 0xff5555),
            ("Yellow", 0xf1fa8c),
        ],
    },
    Theme {
        id: "gruvbox-light",
        name: "Gruvbox Light",
        dark: false,
        credit: "Gruvbox (MIT)",
        colors: colors(0xfbf1c7, 0xf2e5bc, 0xf9f5d7, 0xf9f5d7, 0xd5c4a1, 0x3c3836, 0x7c6f64, 0xaf3a03, 0x79740e, 0xb57614, 0x9d0006)
            .code(0x9d0006, 0x79740e, 0x8f3f71, 0x427b58, 0xb57614, 0x928374),
        accents: &[
            ("Red", 0x9d0006),
            ("Green", 0x79740e),
            ("Yellow", 0xb57614),
            ("Blue", 0x076678),
            ("Purple", 0x8f3f71),
            ("Aqua", 0x427b58),
            ("Orange", 0xaf3a03),
        ],
    },
    Theme {
        id: "gruvbox-dark",
        name: "Gruvbox Dark",
        dark: true,
        credit: "Gruvbox (MIT)",
        colors: colors(0x282828, 0x1d2021, 0x32302f, 0x1d2021, 0x3c3836, 0xebdbb2, 0xa89984, 0xfe8019, 0xb8bb26, 0xfabd2f, 0xfb4934)
            .code(0xfb4934, 0xb8bb26, 0xd3869b, 0x8ec07c, 0xfabd2f, 0x928374),
        accents: &[
            ("Red", 0xfb4934),
            ("Green", 0xb8bb26),
            ("Yellow", 0xfabd2f),
            ("Blue", 0x83a598),
            ("Purple", 0xd3869b),
            ("Aqua", 0x8ec07c),
            ("Orange", 0xfe8019),
        ],
    },
    Theme {
        id: "solarized-light",
        name: "Solarized Light",
        dark: false,
        credit: "Solarized (MIT)",
        colors: colors(0xfdf6e3, 0xeee8d5, 0xfffbf0, 0xfffbf0, 0xddd6c1, 0x586e75, 0x839496, 0x268bd2, 0x859900, 0xb58900, 0xdc322f)
            .code(0x859900, 0x2aa198, 0xd33682, 0x268bd2, 0xb58900, 0x93a1a1),
        accents: &[
            ("Yellow", 0xb58900),
            ("Orange", 0xcb4b16),
            ("Red", 0xdc322f),
            ("Magenta", 0xd33682),
            ("Violet", 0x6c71c4),
            ("Blue", 0x268bd2),
            ("Cyan", 0x2aa198),
            ("Green", 0x859900),
        ],
    },
    Theme {
        id: "solarized-dark",
        name: "Solarized Dark",
        dark: true,
        credit: "Solarized (MIT)",
        colors: colors(0x002b36, 0x00232d, 0x073642, 0x00212b, 0x0f4552, 0x93a1a1, 0x768a8c, 0x268bd2, 0x859900, 0xb58900, 0xdc322f)
            .code(0x859900, 0x2aa198, 0xd33682, 0x268bd2, 0xb58900, 0x657b83),
        accents: &[
            ("Yellow", 0xb58900),
            ("Orange", 0xcb4b16),
            ("Red", 0xdc322f),
            ("Magenta", 0xd33682),
            ("Violet", 0x6c71c4),
            ("Blue", 0x268bd2),
            ("Cyan", 0x2aa198),
            ("Green", 0x859900),
        ],
    },
    Theme {
        id: "rose-pine-dawn",
        name: "Ros\u{e9} Pine Dawn",
        dark: false,
        credit: "Ros\u{e9} Pine (MIT)",
        colors: colors(0xfaf4ed, 0xf2e9e1, 0xfffaf3, 0xfffaf3, 0xdfdad9, 0x575279, 0x797593, 0xd7827e, 0x286983, 0xea9d34, 0xb4637a)
            .code(0x286983, 0xea9d34, 0x907aa9, 0xd7827e, 0x56949f, 0x9893a5),
        accents: &[
            ("Love", 0xb4637a),
            ("Gold", 0xea9d34),
            ("Rose", 0xd7827e),
            ("Pine", 0x286983),
            ("Foam", 0x56949f),
            ("Iris", 0x907aa9),
        ],
    },
    Theme {
        id: "rose-pine",
        name: "Ros\u{e9} Pine",
        dark: true,
        credit: "Ros\u{e9} Pine (MIT)",
        colors: colors(0x191724, 0x1f1d2e, 0x211f30, 0x16141f, 0x2a283e, 0xe0def4, 0x908caa, 0xebbcba, 0x9ccfd8, 0xf6c177, 0xeb6f92)
            .code(0x3e8fb0, 0xf6c177, 0xc4a7e7, 0xebbcba, 0x9ccfd8, 0x6e6a86),
        accents: &[
            ("Love", 0xeb6f92),
            ("Gold", 0xf6c177),
            ("Rose", 0xebbcba),
            ("Pine", 0x31748f),
            ("Foam", 0x9ccfd8),
            ("Iris", 0xc4a7e7),
        ],
    },
    Theme {
        id: "tokyo-night",
        name: "Tokyo Night",
        dark: true,
        credit: "Tokyo Night (MIT)",
        colors: colors(0x1a1b26, 0x16161e, 0x1f2335, 0x16161e, 0x292e42, 0xc0caf5, 0x8089b3, 0x7aa2f7, 0x9ece6a, 0xe0af68, 0xf7768e)
            .code(0xbb9af7, 0x9ece6a, 0xff9e64, 0x7aa2f7, 0x2ac3de, 0x737aa2),
        accents: &[
            ("Blue", 0x7aa2f7),
            ("Cyan", 0x7dcfff),
            ("Purple", 0xbb9af7),
            ("Green", 0x9ece6a),
            ("Orange", 0xff9e64),
            ("Red", 0xf7768e),
            ("Yellow", 0xe0af68),
            ("Teal", 0x73daca),
        ],
    },
];
