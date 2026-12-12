//! Semantic style tokens and the icon vocabulary for the console.
//!
//! Skill (visual-patterns → *Color in depth*): a terminal theme is sacred —
//! the 16 ANSI colours are *theme variables*, so this module designs in
//! terms of **function** (`ok`, `warn`, `err`, `muted`, `border.focus` …) and
//! no call site ever names a colour. The three tiers collapse to two here:
//! the 16-colour ANSI tier ([`Theme::ansi`]) and monochrome
//! ([`Theme::mono`]), selected by `NO_COLOR` (no-color.org — a non-empty
//! value suppresses colour). Monochrome is not a downgrade: every state
//! carries its word and most carry a weight or a symbol, so meaning survives
//! with the colour off — the console's standing rule.
//!
//! Mono works because every token maps to [`ratatui::style::Color::Reset`]
//! ("terminal default"): foreground helpers stay correct untouched, and the
//! background badges simply stop being blocks — their words remain.
//!
//! # Icons
//!
//! Plain Unicode, **narrow-class only** — East Asian Width Neutral, one cell
//! in every locale (verified per codepoint; the ambiguous lookalikes
//! `● ▶ • ■ ★ √ ×` are deliberately absent, skill → *Typography*). Nerd Font
//! glyphs are **not** used: there is no detection, only opt-in (skill →
//! *Icons and Nerd Fonts*), and the station terminal's font is unknown. The
//! fallback ladder is therefore Unicode-symbols → the words beside them,
//! which are the real signal: an icon never stands alone.

use ratatui::style::{Color, Modifier, Style};
use ratatui::widgets::{Block, Borders};

/// Narrow-class icon vocabulary (East Asian Width = Neutral, one cell in any
/// locale). Each constant renders **beside its word**, never instead of it.
pub mod icon {
    /// Idle / inactive — the neutral absence of activity.
    pub const IDLE: &str = "◦";
    /// Active: the focused pane, a running phase, the selected candidate.
    pub const ACTIVE: &str = "▸";
    /// Success: pass, done, safety OK.
    pub const OK: &str = "✓";
    /// Failure: fault, fail.
    pub const FAULT: &str = "✗";
    /// The operator stopped the run — a stop, not a failure.
    pub const ABORTED: &str = "⏹";
    /// Link up and answering the probe.
    pub const ONLINE: &str = "◉";
    /// Link down.
    pub const OFFLINE: &str = "⏻";
    /// Warning: link error, lint warning, the oldest alert.
    pub const WARN: &str = "⚠";
    /// Unknown, honestly: not probed, never seen.
    pub const UNKNOWN: &str = "∙";
    /// The text-cursor block of the filter prompt and the settings editor.
    pub const CURSOR: &str = "\u{2588}";
}

/// The console's semantic palette. One instance lives on [`super::state::App`]
/// so a frame is always drawn with one coherent vocabulary, and tests can
/// pin the monochrome tier by swapping it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Theme {
    /// True when colour is suppressed (`NO_COLOR`): words, weight and symbols
    /// carry everything.
    pub mono: bool,

    // --- status semantics (conventional meanings) ---
    /// Success / online / pass.
    pub ok: Color,
    /// Warning / pending / link error / lint.
    pub warn: Color,
    /// Error / fault / offline / the oldest alert.
    pub err: Color,
    /// Info / accent: the active pane, headers, links.
    pub info: Color,
    /// The operator's own action (abort) — not danger, not success.
    pub special: Color,
    /// Idle / never seen — the honest grey.
    pub idle: Color,

    // --- text ---
    /// Metadata, hints, chrome, absent data.
    pub muted: Color,
    /// Pane titles: bold, calmer than content.
    pub title: Color,

    // --- chrome ---
    /// Focused/active elements and modal borders.
    pub accent: Color,
    /// Text on an accent/warning background block.
    pub on_block: Color,
    /// The mode badge / visual tag / filter prompt background.
    pub block_bg: Color,
    /// The status-message block background.
    pub status_bg: Color,
    /// Modal background (over the `Clear`).
    pub overlay_bg: Color,
    /// Pane borders — chrome recedes so data stands out.
    pub border: Color,
}

