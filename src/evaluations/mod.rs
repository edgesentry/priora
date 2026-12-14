mod ask;
mod collect;
mod report;

pub(crate) use ask::ask_evaluations;
pub use collect::opened_unlinked_missing_required_fields;
pub(crate) use collect::{collect_evaluations, collect_latchbench};
pub(crate) use report::ask_evaluations_report;

pub(crate) const INTENT: &str = "evaluations_on_robot_environment";
pub(crate) const UNLINKED_INTENT: &str = "unlinked_opened_evaluation_sources";
pub(crate) const OPENED_EVALUATION_SOURCE_KIND: &str = "OpenedEvaluationSource";
pub(crate) const SIMULATION_EVALUATION_KIND: &str = "SimulationEvaluation";

#[cfg(test)]
mod tests;
