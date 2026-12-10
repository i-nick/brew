use std::path::Path;

use brew_io::InstalledKeg;
use chrono::{DateTime, Local};
use console::style;
use serde_json::{Value, json};

use crate::commands::list::find_installed;
use crate::compat::{Kind, Layout, display_name, formula_basename, is_cask};

pub fn execute(database: &brew_io::Database, formulas: &[String]) -> Result<(), brew_core::Error> {
    if formulas.is_empty() {
        let installed = database.list_installed()?;
        println!("{} kegs installed", installed.len());
        return Ok(());
    }
    for (i, formula) in formulas.iter().enumerate() {
        if i > 0 {
            println!();
        }
        print_one(database, formula)?;
    }
    Ok(())
}

fn print_one(database: &brew_io::Database, formula: &str) -> Result<(), brew_core::Error> {
    let formula = crate::utils::resolve_installed_name_read_only(database, formula)?;
    if let Some(keg) = database.get_installed(&formula) {
        let fields = installed_keg_fields(&keg);
        print_field("Name:", style(&fields.name).bold());
        print_field("Version:", &fields.version);
        print_field("Store key:", &fields.store_key);
        print_field("Installed:", &fields.installed);
    } else {
        println!("Formula '{}' is not installed.", formula);
    }

    Ok(())
}

pub struct JsonOptions<'a> {
    pub names: &'a [String],
    pub installed: bool,
    pub kind: Kind,
    /// "v1" or "v2"
    pub version: &'a str,
}

/// `brew info --json[=v2] [--installed] [NAME...]`. Each package's data is
/// Homebrew's API JSON, which has the shape `brew info --json` prints, with
/// the fields about this installation filled in from b's database.
pub async fn execute_json(
    database: &brew_io::Database,
    api: &brew_io::ApiClient,
    layout: &Layout,
    options: JsonOptions<'_>,
) -> Result<(), brew_core::Error> {
    let v2 = match options.version {
        "v1" => false,
        "v2" => true,
        other => {
            return Err(brew_core::Error::InvalidArgument {
                message: format!("invalid JSON version '{other}': use v1 or v2"),
            });
        }
    };
    if !v2 && options.kind == Kind::Cask {
        return Err(brew_core::Error::InvalidArgument {
            message: "casks need --json=v2".to_string(),
        });
    }
    if options.names.is_empty() && !options.installed {
        return Err(brew_core::Error::InvalidArgument {
            message: "name a formula or cask, or pass --installed".to_string(),
        });
    }

    // (name to look up, installed keg if any)
    let mut wanted: Vec<(String, Option<InstalledKeg>)> = Vec::new();
    if options.installed && options.names.is_empty() {
        for keg in database.list_installed()? {
            if options.kind.matches(&keg.name) && (v2 || !is_cask(&keg.name)) {
                wanted.push((keg.name.clone(), Some(keg)));
            }
        }
    } else {
        for name in options.names {
            let keg = find_installed(database, name, options.kind);
            if options.installed && keg.is_none() {
                return Err(brew_core::Error::NotInstalled { name: name.clone() });
            }
            let lookup = keg
                .as_ref()
                .map_or_else(|| name.clone(), |keg| keg.name.clone());
            wanted.push((lookup, keg));
        }
    }

    let mut formulae = Vec::new();
    let mut casks = Vec::new();
    for (name, keg) in wanted {
        let as_cask = keg.as_ref().is_some_and(|keg| is_cask(&keg.name))
            || is_cask(&name)
            || options.kind == Kind::Cask;
        if as_cask {
            casks.push(cask_json(api, &name, keg.as_ref()).await?);
            continue;
        }
        match formula_json(database, api, layout, &name, keg.as_ref()).await {
            Ok(value) => formulae.push(value),
            // Not a formula: try it as a cask, as Homebrew does.
            Err(brew_core::Error::MissingFormula { .. })
                if keg.is_none() && options.kind == Kind::Any && v2 =>
            {
                match cask_json(api, &name, None).await {
                    Ok(cask) => casks.push(cask),
                    Err(brew_core::Error::MissingFormula { .. }) => {
                        return Err(brew_core::Error::InvalidArgument {
                            message: format!(
                                "no available formula or cask with the name \"{name}\""
                            ),
                        });
                    }
                    Err(e) => return Err(e),
                }
            }
            Err(e) => return Err(e),
        }
    }

    let output = if v2 {
        json!({ "formulae": formulae, "casks": casks })
    } else {
        Value::Array(formulae)
    };
    println!("{}", serde_json::to_string_pretty(&output).unwrap());
    Ok(())
}

