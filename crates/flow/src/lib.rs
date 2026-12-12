//! Schema-versioned recipe (YAML authored) → typed immutable IR (plan §3).
//! R1 scope: the `fixture.identity` flow family plus the CYG-faithful
//! `measure` item (plan execution audit); the compiler rejects unknown fields
//! and unsupported steps rather than skipping them.
//!
//! The `measure` step mirrors one row of a CYG test-plan CSV (evidence:
//! `python-sequencer/x527/sequencer/sequence.py` + the production plan
//! `BPIC_P1_FCT_CYG_TP1V08__0923V1.csv`): a function, its parameters, its
//! limits, what it captures, its soft-bin code and its reporting metadata.
//! Load-time checks follow the vendor: a limit range must be numeric, a
//! variable may not be used before an earlier step initializes it.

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
    /// Plan version, mirroring the CYG `[name]__[version].csv` naming
    /// (`sequence.py::parse_file_name`). Reported with the run, never invented.
    #[serde(default)]
    pub version: Option<String>,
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
// The measure variant carries the plan row's full metadata; boxing it would
// add indirection to every authoring-side match for a structure that is
// built once per recipe, never on a hot path.
#[allow(clippy::large_enum_variant)]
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
    /// measure: one CYG plan item — call `function`, judge the reply against
    /// `low`/`high`, capture the value, carry the soft-bin code. Field names
    /// and defaults mirror the vendor CSV columns (see module doc).
    Measure {
        /// Display name (CYG `SUBTESTNAME`); defaults to the function name.
        #[serde(default)]
        tid: Option<String>,
        /// Plan group (CYG `TESTNAME`). Metadata for display and journaling;
        /// groups never reorder execution — CSV/recipe order is the order.
        #[serde(default)]
        group: Option<String>,
        /// CYG `FUNCTION`, e.g. `MCU.selfcheck`, `MCU.GetInfo`, `fixture.delay`.
        function: String,
        /// CYG `PARAM1`; `[[var]]` placeholders are substituted from earlier
        /// captures at run time (the compiler refuses a variable that no
        /// earlier step initializes — the vendor's load-time KeyError).
        #[serde(default)]
        param1: Option<String>,
        /// CYG `PARAM2`, passed through verbatim. Output capture is spelled
        /// with `capture:` instead of the vendor's `[[x]]`/`{{x}}`/`<<x>>`
        /// parameter syntax; the mapping is documented in the audit.
        #[serde(default)]
        param2: Option<String>,
        /// Store the measured value under this variable name (CYG `returned_val`).
        #[serde(default)]
        capture: Option<String>,
        /// CYG `LOW`. With `high`: equal strings → exact match (`||` lists
        /// allowed values); different → inclusive numeric range.
        #[serde(default)]
        low: Option<String>,
        /// CYG `HIGH`.
        #[serde(default)]
        high: Option<String>,
        /// CYG `TIMEOUT`, milliseconds. Default 3000 (`sequence.py::DEFAULT_TIMEOUT`);
        /// a function literally named `delay` auto-derives max(2×param1, 500).
        #[serde(default)]
        timeout_ms: Option<u64>,
        /// CYG `SBINCODE` — the soft bin a failure of this item is binned to.
        #[serde(default)]
        sbin: Option<String>,
        /// CYG `ERRORCODE`.
        #[serde(default)]
        errorcode: Option<String>,
        /// CYG `VISIBLE` (default true). Display metadata for the console.
        #[serde(default)]
        visible: Option<bool>,
        /// CYG `DESCRIPTION`. The exact text `SKIP_LIMIT_CHECK` suppresses the
        /// limit judgement, as in the vendor.
        #[serde(default)]
        description: Option<String>,
        /// CYG `KEY`/`VAL` filter: the item runs only while `var` equals
        /// `value` (station/lot-conditional steps).
        #[serde(default)]
        run_if: Option<RawRunIf>,
        /// Authoring-time disable, as on `capture`/`validate`.
        #[serde(default)]
        skip: bool,
    },
}

/// CYG `KEY`/`VAL` pair, authored as `run_if: {var: …, value: …}`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RawRunIf {
    pub var: String,
    pub value: String,
}