impl Theme {
    /// The 16-colour ANSI tier: conventional meanings only (green = ok,
    /// red = error, yellow = warning, cyan = info/accent, magenta = the
    /// operator's action). These are theme variables, not brand colours.
    pub fn ansi() -> Self {
        Self {
            mono: false,
            ok: Color::Green,
            warn: Color::Yellow,
            err: Color::Red,
            info: Color::Cyan,
            special: Color::Magenta,
            idle: Color::DarkGray,
            muted: Color::DarkGray,
            title: Color::Gray,
            accent: Color::Cyan,
            on_block: Color::Black,
            block_bg: Color::Yellow,
            status_bg: Color::Gray,
            overlay_bg: Color::Black,
            border: Color::DarkGray,
        }
    }

    /// The monochrome tier: every token is the terminal default. Hierarchy
    /// survives on bold/reversed and on the words beside every symbol.
    pub fn mono() -> Self {
        let mut t = Self::ansi();
        t.mono = true;
        t.ok = Color::Reset;
        t.warn = Color::Reset;
        t.err = Color::Reset;
        t.info = Color::Reset;
        t.special = Color::Reset;
        t.idle = Color::Reset;
        t.muted = Color::Reset;
        t.title = Color::Reset;
        t.accent = Color::Reset;
        t.on_block = Color::Reset;
        t.block_bg = Color::Reset;
        t.status_bg = Color::Reset;
        t.overlay_bg = Color::Reset;
        t.border = Color::Reset;
        t
    }

    /// The testable core of [`Theme::from_env`]: a non-empty `NO_COLOR`
    /// selects monochrome (no-color.org). An empty value means nothing.
    pub fn from_env_or(no_color: Option<String>) -> Self {
        match no_color {
            Some(v) if !v.is_empty() => Self::mono(),
            _ => Self::ansi(),
        }
    }

    /// The console's colour policy: honour `NO_COLOR`, else the ANSI tier.
    pub fn from_env() -> Self {
        Self::from_env_or(std::env::var("NO_COLOR").ok())
    }

    // --- semantic styles -------------------------------------------------
    //
    // Every helper keeps its modifiers in mono: `Color::Reset` is already
    // "terminal default", so the foregrounds need no branch — and the
    // background badges simply stop being blocks while their words remain.

    /// Success / online / pass.
    pub fn ok(&self) -> Style {
        Style::default().fg(self.ok)
    }

    /// Error / fault / offline: colour **and** bold, never colour alone.
    pub fn err(&self) -> Style {
        Style::default().fg(self.err).add_modifier(Modifier::BOLD)
    }

    /// Warning / pending / link error.
    pub fn warn(&self) -> Style {
        Style::default().fg(self.warn).add_modifier(Modifier::BOLD)
    }

    /// Info / accent, non-bold (counts, links, secondary emphasis).
    pub fn info(&self) -> Style {
        Style::default().fg(self.info)
    }

    /// The operator's own action (abort).
    pub fn special(&self) -> Style {
        Style::default().fg(self.special).add_modifier(Modifier::BOLD)
    }

    /// Idle / never seen / not probed.
    pub fn idle(&self) -> Style {
        Style::default().fg(self.idle)
    }

    /// Metadata, hints, chrome, absent data.
    pub fn muted(&self) -> Style {
        Style::default().fg(self.muted)
    }

    /// Bold accent — titles of focused things, the selected candidate.
    pub fn accent(&self) -> Style {
        Style::default().fg(self.accent).add_modifier(Modifier::BOLD)
    }

    /// Pane titles: bold but calmer than content (skill: typography —
    /// bold marks a title; the colour stays out of the content's way).
    pub fn title(&self) -> Style {
        Style::default().fg(self.title).add_modifier(Modifier::BOLD)
    }

