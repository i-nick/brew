mod cask;
pub mod install;

pub use install::doctor::{DiagnosticReport, LinkDrift, LinkDriftKind, RepairSummary};
pub use install::{
    CleanupCandidate, CleanupResult, ExecuteResult, InstallPlan, Installer, IsolatedLinkReason,
    LinkOutcome, OutdatedPackage, PrefetchFailure, create_installer,
};
