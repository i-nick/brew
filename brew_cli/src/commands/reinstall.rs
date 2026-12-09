//! `reinstall`: uninstall and install again, as Homebrew does. Bottles are
//! downloaded before anything is removed, so a failed download leaves the
//! installed version in place.

use console::style;

use crate::ui::StdUi;
use crate::utils::{normalize_formula_name, resolve_installed_name};

pub async fn execute(
    installer: &mut brew_io::Installer,
    formulas: Vec<String>,
    ui: &mut StdUi,
) -> Result<(), brew_core::Error> {
    let mut names = Vec::with_capacity(formulas.len());
    for formula in &formulas {
        let name = normalize_formula_name(formula)?;
        names.push(resolve_installed_name(installer, &name)?);
    }

    let requests = installer.bottles_to_prefetch(&names).await;
    if !requests.is_empty() {
        ui.heading(format!(
            "Downloading {} bottles...",
            style(requests.len()).bold()
        ))
        .map_err(ui_error)?;
        let failures = installer.prefetch_bottles(requests, None, |_| {}).await;
        if let Some(failure) = failures.into_iter().next() {
            return Err(brew_core::Error::NetworkFailure {
                message: format!(
                    "could not download {}: {}. Nothing was uninstalled",
                    failure.name, failure.error
                ),
            });
        }
    }

    let installed: Vec<String> = names
        .iter()
        .filter(|name| installer.is_installed(name))
        .cloned()
        .collect();
    if !installed.is_empty() {
        ui.heading(format!(
            "Uninstalling {}...",
            style(installed.join(", ")).bold()
        ))
        .map_err(ui_error)?;
        // Keep etc/ and var/, as Homebrew's reinstall does.
        for name in &installed {
            installer.uninstall(name, true)?;
        }
    }

    crate::commands::install::execute(installer, names, false, false, ui).await
}

fn ui_error(err: std::io::Error) -> brew_core::Error {
    brew_core::Error::StoreCorruption {
        message: format!("failed to write CLI output: {err}"),
    }
}