/// Compiled IR — immutable, fully resolved, lint-verified.
#[derive(Debug, Clone, Serialize)]
pub struct IrRecipe {    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub requires: Vec<String>,
    pub precondition: Option<String>,
    pub steps: Vec<IrStep>,
    pub on_error: Option<String>,
    pub evidence: Vec<String>,
}

/// How a measured value is judged against its limits
/// (`sequence.py::TestItem.match` / `between`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Judge {
    /// `LOW == HIGH`: the value, trimmed, must equal one of the `||`-separated
    /// allowed values exactly (string comparison — the vendor compares strings).
    Match,
    /// `LOW != HIGH`: inclusive numeric range; a value that is not a number
    /// fails, exactly as the vendor's `between()` does.
    Between,
}

/// A resolved limit pair. Both bounds are kept as authored strings: the
/// journal must quote the plan, not a re-formatted copy of it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Limits {
    pub low: String,
    pub high: String,
    pub judge: Judge,
}

/// The variables the vendor seeds before a plan runs
/// (`sequence.py::TestSequence.__init__`). A `[[x]]` placeholder may name any
/// of these or a variable an earlier step captures.
pub const CYG_DEFAULT_VARS: &[&str] = &[
    "factory_name",
    "scanned_sn",
    "stationName",
    "line_number",
    "line_id",
    "line_name",
    "station_id",
    "channel",
    "result",
];

/// CYG `DEFAULT_TIMEOUT`, milliseconds (`sequence.py`).
pub const DEFAULT_TIMEOUT_MS: u64 = 3000;

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "op", rename_all = "snake_case")]
// As on RawStep: the measure variant is the plan row itself; recipes are
// compiled once and the extra variant size never sits on a hot path.
#[allow(clippy::large_enum_variant)]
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
    /// One CYG plan item, resolved: limits parsed, timeout defaulted, name
    /// filled in. The executor calls the backend's function dispatch with it.
    Measure {
        tid: String,
        group: Option<String>,
        function: String,
        param1: Option<String>,
        param2: Option<String>,
        capture: Option<String>,
        limits: Option<Limits>,
        timeout_ms: u64,
        sbin: Option<String>,
        errorcode: Option<String>,
        visible: bool,
        description: String,
        run_if: Option<(String, String)>,
        skip: bool,
    },
}

impl IrStep {
    /// The authoring name of this step — what a journal, a log, a result and a
    /// debug prompt all call "the step".
    pub fn name(&self) -> &str {
        match self {
            IrStep::Capture { var, .. } | IrStep::Validate { var, .. } => var,
            IrStep::Measure { tid, .. } => tid,
        }
    }

    pub fn skipped(&self) -> bool {
        match self {
            IrStep::Capture { skip, .. } | IrStep::Validate { skip, .. } => *skip,
            IrStep::Measure { skip, .. } => *skip,
        }
    }

