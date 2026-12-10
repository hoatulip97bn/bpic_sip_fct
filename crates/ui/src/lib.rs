//! `bpic-ui` — the operator presentation layer (plan §2, §4, gap X4).
//!
//! Owns: the read-only view model and the deterministic Ratatui rendering on
//! top of `bpic-ui-profile`'s layout resolver.
//!
//! Must not own: terminal I/O or the event loop (that is `app`'s
//! `crossterm`/alternate-screen job), any business decision, or the ability to
//! add, hide or rename mandatory safety fields — `UiProfile` refuses those, and
//! `render` re-adds `site` and `state` at every width.

pub mod render;
pub mod view;

pub use render::{draw, fit, mask, render_lines};
pub use view::{from_events, Health, Mode, RunView, SiteRow, StationInfo, YieldStats};
