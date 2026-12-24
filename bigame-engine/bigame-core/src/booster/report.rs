//! Reporting — and the distinction the whole project turns on.
//!
//! **"Applied" and "improved" are not the same claim**, and this module refuses
//! to let them be conflated. Writing `performance` to a knob and reading it back
//! proves the system changed. It does not prove a single frame got faster. The
//! only honest thing to say about performance without a measurement is that it
//! was not measured — so [`Outcome::NotMeasured`] is a first-class value here,
//! not an error state.
//!
//! A switch must not turn green because a D-Bus call was sent; everything
//! below makes success mean "written and read back".

use std::borrow::Cow;

use serde::{Deserialize, Serialize};

use super::knob::{Knob, Verification};
use super::plan::{Change, Skipped};
use crate::text::{Arg, N_, Text};

/// What happened to one planned change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppliedChange {
    /// The knob.
    pub knob: Knob,
    /// Value before.
    pub from: String,
    /// Value requested.
    pub to: String,
    /// Why it was attempted.
    pub rationale: String,
    /// Whether the system was observed to actually change.
    pub verification: Verification,
    /// Present when the write itself failed.
    pub error: Option<String>,
}

impl AppliedChange {
    /// True when the write succeeded **and** the read-back agreed.
    #[must_use]
    pub fn succeeded(&self) -> bool {
        self.error.is_none() && self.verification.is_confirmed()
    }

    /// One line describing the state transition, for the report UI.
    #[must_use]
    pub fn summary_text(&self) -> Text {
        Text::with(
            N_("%s: %s → %s"),
            [
                Arg::Text(self.knob.title_text()),
                Arg::Raw(self.from.clone()),
                Arg::Raw(self.to.clone()),
            ],
        )
    }

    /// [`Self::summary_text`] in English.
    #[must_use]
    pub fn summary(&self) -> String {
        self.summary_text().english()
    }
}

/// A metric's name as a sentence of its own. The names come from
/// `benchmark::METRICS`, where they are marked for translation.
fn metric_name(metric: &str) -> Arg {
    Arg::Text(Text {
        template: Cow::Owned(metric.to_owned()),
        args: Vec::new(),
    })
}

/// A performance claim. Deliberately tri-state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum Outcome {
    /// No benchmark was run, so nothing may be claimed. This is the correct,
    /// expected answer for an ordinary Booster activation — not a failure.
    NotMeasured,
    /// A measurement ran and the metric moved in the desired direction.
    Improved {
        /// Metric name, e.g. `P99 frametime`.
        metric: String,
        /// Baseline value.
        before: f64,
        /// Post-change value.
        after: f64,
        /// Unit, e.g. `ms`.
        unit: String,
    },
    /// A measurement ran and found no difference beyond its own noise floor.
    NoChange {
        /// Metric name.
        metric: String,
    },
    /// A measurement ran but the runs varied too much, or were too few, to
    /// tell a difference from noise either way.
    Inconclusive {
        /// Metric name.
        metric: String,
    },
    /// A measurement ran and the metric got worse.
    Regressed {
        /// Metric name.
        metric: String,
        /// Baseline value.
        before: f64,
        /// Post-change value.
        after: f64,
        /// Unit.
        unit: String,
    },
}

impl Outcome {
    /// The metric it is about.
    #[must_use]
    pub fn metric(&self) -> Option<&str> {
        match self {
            Self::NotMeasured => None,
            Self::Improved { metric, .. }
            | Self::NoChange { metric }
            | Self::Inconclusive { metric }
            | Self::Regressed { metric, .. } => Some(metric),
        }
    }

    /// Text safe to show a user. Never invents a number.
    #[must_use]
    pub fn describe_text(&self) -> Text {
        match self {
            Self::NotMeasured => Text::plain(N_("Performance impact not measured")),
            Self::Improved {
                metric,
                before,
                after,
                unit,
            } => Text::with(
                N_("%s: %s %s → %s %s"),
                [
                    metric_name(metric),
                    Arg::Raw(format!("{before:.1}")),
                    Arg::from(unit),
                    Arg::Raw(format!("{after:.1}")),
                    Arg::from(unit),
                ],
            ),
            Self::NoChange { metric } => {
                Text::with(N_("%s: no measurable change"), [metric_name(metric)])
            }
            Self::Inconclusive { metric } => Text::with(
                N_("%s: the runs varied too much to tell"),
                [metric_name(metric)],
            ),
            Self::Regressed {
                metric,
                before,
                after,
                unit,
            } => Text::with(
                N_("%s: %s %s → %s %s (worse)"),
                [
                    metric_name(metric),
                    Arg::Raw(format!("{before:.1}")),
                    Arg::from(unit),
                    Arg::Raw(format!("{after:.1}")),
                    Arg::from(unit),
                ],
            ),
        }
    }
}

/// The result of one Booster activation.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Report {
    /// One-line description of the machine.
    pub machine: String,
    /// Every change that was attempted.
    pub applied: Vec<AppliedChange>,
    /// Candidates that were considered and rejected, with reasons.
    pub skipped: Vec<Skipped>,
}

/// Build an [`AppliedChange`] describing a write that was never attempted
/// because it failed validation or the privileged call errored.
#[must_use]
pub fn failed(change: &Change, error: String) -> AppliedChange {
    AppliedChange {
        knob: change.knob.clone(),
        from: change.from.clone(),
        to: change.to.clone(),
        rationale: change.rationale.clone(),
        verification: Verification::Unreadable,
        error: Some(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok_change(knob: Knob) -> AppliedChange {
        AppliedChange {
            knob,
            from: "balanced".into(),
            to: "performance".into(),
            rationale: "because".into(),
            verification: Verification::Confirmed,
            error: None,
        }
    }

    #[test]
    fn a_write_that_did_not_take_is_not_a_success() {
        let mismatched = AppliedChange {
            verification: Verification::Mismatch {
                actual: "balanced".into(),
            },
            ..ok_change(Knob::PowerProfile)
        };
        // An accepted write whose read-back disagrees is not a success.
        assert!(!mismatched.succeeded());
        assert_eq!(mismatched.error, None, "the write itself did succeed");
    }

    #[test]
    fn unreadable_verification_is_not_a_success_either() {
        let unreadable = AppliedChange {
            verification: Verification::Unreadable,
            ..ok_change(Knob::CpuGovernor)
        };
        assert!(!unreadable.succeeded());
    }

    #[test]
    fn a_regression_is_reported_as_a_regression() {
        let o = Outcome::Regressed {
            metric: "1% low".into(),
            before: 84.0,
            after: 72.0,
            unit: "fps".into(),
        };
        assert!(o.describe_text().english().contains("worse"));
    }

    #[test]
    fn no_change_is_said_plainly() {
        assert_eq!(
            Outcome::NoChange {
                metric: "Average FPS".into()
            }
            .describe_text()
            .english(),
            "Average FPS: no measurable change"
        );
    }

    #[test]
    fn the_metric_name_is_translated_with_the_sentence() {
        let o = Outcome::NoChange {
            metric: "Average FPS".into(),
        };
        let pt = |s: &str| match s {
            "%s: no measurable change" => "%s: nenhuma mudança mensurável".to_owned(),
            "Average FPS" => "FPS médio".to_owned(),
            other => other.to_owned(),
        };
        assert_eq!(
            o.describe_text().render(&pt),
            "FPS médio: nenhuma mudança mensurável"
        );
    }

    #[test]
    fn change_summary_reads_as_a_transition() {
        assert_eq!(
            ok_change(Knob::PowerProfile).summary(),
            "Power profile: balanced → performance"
        );
    }
}
