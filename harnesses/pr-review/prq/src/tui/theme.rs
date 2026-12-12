//! Colour themes, picked with `theme` in the config or `prq --theme`. The palettes are
//! questline's, so both TUIs look alike; keep them in sync:
//! <https://github.com/jayfeng20/questline/blob/main/crates/questline/src/tui/theme.rs>
//! One role is prq's own: `selection`. questline reverses the selected row, but prq's rows have a
//! colour per column, and reversed they turn into a strip of coloured blocks.

use ratatui::style::Color;
use serde::Deserialize;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum Theme {
    #[default]
    Default,
    GruvboxDark,
    CatppuccinFrappe,
}

impl Theme {
    pub fn palette(self) -> &'static Palette {
        match self {
            Self::Default => &DEFAULT,
            Self::GruvboxDark => &GRUVBOX_DARK,
            Self::CatppuccinFrappe => &CATPPUCCIN_FRAPPE,
        }
    }
}

/// Every colour the TUI draws with, by role.
pub struct Palette {
    /// `Color::Reset` keeps the terminal's own.
    pub bg: Color,
    pub fg: Color,
    /// Behind the selected row and comment: the theme's own slightly lighter background.
    pub selection: Color,
    /// The logo, labels, prompts, the current crumb, the selected comment's marker.
    pub accent: Color,
    /// Borders, key hints, the other crumbs, the current tab.
    pub frame: Color,
    /// Text on the crumbs and tabs.
    pub on_frame: Color,
    /// PR keys, paths, the section's title, your own reviews.
    pub title: Color,
    /// Counts after a title, NEW, `to answer`, and ● on what you haven't seen.
    pub scope: Color,
    /// Column headers and section headings.
    pub heading: Color,
    /// Key hint descriptions, the type and from columns, details.
    pub muted: Color,
    /// Times, numbers, done rows, anything in the background.
    pub faint: Color,
    /// New review requests, the `/` filter, messages.
    pub info: Color,
    /// Drafts ready, approved, comments checked to send, `+` lines.
    pub completed: Color,
    /// Drafting, syncing, your pending review.
    pub in_progress: Color,
    /// Drafts older than the PR's head, paused, warnings.
    pub stale: Color,
    /// Failed drafts and syncs, CI failed, bugs, `-` lines.
    pub failed: Color,
    pub queued: Color,
}

pub const DEFAULT: Palette = Palette {
    bg: Color::Reset,
    fg: Color::Reset,
    selection: Color::Indexed(236),
    accent: Color::Rgb(255, 165, 0),
    frame: Color::Rgb(30, 144, 255),
    on_frame: Color::Black,
    title: Color::Cyan,
    scope: Color::Magenta,
    heading: Color::White,
    muted: Color::Gray,
    faint: Color::DarkGray,
    info: Color::LightBlue,
    completed: Color::Green,
    in_progress: Color::Cyan,
    stale: Color::Yellow,
    failed: Color::Red,
    queued: Color::Magenta,
};

/// <https://github.com/morhetz/gruvbox>
pub const GRUVBOX_DARK: Palette = Palette {
    bg: Color::from_u32(0x282828),
    fg: Color::from_u32(0xebdbb2),
    selection: Color::from_u32(0x3c3836), // bg1
    accent: Color::from_u32(0xfe8019),
    frame: Color::from_u32(0x83a598),
    on_frame: Color::from_u32(0x282828),
    title: Color::from_u32(0x8ec07c),
    scope: Color::from_u32(0xd3869b),
    heading: Color::from_u32(0xfbf1c7),
    muted: Color::from_u32(0xbdae93),
    faint: Color::from_u32(0x928374),
    info: Color::from_u32(0x83a598),
    completed: Color::from_u32(0xb8bb26),
    in_progress: Color::from_u32(0x8ec07c),
    stale: Color::from_u32(0xfabd2f),
    failed: Color::from_u32(0xfb4934),
    queued: Color::from_u32(0xd3869b),
};

/// <https://catppuccin.com/palette>
pub const CATPPUCCIN_FRAPPE: Palette = Palette {
    bg: Color::from_u32(0x303446),
    fg: Color::from_u32(0xc6d0f5),
    selection: Color::from_u32(0x414559), // surface0
    accent: Color::from_u32(0xef9f76),
    frame: Color::from_u32(0xbabbf1),
    on_frame: Color::from_u32(0x232634),
    title: Color::from_u32(0x99d1db),
    scope: Color::from_u32(0xca9ee6),
    heading: Color::from_u32(0xc6d0f5),
    muted: Color::from_u32(0xa5adce),
    faint: Color::from_u32(0x838ba7),
    info: Color::from_u32(0x8caaee),
    completed: Color::from_u32(0xa6d189),
    in_progress: Color::from_u32(0x99d1db),
    stale: Color::from_u32(0xe5c890),
    failed: Color::from_u32(0xe78284),
    queued: Color::from_u32(0xca9ee6),
};
