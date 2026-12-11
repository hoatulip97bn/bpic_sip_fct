//! Schema-versioned recipe (YAML authored) → typed immutable IR (plan §3).
//! R1 scope: the `fixture.identity` flow family only; compiler rejects
//! unknown fields and unsupported steps rather than skipping them.

use serde::{Deserialize, Serialize};

#[derive(Debug, thiserror::Error)]
pub enum FlowError {
    #[error("yaml parse: {0}")]
    Yaml(#[from] serde_yaml::Error),
    #[error("recipe {id:?}: {msg}")]
    Invalid { id: String, msg: String },
    #[error("unknown field {name} in {context}")]
    UnknownField { name: String, context: String },
}

/// Raw authoring schema — mirrors the illustrative contract in plan §3.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecipeFile {
    pub recipes: Vec<RawRecipe>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RawRecipe {
    pub id: String,
    #[serde(default)]
    pub requires: Vec<String>,
    #[serde(default)]
    pub precondition: Option<String>,
    pub steps: Vec<RawStep>,
    #[serde(default)]
    pub on_error: Option<String>,
    #[serde(default)]
    pub evidence: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum RawStep {
    /// capture: <var>, operation: <capability key>, source: fixture|dut
    Capture {
        capture: String,
        operation: String,
        #[serde(default)]
        source: Option<String>,
        /// Authoring-time disable. The step stays in the flow and stays in the
        /// journal as `step_skipped` with its reason: a disabled step is a
        /// recorded decision, never a silently missing step.
        #[serde(default)]
        skip: bool,
    },
    /// validate: <var>, rule_ref: <profile key>
    Validate {
        validate: String,
        rule_ref: String,
        #[serde(default)]
        skip: bool,
    },
}

/// Compiled IR — immutable, fully resolved, lint-verified.
#[derive(Debug, Clone, Serialize)]
pub struct IrRecipe {
    pub id: String,
    pub requires: Vec<String>,
    pub precondition: Option<String>,
    pub steps: Vec<IrStep>,
    pub on_error: Option<String>,
    pub evidence: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum IrStep {
    Capture {
        var: String,
        capability: String,
        skip: bool,
    },
    Validate {
        var: String,
        rule_ref: String,
        skip: bool,
    },
}

impl IrStep {
    /// The authoring name of this step — what a journal, a log, a result and a
    /// debug prompt all call "the step".
    pub fn name(&self) -> &str {
        match self {
            IrStep::Capture { var, .. } | IrStep::Validate { var, .. } => var,
        }
    }

    pub fn skipped(&self) -> bool {
        match self {
            IrStep::Capture { skip, .. } | IrStep::Validate { skip, .. } => *skip,
        }
    }
}

impl IrRecipe {
    pub fn compile(raw: RawRecipe) -> Result<Self, FlowError> {
        if raw.id.is_empty() {
            return Err(FlowError::Invalid {
                id: raw.id,
                msg: "empty id".into(),
            });
        }
        if raw.steps.is_empty() {
            return Err(FlowError::Invalid {
                id: raw.id,
                msg: "no steps".into(),
            });
        }
        let steps = raw
            .steps
            .into_iter()
            .map(|s| match s {
                RawStep::Capture {
                    capture,
                    operation,
                    source,
                    skip,
                } => {
                    if let Some(src) = source.as_deref() {
                        if src != "fixture" && src != "dut" {
                            return Err(FlowError::Invalid {
                                id: raw.id.clone(),
                                msg: format!("unknown source {src}"),
                            });
                        }
                    }
                    Ok(IrStep::Capture {
                        var: capture,
                        capability: operation,
                        skip,
                    })
                }
                RawStep::Validate {
                    validate,
                    rule_ref,
                    skip,
                } => Ok(IrStep::Validate {
                    var: validate,
                    rule_ref,
                    skip,
                }),
            })
            .collect::<Result<Vec<_>, FlowError>>()?;
        Ok(IrRecipe {
            id: raw.id,
            requires: raw.requires,
            precondition: raw.precondition,
            steps,
            on_error: raw.on_error,
            evidence: raw.evidence,
        })
    }
}

/// Lint diagnostics (plan §4 `bpic flow lint`): unknown capability keys and
/// missing evidence entries are errors, not warnings, in production profiles.
pub fn lint(recipe: &IrRecipe, known_capabilities: &[&str]) -> Vec<String> {
    let mut out = Vec::new();
    for step in &recipe.steps {
        if let IrStep::Capture { capability, .. } = step {
            if !known_capabilities.contains(&capability.as_str()) {
                out.push(format!(
                    "recipe {}: unknown capability '{capability}'",
                    recipe.id
                ));
            }
        }
    }
    if recipe.evidence.is_empty() {
        out.push(format!("recipe {}: no evidence declared", recipe.id));
    }
    out
}

pub fn compile_yaml(src: &str) -> Result<Vec<IrRecipe>, FlowError> {
    let file: RecipeFile = serde_yaml::from_str(src)?;
    file.recipes.into_iter().map(IrRecipe::compile).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const IDENTITY_YAML: &str = r#"
recipes:
  - id: fixture.identity
    requires: [fixture.identity.read]
    precondition: deenergized_verified
    steps:
      - op: capture
        capture: fixture_sn
        operation: fixture.identity.read
        source: fixture
      - op: validate
        validate: fixture_sn
        rule_ref: station_profile.expected_fixture
    on_error: hold_station
    evidence: [site, profile_hash, firmware, raw_response, parsed_identity]
"#;

    #[test]
    fn compiles_identity_recipe() {
        let rs = compile_yaml(IDENTITY_YAML).unwrap();
        assert_eq!(rs.len(), 1);
        assert_eq!(rs[0].id, "fixture.identity");
        assert!(lint(&rs[0], &["fixture.identity.read"]).is_empty());
    }

    #[test]
    fn rejects_unknown_field() {
        let bad = IDENTITY_YAML.replace("on_error:", "on_errum:");
        assert!(compile_yaml(&bad).is_err());
    }

    #[test]
    fn rejects_unknown_source() {
        let bad = IDENTITY_YAML.replace("source: fixture", "source: cloud");
        assert!(compile_yaml(&bad).is_err());
    }

    #[test]
    fn a_step_can_be_disabled_without_being_removed() {
        let yaml = IDENTITY_YAML.replace(
            "        capture: fixture_sn",
            "        capture: fixture_sn\n        skip: true",
        );
        let rs = compile_yaml(&yaml).unwrap();
        // The step is still there — the flow does not silently lose it.
        assert_eq!(rs[0].steps.len(), 2);
        assert!(rs[0].steps[0].skipped());
        assert!(!rs[0].steps[1].skipped());
        // Disabling does not launder an unknown capability.
        assert!(!lint(&rs[0], &["other.cap"]).is_empty());
    }

    #[test]
    fn lint_flags_unknown_capability() {
        let rs = compile_yaml(IDENTITY_YAML).unwrap();
        let diags = lint(&rs[0], &["other.cap"]);
        assert!(!diags.is_empty());
    }
}
