use std::path::Path;

use brew_io::InstalledKeg;
use console::style;

use crate::compat::{Kind, Layout, display_name, is_cask};
use crate::utils::as_cask_name;

pub struct ListOptions {
    pub names: Vec<String>,
    pub all: bool,
    pub kind: Kind,
    pub one_per_line: bool,
    pub versions: bool,
    pub full_name: bool,
    pub pinned: bool,
}

impl ListOptions {
    /// Any flag only Homebrew has asks for Homebrew's output.
    fn homebrew_style(&self) -> bool {
        self.kind != Kind::Any
            || self.one_per_line
            || self.versions
            || self.full_name
            || self.pinned
    }
}

pub fn execute(
    database: &brew_io::Database,
    layout: &Layout,
    options: ListOptions,
) -> Result<(), brew_core::Error> {
    if !options.names.is_empty() {
        return list_named(database, layout, &options);
    }

    // b has no pinning.
    if options.pinned {
        return Ok(());
    }

    let piped = !std::io::IsTerminal::is_terminal(&std::io::stdout());
    if options.homebrew_style() || piped {
        // Homebrew lists every installed package, dependencies included.
        for keg in database.list_installed()? {
            if options.kind.matches(&keg.name) {
                println!("{}", homebrew_line(&keg, &options));
            }
        }
        return Ok(());
    }

    let installed = if options.all {
        database.list_installed()?
    } else {
        database.list_requested_installed()?
    };

    if installed.is_empty() {
        println!("No formulas installed.");
    } else {
        for keg in installed {
            println!("{} {}", style(&keg.name).bold(), style(&keg.version).dim());
        }
    }

    Ok(())
}

fn homebrew_line(keg: &InstalledKeg, options: &ListOptions) -> String {
    let name = display_name(&keg.name, options.full_name);
    if options.versions {
        format!("{name} {}", keg.version)
    } else {
        name.to_string()
    }
}

/// `brew list NAME...`: each one's files (or version with --versions), and a
/// failure if any is not installed, which scripts use as an installed check.
fn list_named(
    database: &brew_io::Database,
    layout: &Layout,
    options: &ListOptions,
) -> Result<(), brew_core::Error> {
    let mut missing = None;
    for requested in &options.names {
        let keg = find_installed(database, requested, options.kind);
        let Some(keg) = keg else {
            missing.get_or_insert_with(|| requested.clone());
            continue;
        };
        if options.versions {
            println!("{}", homebrew_line(&keg, options));
        } else if is_cask(&keg.name) {
            println!("{}", display_name(&keg.name, options.full_name));
        } else {
            let keg_dir = layout
                .cellar()
                .join(crate::compat::formula_basename(&keg.name))
                .join(&keg.version);
            print_files(&keg_dir);
        }
    }
    match missing {
        Some(name) => Err(brew_core::Error::NotInstalled { name }),
        None => Ok(()),
    }
}

/// Look a name up as typed, as a cask when --cask is given or nothing else
/// matched, and by its short name for tap formulas.
pub fn find_installed(
    database: &brew_io::Database,
    name: &str,
    kind: Kind,
) -> Option<InstalledKeg> {
    let mut candidates = Vec::new();
    if kind != Kind::Cask {
        candidates.push(
            name.strip_prefix("homebrew/core/")
                .unwrap_or(name)
                .to_string(),
        );
    }
    if kind != Kind::Formula {
        candidates.push(as_cask_name(name));
    }
    for candidate in &candidates {
        if let Some(keg) = database.get_installed(candidate) {
            return Some(keg);
        }
    }
    if kind == Kind::Cask || name.contains('/') {
        return None;
    }
    // A tap formula asked for by its short name.
    database
        .list_installed()
        .ok()?
        .into_iter()
        .find(|keg| !is_cask(&keg.name) && display_name(&keg.name, false) == name)
}

fn print_files(dir: &Path) {
    let mut files: Vec<_> = walkdir::WalkDir::new(dir)
        .follow_links(false)
        .into_iter()
        .filter_map(Result::ok)
        .filter(|entry| !entry.file_type().is_dir())
        .map(|entry| entry.into_path())
        .collect();
    files.sort();
    for file in files {
        println!("{}", file.display());
    }
}