async fn formula_json(
    database: &brew_io::Database,
    api: &brew_io::ApiClient,
    layout: &Layout,
    name: &str,
    keg: Option<&InstalledKeg>,
) -> Result<Value, brew_core::Error> {
    let is_core = !name.contains('/');
    let mut value = match api.get_formula_json(formula_basename(name)).await {
        Ok(value) if is_core => value,
        Err(e) if keg.is_none() => return Err(e),
        // A tap formula, or the API is unreachable: build the record from
        // what the installation knows.
        _ => match keg {
            Some(keg) => fallback_formula_json(keg),
            None => {
                return Err(brew_core::Error::MissingFormula {
                    name: name.to_string(),
                });
            }
        },
    };

    let Some(object) = value.as_object_mut() else {
        return Ok(value);
    };
    let installed = match keg {
        Some(keg) => vec![installed_entry(database, keg)?],
        None => Vec::new(),
    };
    let linked = match keg {
        Some(keg) => is_linked(database, layout, keg)?.then(|| keg.version.clone()),
        None => None,
    };
    let current = current_version(object);
    let outdated = match (keg, current) {
        (Some(keg), Some(current)) => keg.version != current,
        _ => false,
    };
    object.insert("installed".into(), Value::Array(installed));
    object.insert("linked_keg".into(), json!(linked));
    object.insert("pinned".into(), json!(false));
    object.insert("outdated".into(), json!(outdated));
    Ok(value)
}

/// The version Homebrew would install: stable plus `_revision` when nonzero.
fn current_version(formula: &serde_json::Map<String, Value>) -> Option<String> {
    let stable = formula.get("versions")?.get("stable")?.as_str()?;
    match formula.get("revision").and_then(Value::as_u64) {
        Some(revision) if revision > 0 => Some(format!("{stable}_{revision}")),
        _ => Some(stable.to_string()),
    }
}

fn fallback_formula_json(keg: &InstalledKeg) -> Value {
    let (tap, short) = match keg.name.rsplit_once('/') {
        Some((tap, short)) => (Value::String(tap.to_string()), short),
        None => (
            Value::String("homebrew/core".to_string()),
            keg.name.as_str(),
        ),
    };
    let stable = keg.version.split('_').next().unwrap_or(&keg.version);
    json!({
        "name": short,
        "full_name": keg.name,
        "tap": tap,
        "aliases": [],
        "versions": { "stable": stable, "head": null, "bottle": true },
        "revision": 0,
        "dependencies": [],
        "keg_only": false,
        "deprecated": false,
        "disabled": false,
    })
}

fn installed_entry(
    database: &brew_io::Database,
    keg: &InstalledKeg,
) -> Result<Value, brew_core::Error> {
    let runtime_dependencies: Vec<Value> = database
        .list_dependencies_for_name(&keg.name)?
        .into_iter()
        .map(|dep| {
            let version = database.get_installed(&dep).map(|d| d.version);
            json!({
                "full_name": dep,
                "version": version,
                "declared_directly": true,
            })
        })
        .collect();
    Ok(json!({
        "version": keg.version,
        "used_options": [],
        "built_as_bottle": true,
        "poured_from_bottle": true,
        "time": keg.installed_at,
        "runtime_dependencies": runtime_dependencies,
        "installed_as_dependency": !keg.requested,
        "installed_on_request": keg.requested,
    }))
}

/// Linked into the prefix itself, not only into an isolated prefix.
fn is_linked(
    database: &brew_io::Database,
    layout: &Layout,
    keg: &InstalledKeg,
) -> Result<bool, brew_core::Error> {
    let isolated = layout.prefix.join("isolated");
    Ok(database
        .list_keg_files_for_name(&keg.name)?
        .iter()
        .map(|record| Path::new(&record.linked_path))
        .any(|path| path.starts_with(&layout.prefix) && !path.starts_with(&isolated)))
}

