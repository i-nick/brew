use brew_io::LinkDriftKind;
use console::style;

use crate::ui::StdUi;
use crate::utils::short_store_key;

pub async fn execute(
    installer: &mut brew_io::Installer,
    repair: bool,
    ui: &mut StdUi,
) -> Result<(), brew_core::Error> {
    ui.heading("Running diagnostics...").map_err(ui_error)?;

    let report = installer.doctor()?;
    let link_drift = installer.link_drift().await?;

    if report.is_healthy() && link_drift.is_empty() {
        ui.println(format!("    {} No issues found", style("✓").green()))
            .map_err(ui_error)?;
        return Ok(());
    }

    for orphan in &report.orphaned_cellar_kegs {
        ui.warn(format!(
            "Orphaned cellar keg: {}/{} (no DB record)",
            orphan.name, orphan.version
        ))
        .map_err(ui_error)?;
    }

    for missing in &report.missing_cellar_kegs {
        ui.warn(format!(
            "Missing cellar keg: {}/{} (DB record exists but {} is gone)",
            missing.name,
            missing.version,
            missing.expected_path.display()
        ))
        .map_err(ui_error)?;
    }

    for key in &report.orphaned_store_entries {
        ui.warn(format!(
            "Orphaned store entry: {} (no DB reference)",
            short_store_key(key)
        ))
        .map_err(ui_error)?;
    }

    for stale in &report.stale_store_refs {
        let status = if !stale.on_disk {
            "not on disk"
        } else if !stale.referenced_by_any_keg {
            "unreferenced"
        } else {
            "refcount mismatch"
        };
        ui.warn(format!(
            "Stale store ref: {} (refcount={}, {})",
            short_store_key(&stale.store_key),
            stale.refcount,
            status
        ))
        .map_err(ui_error)?;
    }

    for link in &report.broken_symlinks {
        ui.warn(format!("Broken symlink: {}", link.display()))
            .map_err(ui_error)?;
    }

    if report.stale_keg_file_records > 0 {
        ui.warn(format!(
            "{} stale keg_files records (referencing uninstalled kegs)",
            report.stale_keg_file_records
        ))
        .map_err(ui_error)?;
    }

    for drift in &link_drift {
        match drift.kind {
            LinkDriftKind::ExposedDependency { executables } => ui.warn(format!(
                "Exposed keg-only dependency: {} ({} {} in the brew bin directory)",
                drift.name,
                executables,
                pluralize("executable", executables)
            )),
            LinkDriftKind::NeedlesslyIsolated => ui.warn(format!(
                "Isolated formula: {} (not keg-only, nothing conflicts with linking it)",
                drift.name
            )),
        }
        .map_err(ui_error)?;
    }

    let issue_count = report.orphaned_cellar_kegs.len()
        + report.missing_cellar_kegs.len()
        + report.orphaned_store_entries.len()
        + report.stale_store_refs.len()
        + report.broken_symlinks.len()
        + usize::from(report.stale_keg_file_records > 0)
        + link_drift.len();

    ui.blank_line().map_err(ui_error)?;
    ui.heading(format!(
        "Found {} {}",
        style(issue_count).yellow().bold(),
        if issue_count == 1 { "issue" } else { "issues" }
    ))
    .map_err(ui_error)?;

    if !repair {
        ui.println(format!(
            "    Run {} to fix",
            style("b doctor --repair").bold()
        ))
        .map_err(ui_error)?;
        return Ok(());
    }

    ui.blank_line().map_err(ui_error)?;
    ui.heading("Repairing...").map_err(ui_error)?;

    let summary = installer.repair(&report)?;

    if summary.removed_orphaned_kegs > 0 {
        ui.bullet(format!(
            "Removed {} orphaned cellar {}",
            summary.removed_orphaned_kegs,
            pluralize("keg", summary.removed_orphaned_kegs)
        ))
        .map_err(ui_error)?;
    }
    if summary.removed_missing_records > 0 {
        ui.bullet(format!(
            "Removed {} stale DB {}",
            summary.removed_missing_records,
            pluralize("record", summary.removed_missing_records)
        ))
        .map_err(ui_error)?;
    }
    if summary.fixed_store_refs > 0 {
        ui.bullet(format!(
            "Fixed {} store {}",
            summary.fixed_store_refs,
            pluralize("ref", summary.fixed_store_refs)
        ))
        .map_err(ui_error)?;
    }
    if summary.removed_orphaned_store_entries > 0 {
        ui.bullet(format!(
            "Removed {} orphaned store {}",
            summary.removed_orphaned_store_entries,
            pluralize("entry", summary.removed_orphaned_store_entries)
        ))
        .map_err(ui_error)?;
    }
    if summary.removed_broken_symlinks > 0 {
        ui.bullet(format!(
            "Removed {} broken {}",
            summary.removed_broken_symlinks,
            pluralize("symlink", summary.removed_broken_symlinks)
        ))
        .map_err(ui_error)?;
    }
    if summary.pruned_keg_file_records > 0 {
        ui.bullet(format!(
            "Pruned {} stale keg_files {}",
            summary.pruned_keg_file_records,
            pluralize("record", summary.pruned_keg_file_records)
        ))
        .map_err(ui_error)?;
    }

    let drifted: Vec<String> = link_drift.into_iter().map(|drift| drift.name).collect();
    let relinked = installer.relink(&drifted).await?;
    if relinked > 0 {
        ui.bullet(format!(
            "Relinked {} {}",
            relinked,
            pluralize("formula", relinked)
        ))
        .map_err(ui_error)?;
    }

    let total_fixes = summary.total_fixes() + relinked;
    ui.blank_line().map_err(ui_error)?;
    ui.println(format!(
        "    {} Applied {} {}",
        style("✓").green(),
        total_fixes,
        pluralize("fix", total_fixes)
    ))
    .map_err(ui_error)?;

    Ok(())
}

fn pluralize(word: &str, count: usize) -> &str {
    if count == 1 {
        word
    } else {
        match word {
            "keg" => "kegs",
            "record" => "records",
            "ref" => "refs",
            "entry" => "entries",
            "symlink" => "symlinks",
            "executable" => "executables",
            "formula" => "formulae",
            "fix" => "fixes",
            "issue" => "issues",
            _ => word,
        }
    }
}

fn ui_error(err: std::io::Error) -> brew_core::Error {
    brew_core::Error::StoreCorruption {
        message: format!("failed to write CLI output: {err}"),
    }
}