    /// Pane border: recessed chrome.
    pub fn border(&self) -> Style {
        Style::default().fg(self.border)
    }

    /// The current selection — reverse video is the canonical signal
    /// (skill: typography; it survives every terminal back to VT100).
    pub fn selection(&self) -> Style {
        Style::default().add_modifier(Modifier::REVERSED)
    }

    /// The emphasis block: mode badge, VISUAL tag, filter prompt. Black on
    /// yellow in colour; plain bold in mono (the words carry it).
    pub fn block(&self) -> Style {
        if self.mono {
            Style::default().add_modifier(Modifier::BOLD)
        } else {
            Style::default()
                .fg(self.on_block)
                .bg(self.block_bg)
                .add_modifier(Modifier::BOLD)
        }
    }

    /// The status-message block in the footer: distinct without shouting.
    pub fn status_block(&self) -> Style {
        if self.mono {
            Style::default()
        } else {
            Style::default().fg(self.on_block).bg(self.status_bg)
        }
    }

    /// A pane's block: borders added by the call site, title and border
    /// styled here so chrome never drifts between panes.
    pub fn pane_block(&self) -> Block<'static> {
        Block::default()
            .title_style(self.title())
            .border_style(self.border())
    }

    /// A modal's block: focused chrome — accent border over the overlay
    /// background, so the modal reads as the one thing alive on screen.
    pub fn modal_block(&self) -> Block<'static> {
        Block::default()
            .style(Style::default().bg(self.overlay_bg))
            .title_style(self.accent())
            .border_style(self.accent())
            .borders(Borders::ALL)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The colour policy (skill: honor `NO_COLOR`): a non-empty `NO_COLOR`
    /// selects monochrome; absent or empty means the ANSI tier.
    #[test]
    fn no_color_selects_the_mono_tier() {
        assert!(!Theme::from_env_or(None).mono);
        assert!(!Theme::from_env_or(Some(String::new())).mono, "empty means nothing");
        assert!(Theme::from_env_or(Some("1".into())).mono);
        assert!(Theme::from_env_or(Some(" ".into())).mono, "any non-empty value");
    }

    /// Mono is the ANSI tier with every token reset — no token may keep a
    /// real colour, or the monochrome frame would leak colour.
    #[test]
    fn mono_resets_every_token() {
        let t = Theme::mono();
        for c in [
            t.ok, t.warn, t.err, t.info, t.special, t.idle, t.muted, t.title, t.accent,
            t.on_block, t.block_bg, t.status_bg, t.overlay_bg, t.border,
        ] {
            assert_eq!(c, Color::Reset, "mono tier leaked a real colour: {c:?}");
        }
    }

    /// The emphasis block degrades to bold text in mono — the badge words
    /// (" SIM ", " -- VISUAL -- ") are the signal, the block is decoration.
    #[test]
    fn block_style_degrades_to_bold_in_mono() {
        let color = Theme::ansi().block();
        assert!(color.bg.is_some());
        let mono = Theme::mono().block();
        assert!(mono.bg.is_none(), "mono must not paint a background");
        assert!(mono.add_modifier.contains(Modifier::BOLD));
    }

    /// Every icon is narrow-class: one display cell in any locale. Pinned
    /// here so a future "nicer" glyph cannot silently import an ambiguous
    /// width (skill: localization — the table alignment would break).
    #[test]
    fn every_icon_is_one_cell_wide() {
        for g in [
            icon::IDLE, icon::ACTIVE, icon::OK, icon::FAULT, icon::ABORTED, icon::ONLINE,
            icon::OFFLINE, icon::WARN, icon::UNKNOWN,
        ] {
            // Measured with the renderer's own width engine, so this pins
            // what a real frame would spend — not a second opinion of it.
            assert_eq!(
                ratatui::text::Line::from(g).width(),
                1,
                "icon {g:?} is not one cell wide"
            );
        }
    }
}