    /// The variable this step initializes, if any — what later steps may
    /// reference with `[[x]]` or read through `run_if`.
    pub fn initializes(&self) -> Option<&str> {
        match self {
            IrStep::Capture { var, .. } => Some(var),
            IrStep::Validate { .. } => None,
            IrStep::Measure { capture, .. } => capture.as_deref(),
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
        // Variables a `[[x]]` placeholder may name: the vendor's seeded set plus
        // everything an earlier step captures. The vendor raises at *load* time
        // when a step uses a variable no earlier row initializes
        // (`sequence.py`: "variable … used before initialized"); the compiler
        // keeps that promise — a recipe that cannot run is rejected here, not
        // halfway through a station run.
        let mut initialized: Vec<String> =
            CYG_DEFAULT_VARS.iter().map(|s| (*s).to_string()).collect();
        let mut steps = Vec::with_capacity(raw.steps.len());
        for s in raw.steps {
            let step = match s {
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
                    initialized.push(capture.clone());
                    IrStep::Capture {
                        var: capture,
                        capability: operation,
                        skip,
                    }
                }
                RawStep::Validate {
                    validate,
                    rule_ref,
                    skip,
                } => IrStep::Validate {
                    var: validate,
                    rule_ref,
                    skip,
                },
                RawStep::Measure {
                    tid,
                    group,
                    function,
                    param1,
                    param2,
                    capture,
                    low,
                    high,
                    timeout_ms,
                    sbin,
                    errorcode,
                    visible,
                    description,
                    run_if,
                    skip,
                } => {
                    if function.trim().is_empty() {
                        return Err(FlowError::Invalid {
                            id: raw.id.clone(),
                            msg: "measure step without a function".into(),
                        });
                    }
                    let tid = tid
                        .map(|t| t.trim().to_string())
                        .filter(|t| !t.is_empty())
                        .unwrap_or_else(|| function.clone());
                    // Limits: both bounds or neither (the vendor reads both,
                    // and a one-sided range cannot be judged).
                    let description = description.unwrap_or_default();
                    let limits = match (low, high) {
                        (None, None) => None,
                        (Some(_), None) | (None, Some(_)) => {
                            return Err(FlowError::Invalid {
                                id: raw.id.clone(),
                                msg: format!(
                                    "measure {tid}: limits need both LOW and HIGH, or neither"
                                ),
                            })
                        }
                        (Some(l), Some(h)) => {
                            // The vendor suppresses judgement for the exact
                            // description SKIP_LIMIT_CHECK (sequence.py).
                            if description == "SKIP_LIMIT_CHECK" {
                                None
                            } else if l == h {
                                if l == "String" {
                                    // sequence.py: low == high == 'String' carries no judge.
                                    None
                                } else {
                                    Some(Limits {
                                        low: l,
                                        high: h,
                                        judge: Judge::Match,
                                    })
                                }
                            } else {
                                // A numeric range must parse at load time, as in
                                // the vendor — a range that cannot be judged is
                                // an authoring error, not a run-time surprise.
                                let _: f64 = l.parse().map_err(|_| FlowError::Invalid {
                                    id: raw.id.clone(),
                                    msg: format!("measure {tid}: LOW '{l}' is not a number"),
                                })?;
                                let _: f64 = h.parse().map_err(|_| FlowError::Invalid {
                                    id: raw.id.clone(),
                                    msg: format!("measure {tid}: HIGH '{h}' is not a number"),
                                })?;
                                Some(Limits {
                                    low: l,
                                    high: h,
                                    judge: Judge::Between,
                                })
                            }
                        }
                    };
                    // `[[x]]` placeholders in param1 must name a variable some
                    // earlier step (or the vendor's seed set) initializes.
                    if let Some(p1) = param1.as_deref() {
                        for name in extract_brackets(p1) {
                            if !initialized.iter().any(|v| v == &name) {
                                return Err(FlowError::Invalid {
                                    id: raw.id.clone(),
                                    msg: format!(
                                        "in measure {tid} variable '{name}' used before initialized"
                                    ),
                                });
                            }
                        }
                    }
                    // Timeout: the vendor's default, with the auto-derive that
                    // applies only to a function literally named `delay`
                    // (AUTO_TIMEOUT_FUNCS matches the full function name, so
                    // `fixture.delay` does *not* auto-derive — kept faithful).
                    let timeout_ms = timeout_ms.or_else(|| {
                        if function.eq_ignore_ascii_case("delay") {
                            param1.as_deref().and_then(|p| p.trim().parse::<u64>().ok())
                        } else {
                            None
                        }
                    })
                    .map(|ms| {
                        if function.eq_ignore_ascii_case("delay") {
                            (2 * ms).max(500)
                        } else {
                            ms
                        }
                    })
                    .unwrap_or(DEFAULT_TIMEOUT_MS);
                    if let Some(c) = capture.as_deref() {
                        initialized.push(c.to_string());
                    }
                    IrStep::Measure {
                        tid,
                        group,
                        function,
                        param1,
                        param2,
                        capture,
                        limits,
                        timeout_ms,
                        sbin,
                        errorcode,
                        visible: visible.unwrap_or(true),
                        description,
                        run_if: run_if.map(|r| (r.var, r.value)),
                        skip,
                    }
                }
            };
            steps.push(step);
        }
        Ok(IrRecipe {
            id: raw.id,
            version: raw.version,
            requires: raw.requires,
            precondition: raw.precondition,
            steps,
            on_error: raw.on_error,
            evidence: raw.evidence,
        })
    }
}

/// The names inside `[[…]]` of a parameter string, in order.
fn extract_brackets(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = s;
    while let Some(start) = rest.find("[[") {
        let after = &rest[start + 2..];
        match after.find("]]") {
            Some(end) => {
                out.push(after[..end].trim().to_string());
                rest = &after[end + 2..];
            }
            None => break,
        }
    }
    out
}

