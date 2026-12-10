//! Layout-safe UI profiles (plan §4, Rev 5 G5): presentation-only edits.
//! A profile may change labels, optional visible columns, their order and
//! priority. It cannot draw widgets, supply coordinates, inject ANSI,
//! rebind Abort or change machine state — new widget types are reviewed
//! Rust changes. This crate resolves the deterministic column layout for a
//! given terminal width; rendering lands on top (X4).

use serde::Deserialize;

/// Versioned read-only view-model fields. Unknown keys are rejected, not
/// ignored (plan §4: reject unknown fields; preserve last approved layout).
pub const VIEW_MODEL_FIELDS: &[&str] = &[
    "site",
    "state",
    "dut_id",
    "current_test",
    "elapsed",
    "last_value",
    "unit",
    "ll",
    "ul",
    "hbin",
    "sbin",
    "first_failure",
];

/// Mandatory at every supported width (plan §4).
pub const MANDATORY_FIELDS: &[&str] = &["site", "state"];

#[derive(Debug, thiserror::Error)]
pub enum UiProfileError {
    #[error("toml: {0}")]
    Toml(#[from] toml::de::Error),
    #[error("column '{0}': unknown view-model field (allowed: {allowed})", allowed = VIEW_MODEL_FIELDS.join(", "))]
    UnknownField(String),
    #[error("mandatory field '{0}' missing or hidden")]
    MandatoryMissing(String),
    #[error("minimum width {0} below supported floor {1}")]
    TooNarrow(u16, u16),
    #[error("label width {width} for '{field}' exceeds cap {cap}")]
    LabelTooWide { field: String, width: u16, cap: u16 },
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UiProfile {
    #[serde(default)]
    pub label_cap: u16,
    /// Minimum terminal width the full layout must survive; below this the
    /// station shows the minimal safety screen (caller decision).
    #[serde(default = "default_min_width")]
    pub min_width: u16,
    pub columns: Vec<Column>,
}

fn default_min_width() -> u16 {
    80
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Column {
    pub field: String,
    /// Higher priority survives resizing; ties break by declaration order (G5).
    #[serde(default = "default_priority")]
    pub priority: i32,
    #[serde(default)]
    pub hidden: bool,
}

fn default_priority() -> i32 {
    0
}

impl UiProfile {
    pub fn from_toml_str(s: &str) -> Result<Self, UiProfileError> {
        let p: Self = toml::from_str(s)?;
        p.validate()?;
        Ok(p)
    }

    pub fn validate(&self) -> Result<(), UiProfileError> {
        if self.label_cap == 0 || self.label_cap > 64 {
            return Err(UiProfileError::LabelTooWide {
                field: "label_cap".into(),
                width: self.label_cap,
                cap: 64,
            });
        }
        if self.min_width < 40 {
            return Err(UiProfileError::TooNarrow(self.min_width, 40));
        }
        for c in &self.columns {
            if !VIEW_MODEL_FIELDS.contains(&c.field.as_str()) {
                return Err(UiProfileError::UnknownField(c.field.clone()));
            }
            if MANDATORY_FIELDS.contains(&c.field.as_str()) && c.hidden {
                return Err(UiProfileError::MandatoryMissing(c.field.clone()));
            }
        }
        for m in MANDATORY_FIELDS {
            if !self.columns.iter().any(|c| c.field == *m && !c.hidden) {
                return Err(UiProfileError::MandatoryMissing(m.to_string()));
            }
        }
        Ok(())
    }

    /// Deterministic layout for `width`: mandatory columns always visible;
    /// optional columns added by (priority desc, declaration order) while
    /// they fit. Returns visible field names in display order and whether
    /// the full minimum layout fits at this width.
    pub fn layout_for(&self, width: u16) -> Layout {
        // Display order: mandatory first (site, state), then optional by
        // (priority desc, declaration index asc) — G5 tie-break.
        let mut optional: Vec<(i32, usize, &Column)> = self
            .columns
            .iter()
            .enumerate()
            .filter(|(_, c)| !c.hidden && !MANDATORY_FIELDS.contains(&c.field.as_str()))
            .map(|(i, c)| (c.priority, i, c))
            .collect();
        // Stable sort on (priority desc, index asc).
        optional.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));

        let mut visible: Vec<String> = MANDATORY_FIELDS.iter().map(|s| s.to_string()).collect();
        let col_width = self.label_cap + 1; // label + gap
        let mut used: u16 = (visible.len() as u16) * col_width;
        let mut hidden: Vec<String> = Vec::new();
        for (_, _, c) in &optional {
            let w = col_width;
            if used + w <= width {
                visible.push(c.field.clone());
                used += w;
            } else {
                hidden.push(c.field.clone());
            }
        }
        Layout {
            visible,
            hidden,
            fits_minimum: width >= self.min_width,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Layout {
    pub visible: Vec<String>,
    /// Lower-priority fields moved into Enter/details (values stay available).
    pub hidden: Vec<String>,
    /// False ⇒ caller shows the minimal safety/resize screen (plan §4).
    pub fits_minimum: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROFILE: &str = r#"
label_cap = 10
min_width = 80

[[columns]]
field = "site"
[[columns]]
field = "state"
[[columns]]
field = "dut_id"
priority = 5
[[columns]]
field = "hbin"
priority = 5
[[columns]]
field = "elapsed"
priority = 1
[[columns]]
field = "first_failure"
priority = 1
[[columns]]
field = "current_test"
"#;

    #[test]
    fn mandatory_always_present() {
        let p = UiProfile::from_toml_str(PROFILE).unwrap();
        let l = p.layout_for(40);
        assert!(l
            .visible
            .starts_with(&["site".to_string(), "state".to_string()]));
        assert!(!l.fits_minimum); // minimal safety screen requested
    }

    #[test]
    fn g5_tie_break_is_declaration_order() {
        let p = UiProfile::from_toml_str(PROFILE).unwrap();
        // Width fits exactly: site+state+dut_id+hbin (priority 5, declared
        // before each other and before priority-1 columns).
        let l = p.layout_for(2 * 11 + 2 * 11);
        assert_eq!(l.visible, vec!["site", "state", "dut_id", "hbin"]);
        // One column wider: among the priority-1 tie, elapsed (declared
        // before current_test) wins the next slot.
        let l = p.layout_for(2 * 11 + 2 * 11 + 11);
        assert_eq!(
            l.visible,
            vec!["site", "state", "dut_id", "hbin", "elapsed"]
        );
        // Narrower: priority-1 fields hide before priority-0/5 ones.
        let l = p.layout_for(2 * 11);
        assert_eq!(l.visible, vec!["site", "state"]);
        assert!(l.hidden.iter().any(|h| h == "elapsed"));
    }

    #[test]
    fn unknown_field_rejected() {
        let bad = PROFILE.replace("field = \"hbin\"", "field = \"rmeserver\"");
        assert!(matches!(
            UiProfile::from_toml_str(&bad),
            Err(UiProfileError::UnknownField(_))
        ));
    }

    #[test]
    fn hidden_mandatory_rejected() {
        let bad = PROFILE.replace("field = \"state\"", "field = \"state\"\nhidden = true");
        assert!(matches!(
            UiProfile::from_toml_str(&bad),
            Err(UiProfileError::MandatoryMissing(_))
        ));
    }

    #[test]
    fn deterministic_across_repeated_calls() {
        let p = UiProfile::from_toml_str(PROFILE).unwrap();
        for _ in 0..10 {
            assert_eq!(p.layout_for(100).visible, p.layout_for(100).visible);
        }
    }
}