async fn cask_json(
    api: &brew_io::ApiClient,
    name: &str,
    keg: Option<&InstalledKeg>,
) -> Result<Value, brew_core::Error> {
    let token = display_name(name, true);
    let mut value = match api.get_cask(token).await {
        Ok(value) => value,
        Err(e) => match keg {
            Some(_) => json!({ "token": token, "full_token": token }),
            None => return Err(e),
        },
    };
    if let Some(object) = value.as_object_mut() {
        object.insert("installed".into(), json!(keg.map(|k| k.version.clone())));
        object.insert("installed_time".into(), json!(keg.map(|k| k.installed_at)));
        let outdated = match (keg, object.get("version").and_then(Value::as_str)) {
            (Some(keg), Some(current)) => keg.version != current,
            _ => false,
        };
        object.insert("outdated".into(), json!(outdated));
    }
    Ok(value)
}

fn print_field(label: &str, value: impl std::fmt::Display) {
    println!("{:<10}  {}", style(label).dim(), value);
}

struct InstalledKegFields {
    name: String,
    version: String,
    store_key: String,
    installed: String,
}

fn installed_keg_fields(keg: &InstalledKeg) -> InstalledKegFields {
    InstalledKegFields {
        name: keg.name.clone(),
        version: keg.version.clone(),
        store_key: crate::utils::short_store_key(&keg.store_key).to_string(),
        installed: format_timestamp(keg.installed_at),
    }
}

fn format_timestamp(timestamp: i64) -> String {
    match DateTime::from_timestamp(timestamp, 0) {
        Some(dt) => {
            let local_dt = dt.with_timezone(&Local);
            let now = Local::now();
            let duration = now.signed_duration_since(local_dt);

            if duration.num_days() > 0 {
                format!(
                    "{} ({} days ago)",
                    local_dt.format("%Y-%m-%d"),
                    duration.num_days()
                )
            } else if duration.num_hours() > 0 {
                format!(
                    "{} ({} hours ago)",
                    local_dt.format("%Y-%m-%d %H:%M"),
                    duration.num_hours()
                )
            } else {
                format!(
                    "{} ({} minutes ago)",
                    local_dt.format("%H:%M"),
                    duration.num_minutes()
                )
            }
        }
        None => "invalid timestamp".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::{current_version, fallback_formula_json, installed_keg_fields};
    use brew_io::InstalledKeg;
    use serde_json::json;

    fn keg(name: &str, version: &str) -> InstalledKeg {
        InstalledKeg {
            name: name.to_string(),
            version: version.to_string(),
            store_key: "deadbeefcafebabedeadbeefcafebabe".to_string(),
            installed_at: 1_700_000_000,
            requested: true,
            deps_recorded: true,
        }
    }

    #[test]
    fn installed_keg_fields_preserves_full_tap_name() {
        let fields = installed_keg_fields(&keg("hashicorp/tap/terraform", "1.10.0"));
        assert_eq!(fields.name, "hashicorp/tap/terraform");
        assert_eq!(fields.version, "1.10.0");
    }

    #[test]
    fn current_version_appends_revision() {
        let formula = json!({ "versions": { "stable": "14.0.0" }, "revision": 3 });
        assert_eq!(
            current_version(formula.as_object().unwrap()).as_deref(),
            Some("14.0.0_3")
        );
        let formula = json!({ "versions": { "stable": "1.7" }, "revision": 0 });
        assert_eq!(
            current_version(formula.as_object().unwrap()).as_deref(),
            Some("1.7")
        );
    }

    #[test]
    fn fallback_json_splits_tap_and_revision() {
        let value = fallback_formula_json(&keg("hashicorp/tap/terraform", "1.10.0_1"));
        assert_eq!(value["name"], "terraform");
        assert_eq!(value["full_name"], "hashicorp/tap/terraform");
        assert_eq!(value["tap"], "hashicorp/tap");
        assert_eq!(value["versions"]["stable"], "1.10.0");
    }
}