/// Lint diagnostics (plan §4 `bpic flow lint`): unknown capability keys,
/// unknown rule refs, unknown measure functions and missing evidence entries
/// are errors, not warnings, in production profiles.
///
/// Function names are compared case-insensitively: the vendor lowercases the
/// FUNCTION column before dispatch (`sequence.py::TestItem.__init__`), so a
/// plan that runs on CYG runs here whatever its casing.
pub fn lint(
    recipe: &IrRecipe,
    known_capabilities: &[&str],
    known_rules: &[&str],
    known_functions: &[&str],
) -> Vec<String> {
    let mut out = Vec::new();
    for step in &recipe.steps {
        match step {
            IrStep::Capture { capability, .. } => {
                if !known_capabilities.contains(&capability.as_str()) {
                    out.push(format!(
                        "recipe {}: unknown capability '{capability}'",
                        recipe.id
                    ));
                }
            }
            IrStep::Validate { rule_ref, .. } => {
                if !known_rules.contains(&rule_ref.as_str()) {
                    out.push(format!(
                        "recipe {}: unknown rule '{rule_ref}'",
                        recipe.id
                    ));
                }
            }
            IrStep::Measure { tid, function, .. } => {
                if !known_functions
                    .iter()
                    .any(|k| k.eq_ignore_ascii_case(function))
                {
                    out.push(format!(
                        "recipe {}: measure {tid} calls unknown function '{function}'",
                        recipe.id
                    ));
                }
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
        assert!(lint(&rs[0], &["fixture.identity.read"], &["station_profile.expected_fixture"], &[]).is_empty());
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
        assert!(!lint(&rs[0], &["other.cap"], &[], &[]).is_empty());
    }

    #[test]
    fn lint_flags_unknown_capability() {
        let rs = compile_yaml(IDENTITY_YAML).unwrap();
        let diags = lint(&rs[0], &["other.cap"], &[], &[]);
        assert!(!diags.is_empty());
    }

    #[test]
    fn lint_flags_unknown_rule_refs() {
        // A rule the executor does not know is an error, not a warning: an
        // unknown rule that reaches a journal is a check nobody performed.
        let yaml = r#"
recipes:
  - id: rulecheck
    steps:
      - op: capture
        capture: fixture_sn
        operation: fixture.identity.read
      - op: validate
        validate: fixture_sn
        rule_ref: station_profile.expected_fixturee
    evidence: [site]
"#;
        let rs = compile_yaml(yaml).unwrap();
        let diags = lint(&rs[0], &["fixture.identity.read"], &["station_profile.expected_fixture"], &[]);
        assert_eq!(diags.len(), 1, "{diags:?}");
        assert!(diags[0].contains("unknown rule"), "{diags:?}");
        // The known rule passes.
        let ok = yaml.replace("expected_fixturee", "expected_fixture");
        let rs = compile_yaml(&ok).unwrap();
        assert!(lint(&rs[0], &["fixture.identity.read"], &["station_profile.expected_fixture"], &[]).is_empty());
    }

    // ---- CYG-faithful `measure` items (plan execution audit) ----

    const MEASURE_YAML: &str = r#"
recipes:
  - id: bpic.mcu_info_selftest
    version: "1V00"
    steps:
      - op: measure
        tid: SELF_TEST
        group: Fixture_info
        function: MCU.selfcheck
        low: "1"
        high: "1"
        timeout_ms: 5000
        sbin: "101"
      - op: measure
        tid: MCU_SN
        function: MCU.GetInfo
        param1: MCUCB_SN
        capture: MCUCB_SN
      - op: measure
        tid: USE_SN
        function: MCU.GetInfo
        param1: "[[MCUCB_SN]]"
    evidence: [site]
"#;

    #[test]
    fn a_measure_item_resolves_like_a_cyg_plan_row() {
        let rs = compile_yaml(MEASURE_YAML).unwrap();
        let r = &rs[0];
        assert_eq!(r.version.as_deref(), Some("1V00"));
        match &r.steps[0] {
            IrStep::Measure {
                tid, group, function, limits, timeout_ms, sbin, visible, ..
            } => {
                assert_eq!(tid, "SELF_TEST");
                assert_eq!(group.as_deref(), Some("Fixture_info"));
                assert_eq!(function, "MCU.selfcheck");
                // LOW == HIGH → exact string match, as in sequence.py.
                let l = limits.as_ref().expect("limits present");
                assert!(matches!(l.judge, Judge::Match));
                assert_eq!(l.low, "1");
                assert_eq!(l.high, "1");
                assert_eq!(*timeout_ms, 5000);
                assert_eq!(sbin.as_deref(), Some("101"));
                assert!(*visible);
            }
            other => panic!("expected measure, got {other:?}"),
        }
        // No limits authored → no judgement, and the vendor default timeout.
        match &r.steps[1] {
            IrStep::Measure { limits, timeout_ms, .. } => {
                assert!(limits.is_none());
                assert_eq!(*timeout_ms, DEFAULT_TIMEOUT_MS);
            }
            other => panic!("expected measure, got {other:?}"),
        }
    }

    #[test]
    fn a_numeric_range_is_between_and_must_parse() {
        let yaml = MEASURE_YAML.replace(
            "        low: \"1\"\n        high: \"1\"",
            "        low: \"1\"\n        high: \"16\"",
        );
        let rs = compile_yaml(&yaml).unwrap();
        match &rs[0].steps[0] {
            IrStep::Measure { limits, .. } => {
                let l = limits.as_ref().expect("limits");
                assert!(matches!(l.judge, Judge::Between));
                assert_eq!(l.low, "1");
                assert_eq!(l.high, "16");
            }
            other => panic!("{other:?}"),
        }
        // A range that cannot be judged is an authoring error (the vendor
        // raises at load; this compiler refuses earlier).
        let bad = MEASURE_YAML.replace("        high: \"1\"", "        high: \"abc\"");
        assert!(compile_yaml(&bad).is_err());
    }

    #[test]
    fn one_sided_limits_are_refused_at_compile_time() {
        let bad = MEASURE_YAML.replace("        high: \"1\"\n", "");
        let e = compile_yaml(&bad).unwrap_err();
        assert!(e.to_string().contains("both LOW and HIGH"), "{e}");
    }

    #[test]
    fn a_variable_used_before_it_is_initialized_is_refused() {
        // Same promise the vendor keeps at plan load: no placeholder may name
        // a variable no earlier row initializes.
        let yaml = r#"
recipes:
  - id: bad
    steps:
      - op: measure
        function: MCU.GetInfo
        param1: "[[NOPE]]"
    evidence: [site]
"#;
        let e = compile_yaml(yaml).unwrap_err();
        assert!(
            e.to_string().contains("used before initialized"),
            "{e}"
        );
    }

    #[test]
    fn skip_limit_check_suppresses_the_judgement() {
        let yaml = MEASURE_YAML.replace(
            "        sbin: \"101\"",
            "        sbin: \"101\"\n        description: SKIP_LIMIT_CHECK",
        );
        let rs = compile_yaml(&yaml).unwrap();
        match &rs[0].steps[0] {
            IrStep::Measure { limits, .. } => assert!(limits.is_none()),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn lint_checks_measure_functions_case_insensitively() {
        let rs = compile_yaml(MEASURE_YAML).unwrap();
        // The vendor lowercases FUNCTION before dispatch, so lint must not
        // care about casing either.
        assert!(lint(&rs[0], &[], &[], &["mcu.selfcheck", "mcu.getinfo"]).is_empty());
        // Both MCU.GetInfo steps are flagged; SELF_TEST is not.
        let diags = lint(&rs[0], &[], &[], &["mcu.selfcheck"]);
        assert_eq!(diags.len(), 2, "{diags:?}");
        assert!(diags.iter().all(|d| d.contains("MCU.GetInfo")), "{diags:?}");
    }

    #[test]
    fn a_measure_step_can_be_disabled_like_any_other() {
        let yaml = MEASURE_YAML.replace(
            "        sbin: \"101\"",
            "        sbin: \"101\"\n        skip: true",
        );
        let rs = compile_yaml(&yaml).unwrap();
        assert!(rs[0].steps[0].skipped());
        // Disabling keeps the step in the plan; it is a recorded decision.
        assert_eq!(rs[0].steps.len(), 3);
    }
}
