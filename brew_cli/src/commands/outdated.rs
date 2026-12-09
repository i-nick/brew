use console::style;

use crate::compat::{Kind, display_name, is_cask};

pub async fn execute(
    installer: &mut brew_io::Installer,
    quiet: bool,
    verbose: bool,
    json: Option<&str>,
    kind: Kind,
) -> Result<(), brew_core::Error> {
    let (outdated, warnings) = installer.check_outdated().await?;
    let outdated: Vec<_> = outdated
        .into_iter()
        .filter(|pkg| kind.matches(&pkg.name))
        .collect();

    // Warnings always go to stderr (never pollute stdout, especially in --json mode)
    for warning in &warnings {
        eprintln!("{} {}", style("Warning:").yellow().bold(), warning);
    }

    if let Some(version) = json {
        let json_output = if version == "v2" {
            build_json_v2_output(&outdated)
        } else {
            serde_json::Value::Array(build_json_output(&outdated))
        };
        println!("{}", serde_json::to_string_pretty(&json_output).unwrap());
        return Ok(());
    }

    // Like Homebrew, print bare names when another program reads the output.
    let quiet = quiet || (!verbose && !std::io::IsTerminal::is_terminal(&std::io::stdout()));

    if outdated.is_empty() {
        if !quiet {
            println!(
                "{} All packages are up to date.",
                style("==>").cyan().bold()
            );
        }
        return Ok(());
    }

    for pkg in &outdated {
        println!("{}", format_outdated_line(pkg, quiet, verbose));
    }

    Ok(())
}

fn package_json(pkg: &brew_io::OutdatedPackage) -> serde_json::Value {
    serde_json::json!({
        "name": display_name(&pkg.name, true),
        "installed_versions": [pkg.installed_version],
        "current_version": pkg.current_version,
        "pinned": false,
        "pinned_version": null,
    })
}

/// Homebrew's `--json` (v1): one array of formulas and casks.
fn build_json_output(outdated: &[brew_io::OutdatedPackage]) -> Vec<serde_json::Value> {
    outdated.iter().map(package_json).collect()
}

/// Homebrew's `--json=v2`: formulas and casks apart.
fn build_json_v2_output(outdated: &[brew_io::OutdatedPackage]) -> serde_json::Value {
    let (casks, formulae): (Vec<_>, Vec<_>) = outdated.iter().partition(|pkg| is_cask(&pkg.name));
    serde_json::json!({
        "formulae": formulae.into_iter().map(package_json).collect::<Vec<_>>(),
        "casks": casks.into_iter().map(package_json).collect::<Vec<_>>(),
    })
}

fn format_outdated_line(pkg: &brew_io::OutdatedPackage, quiet: bool, verbose: bool) -> String {
    if quiet {
        display_name(&pkg.name, true).to_string()
    } else if verbose {
        format!(
            "{} {} {} {}",
            pkg.name,
            style(&pkg.installed_version).red(),
            style("→").dim(),
            style(&pkg.current_version).green(),
        )
    } else {
        format!(
            "{} ({}) < {}",
            pkg.name, pkg.installed_version, pkg.current_version
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{build_json_output, format_outdated_line};

    fn tap_pkg() -> brew_io::OutdatedPackage {
        brew_io::OutdatedPackage {
            name: "hashicorp/tap/terraform".to_string(),
            installed_version: "1.10.0".to_string(),
            current_version: "1.11.0".to_string(),
            installed_sha256: "old".to_string(),
            current_sha256: "new".to_string(),
            is_source_build: false,
        }
    }

    #[test]
    fn format_outdated_line_preserves_full_tap_name() {
        let rendered = format_outdated_line(&tap_pkg(), false, false);
        assert!(rendered.starts_with("hashicorp/tap/terraform"));
    }

    #[test]
    fn build_json_output_preserves_full_tap_name() {
        let json = build_json_output(&[tap_pkg()]);
        assert_eq!(json[0]["name"], "hashicorp/tap/terraform");
        assert_eq!(json[0]["pinned"], false);
    }

    #[test]
    fn json_v2_separates_casks_and_strips_marker() {
        let mut cask = tap_pkg();
        cask.name = "cask:zed".to_string();
        let json = super::build_json_v2_output(&[tap_pkg(), cask]);
        assert_eq!(json["formulae"][0]["name"], "hashicorp/tap/terraform");
        assert_eq!(json["casks"][0]["name"], "zed");
    }
}
