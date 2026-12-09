//! `deps`, `uses` and `leaves` from the direct dependencies b records for
//! every installed formula.

use std::collections::{BTreeMap, BTreeSet};

use brew_io::Database;

use crate::commands::list::find_installed;
use crate::compat::{Kind, display_name, is_cask};

/// Installed formulas and each one's direct dependencies.
struct Graph {
    deps: BTreeMap<String, Vec<String>>,
    requested: BTreeMap<String, bool>,
}

impl Graph {
    fn load(database: &Database) -> Result<Self, brew_core::Error> {
        let mut deps = BTreeMap::new();
        let mut requested = BTreeMap::new();
        for keg in database.list_installed()? {
            if is_cask(&keg.name) {
                continue;
            }
            deps.insert(
                keg.name.clone(),
                database.list_dependencies_for_name(&keg.name)?,
            );
            requested.insert(keg.name, keg.requested);
        }
        Ok(Graph { deps, requested })
    }

    fn direct(&self, name: &str) -> &[String] {
        self.deps.get(name).map_or(&[], Vec::as_slice)
    }

    fn closure(&self, name: &str) -> BTreeSet<String> {
        let mut seen = BTreeSet::new();
        let mut stack: Vec<&str> = self.direct(name).iter().map(String::as_str).collect();
        while let Some(dep) = stack.pop() {
            if seen.insert(dep.to_string()) {
                stack.extend(self.direct(dep).iter().map(String::as_str));
            }
        }
        seen
    }

    fn dependencies(&self, name: &str, direct: bool) -> BTreeSet<String> {
        if direct {
            self.direct(name).iter().cloned().collect()
        } else {
            self.closure(name)
        }
    }
}

pub struct DepsOptions {
    pub formulas: Vec<String>,
    pub installed: bool,
    pub direct: bool,
    pub tree: bool,
    pub union: bool,
    pub full_name: bool,
}

pub fn deps(database: &Database, options: DepsOptions) -> Result<(), brew_core::Error> {
    let graph = Graph::load(database)?;
    let show = |name: &str| display_name(name, options.full_name).to_string();

    if options.formulas.is_empty() {
        if !options.installed {
            return Err(brew_core::Error::InvalidArgument {
                message: "name a formula, or pass --installed".to_string(),
            });
        }
        for name in graph.deps.keys() {
            if options.tree {
                print_tree(&graph, name, &show);
                continue;
            }
            let deps: Vec<String> = graph
                .dependencies(name, options.direct)
                .iter()
                .map(|d| show(d))
                .collect();
            println!("{}: {}", show(name), deps.join(" "));
        }
        return Ok(());
    }

    let mut names = Vec::new();
    for requested in &options.formulas {
        let keg = find_installed(database, requested, Kind::Formula).ok_or_else(|| {
            brew_core::Error::InvalidArgument {
                message: format!(
                    "{requested} is not installed; b knows the dependencies of installed formulas only"
                ),
            }
        })?;
        names.push(keg.name);
    }

    if options.tree {
        for name in &names {
            print_tree(&graph, name, &show);
        }
        return Ok(());
    }

    let mut sets = names
        .iter()
        .map(|name| graph.dependencies(name, options.direct));
    let first = sets.next().unwrap_or_default();
    let combined = sets.fold(first, |acc, set| {
        if options.union {
            acc.union(&set).cloned().collect()
        } else {
            acc.intersection(&set).cloned().collect()
        }
    });
    for dep in combined {
        println!("{}", show(&dep));
    }
    Ok(())
}

fn print_tree(graph: &Graph, root: &str, show: &dyn Fn(&str) -> String) {
    println!("{}", show(root));
    let mut path = vec![root.to_string()];
    print_children(graph, root, "", show, &mut path);
    println!();
}

fn print_children(
    graph: &Graph,
    name: &str,
    indent: &str,
    show: &dyn Fn(&str) -> String,
    path: &mut Vec<String>,
) {
    let children = graph.direct(name);
    for (i, child) in children.iter().enumerate() {
        let last = i + 1 == children.len();
        let branch = if last { "└── " } else { "├── " };
        println!("{indent}{branch}{}", show(child));
        // Guard against a cycle in recorded data.
        if path.contains(child) {
            continue;
        }
        path.push(child.clone());
        let next = format!("{indent}{}", if last { "    " } else { "│   " });
        print_children(graph, child, &next, show, path);
        path.pop();
    }
}

pub fn uses(
    database: &Database,
    formulas: &[String],
    recursive: bool,
) -> Result<(), brew_core::Error> {
    let graph = Graph::load(database)?;
    let targets: Vec<String> = formulas
        .iter()
        .map(|name| {
            find_installed(database, name, Kind::Formula)
                .map_or_else(|| name.clone(), |keg| keg.name)
        })
        .collect();

    for name in graph.deps.keys() {
        let deps = graph.dependencies(name, !recursive);
        // Like Homebrew, a formula must use every one named.
        if targets.iter().all(|target| deps.contains(target)) {
            println!("{}", display_name(name, false));
        }
    }
    Ok(())
}

pub fn leaves(
    database: &Database,
    on_request: bool,
    as_dependency: bool,
) -> Result<(), brew_core::Error> {
    let graph = Graph::load(database)?;
    let needed: BTreeSet<&str> = graph.deps.values().flatten().map(String::as_str).collect();
    for (name, requested) in &graph.requested {
        if needed.contains(name.as_str())
            || (on_request && !requested)
            || (as_dependency && *requested)
        {
            continue;
        }
        println!("{}", display_name(name, false));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::Graph;
    use std::collections::BTreeMap;

    fn graph() -> Graph {
        let mut deps = BTreeMap::new();
        deps.insert(
            "app".to_string(),
            vec!["lib".to_string(), "zlib".to_string()],
        );
        deps.insert("lib".to_string(), vec!["zlib".to_string()]);
        deps.insert("zlib".to_string(), vec![]);
        let requested = deps.keys().map(|k| (k.clone(), k == "app")).collect();
        Graph { deps, requested }
    }

    #[test]
    fn closure_includes_indirect_dependencies() {
        let g = graph();
        assert_eq!(
            g.closure("app").into_iter().collect::<Vec<_>>(),
            ["lib", "zlib"]
        );
        assert_eq!(
            g.dependencies("lib", true).into_iter().collect::<Vec<_>>(),
            ["zlib"]
        );
        assert!(g.closure("zlib").is_empty());
    }
}
