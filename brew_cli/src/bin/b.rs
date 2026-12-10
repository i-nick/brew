use brew_cli::{
    cli::{Cli, Commands},
    commands,
    compat::{self, Kind, Layout},
    init::ensure_init,
    logging, self_update,
    ui::Ui,
    utils::{as_cask_name, get_root_path},
};
use brew_io::{Database, create_installer};
use clap::Parser;
use console::style;

#[tokio::main]
async fn main() {
    let cli = Cli::parse_from(compat::rewrite_args(std::env::args_os().collect()));
    logging::init(cli.verbose, cli.quiet);

    let update_check = spawn_update_check(&cli);

    if let Err(e) = run(cli).await {
        eprintln!("{} {}", style("error:").red().bold(), e);
        std::process::exit(1);
    }

    if let Some(check) = update_check {
        print_update_notice(check).await;
    }
}

/// Look for a newer release in the background while the command runs.
/// The network is hit at most once a day (always for `b update`).
fn spawn_update_check(cli: &Cli) -> Option<tokio::task::JoinHandle<Option<self_update::Version>>> {
    let skip_command = is_query(&cli.command)
        || matches!(
            cli.command,
            Commands::SelfUpdate { .. }
                | Commands::Completion { .. }
                | Commands::Run { .. }
                | Commands::Outdated { json: Some(_), .. }
        );
    let disabled = std::env::var_os("BREW_NO_UPDATE_CHECK").is_some_and(|v| !v.is_empty());
    let interactive = std::io::IsTerminal::is_terminal(&std::io::stderr());
    if skip_command || disabled || cli.quiet || !interactive {
        return None;
    }

    let root = get_root_path(cli.root.clone());

    let force = matches!(cli.command, Commands::Update);
    Some(tokio::spawn(async move {
        self_update::newer_release(&root, self_update::releases_url(), force).await
    }))
}

async fn print_update_notice(check: tokio::task::JoinHandle<Option<self_update::Version>>) {
    // Don't hold up a fast command for a slow network; the next run retries.
    let Ok(Ok(Some(latest))) =
        tokio::time::timeout(std::time::Duration::from_millis(500), check).await
    else {
        return;
    };
    eprintln!(
        "\n{} b {} is available (you have {}). Run {} to update.",
        style("==>").cyan().bold(),
        style(latest).green().bold(),
        self_update::CURRENT_VERSION,
        style("b self-update").bold()
    );
}

async fn run(cli: Cli) -> Result<(), brew_core::Error> {
    let mut ui = Ui::new();

    if let Commands::Completion { shell } = &cli.command {
        return commands::completion::execute(*shell);
    }

    let root = get_root_path(cli.root.clone());

    let layout = Layout {
        prefix: cli.prefix.clone().unwrap_or_else(|| root.clone()),
        root: root.clone(),
    };
    let open_db = || Database::open_read_only(&root.join("db/brew.sqlite3"));

    // Metadata queries must work on a read-only installation: do not probe writability,
    // initialize folders, open caches, migrate schemas, or create a full installer.
    match &cli.command {
        Commands::List {
            names,
            all,
            formula,
            cask,
            one_per_line,
            versions,
            full_name,
            pinned,
            long: _,
        } => {
            let options = commands::list::ListOptions {
                names: names.clone(),
                all: *all,
                kind: Kind::from_flags(*formula, *cask),
                one_per_line: *one_per_line,
                versions: *versions,
                full_name: *full_name,
                pinned: *pinned,
            };
            return commands::list::execute(&open_db()?, &layout, options);
        }
        Commands::Info {
            formulas,
            json,
            installed,
            formula,
            cask,
        } => {
            let db = open_db()?;
            let Some(version) = json else {
                return commands::info::execute(&db, formulas);
            };
            let api = brew_io::create_api_client_with_optional_cache(&root)?;
            let options = commands::info::JsonOptions {
                names: formulas,
                installed: *installed,
                kind: Kind::from_flags(*formula, *cask),
                version,
            };
            return commands::info::execute_json(&db, &api, &layout, options).await;
        }
        Commands::Deps {
            formulas,
            installed,
            direct,
            tree,
            union,
            full_name,
            ..
        } => {
            let options = commands::deps::DepsOptions {
                formulas: formulas.clone(),
                installed: *installed,
                direct: *direct,
                tree: *tree,
                union: *union,
                full_name: *full_name,
            };
            return commands::deps::deps(&open_db()?, options);
        }
        Commands::Uses {
            formulas,
            recursive,
            ..
        } => return commands::deps::uses(&open_db()?, formulas, *recursive),
        Commands::Leaves {
            installed_on_request,
            installed_as_dependency,
        } => {
            return commands::deps::leaves(
                &open_db()?,
                *installed_on_request,
                *installed_as_dependency,
            );
        }
        Commands::Analytics { action } => {
            if action.as_deref().is_none_or(|a| a == "state") {
                println!("Analytics are disabled (b collects no analytics).");
            }
            return Ok(());
        }
        Commands::Shellenv { shell } => {
            print!("{}", compat::shellenv(&layout, shell.as_deref()));
            return Ok(());
        }
        Commands::PrefixQuery {
            formulas,
            installed,
        } => {
            if formulas.is_empty() {
                println!("{}", layout.prefix.display());
                return Ok(());
            }
            let db = (*installed).then(open_db).transpose()?;
            for name in formulas {
                if let Some(db) = &db
                    && commands::list::find_installed(db, name, Kind::Formula).is_none()
                {
                    return Err(brew_core::Error::NotInstalled { name: name.clone() });
                }
                println!("{}", layout.opt(name).display());
            }
            return Ok(());
        }
        Commands::CellarQuery { formulas } => {
            if formulas.is_empty() {
                println!("{}", layout.cellar().display());
            }
            for name in formulas {
                let name = compat::formula_basename(name);
                println!("{}", layout.cellar().join(name).display());
            }
            return Ok(());
        }
        Commands::RepositoryQuery { taps } => {
            if taps.is_empty() {
                println!("{}", layout.repository().display());
            }
            // b keeps no tap checkouts; this is where Homebrew would put one.
            for tap in taps {
                let (user, repo) = tap.split_once('/').unwrap_or((tap, tap));
                let repo = repo.strip_prefix("homebrew-").unwrap_or(repo);
                let dir = layout.repository().join("Library/Taps").join(user);
                println!("{}", dir.join(format!("homebrew-{repo}")).display());
            }
            return Ok(());
        }
        Commands::CacheQuery { .. } => {
            println!("{}", layout.cache().display());
            return Ok(());
        }
        Commands::CaskroomQuery { casks } => {
            if casks.is_empty() {
                println!("{}", layout.caskroom().display());
            }
            for cask in casks {
                println!("{}", layout.caskroom().join(cask).display());
            }
            return Ok(());
        }
        _ => {}
    }

    if let Commands::Search { query } = &cli.command {
        return commands::search::execute(&root, query.clone(), &mut ui).await;
    }

    if let Commands::SelfUpdate { check, target } = &cli.command {
        return commands::self_update::execute(&root, *check, target.clone(), &mut ui).await;
    }

    if let Commands::Init { no_modify_path } = &cli.command {
        let prefix = cli.prefix.clone().unwrap_or_else(|| root.clone());
        return commands::init::execute(&root, &prefix, *no_modify_path, &mut ui);
    }

    // Mach-O binaries have fixed-size path fields so the prefix must be no
    // longer than the original Homebrew prefix (/opt/homebrew = 13 chars).
    // Using root directly (/opt/brew = 9 chars) keeps us within that limit.
    let prefix = cli.prefix.unwrap_or_else(|| root.clone());

    if requires_init(&cli.command) {
        ensure_init(&root, &prefix, cli.auto_init, &mut ui)?;
    }

    let mut installer = create_installer(&root, &prefix, cli.concurrency, cli.jobs)?;

    match cli.command {
        Commands::Init { .. } => unreachable!(),
        Commands::Completion { .. } => unreachable!(),
        Commands::Search { .. } => unreachable!(),
        Commands::SelfUpdate { .. } => unreachable!(),
        Commands::Install {
            formulas,
            cask,
            no_link,
            build_from_source,
            ..
        } => {
            let formulas = if cask {
                formulas.iter().map(|name| as_cask_name(name)).collect()
            } else {
                formulas
            };
            commands::install::execute(
                &mut installer,
                formulas,
                no_link,
                build_from_source,
                &mut ui,
            )
            .await
        }
        Commands::Bundle { command } => {
            commands::bundle::execute(&root, &mut installer, command, &mut ui).await
        }
        Commands::Reinstall { formulas, cask, .. } => {
            let formulas = if cask {
                formulas.iter().map(|name| as_cask_name(name)).collect()
            } else {
                formulas
            };
            commands::reinstall::execute(&mut installer, formulas, &mut ui).await
        }
        Commands::Upgrade {
            formulas,
            casks,
            homebrew,
            ..
        } => {
            let kind = Kind::from_flags(homebrew.formula, casks);
            // `upgrade --cask NAME...` upgrades those casks.
            let (formulas, kind) = if kind == Kind::Cask && !formulas.is_empty() {
                let casks = formulas.iter().map(|name| as_cask_name(name)).collect();
                (casks, Kind::Any)
            } else {
                (formulas, kind)
            };
            commands::upgrade::execute(&mut installer, formulas, kind, &mut ui).await
        }
        Commands::Uninstall {
            formulas,
            cask: true,
            all,
            cleanup,
            keep_data,
            ..
        } => {
            let casks = formulas.iter().map(|name| as_cask_name(name)).collect();
            commands::uninstall::execute(&mut installer, casks, all, cleanup, keep_data, &mut ui)
                .await
        }
        Commands::Autoremove { dry_run } => {
            commands::cleanup::execute(&mut installer, dry_run, &mut ui).await
        }
        Commands::Uninstall {
            formulas,
            all,
            cleanup,
            keep_data,
            ..
        } => {
            commands::uninstall::execute(&mut installer, formulas, all, cleanup, keep_data, &mut ui)
                .await
        }
        Commands::Cleanup { dry_run } => {
            commands::cleanup::execute(&mut installer, dry_run, &mut ui).await
        }
        Commands::Doctor { repair } => {
            commands::doctor::execute(&mut installer, repair, &mut ui).await
        }
        Commands::List { .. }
        | Commands::Info { .. }
        | Commands::Deps { .. }
        | Commands::Uses { .. }
        | Commands::Leaves { .. }
        | Commands::Analytics { .. }
        | Commands::Shellenv { .. }
        | Commands::PrefixQuery { .. }
        | Commands::CellarQuery { .. }
        | Commands::RepositoryQuery { .. }
        | Commands::CacheQuery { .. }
        | Commands::CaskroomQuery { .. } => {
            unreachable!("answered before the installer is created")
        }
        Commands::Gc => commands::gc::execute(&mut installer),
        Commands::Update => {
            commands::update::execute(&mut installer)?;
            commands::tap::refresh_all(&root, &installer, &mut ui).await
        }
        Commands::Tap { name } => {
            commands::tap::execute_tap(&root, &installer, name, &mut ui).await
        }
        Commands::Untap { names, force } => {
            commands::tap::execute_untap(&root, &installer, names, force, &mut ui)
        }
        Commands::Outdated {
            json,
            formula,
            cask,
            ..
        } => {
            commands::outdated::execute(
                &mut installer,
                cli.quiet,
                cli.verbose > 0,
                json.as_deref(),
                Kind::from_flags(formula, cask),
            )
            .await
        }
        Commands::Reset { yes } => commands::reset::execute(&root, &prefix, yes, &mut ui),
        Commands::Run { formula, args } => {
            commands::run::execute(&mut installer, formula, args).await
        }
    }
}

/// Commands answered from the database and paths alone, before any installer
/// exists. They work on a read-only installation.
fn is_query(command: &Commands) -> bool {
    matches!(
        command,
        Commands::List { .. }
            | Commands::Info { .. }
            | Commands::Deps { .. }
            | Commands::Uses { .. }
            | Commands::Leaves { .. }
            | Commands::Analytics { .. }
            | Commands::Shellenv { .. }
            | Commands::PrefixQuery { .. }
            | Commands::CellarQuery { .. }
            | Commands::RepositoryQuery { .. }
            | Commands::CacheQuery { .. }
            | Commands::CaskroomQuery { .. }
    )
}

fn requires_init(command: &Commands) -> bool {
    !is_query(command)
        && !matches!(
            command,
            Commands::Init { .. }
                | Commands::Completion { .. }
                | Commands::Reset { .. }
                | Commands::Search { .. }
                | Commands::SelfUpdate { .. }
        )
}

#[cfg(test)]
mod tests {
    use super::requires_init;
    use brew_cli::cli::Commands;

    #[test]
    fn search_does_not_require_init() {
        assert!(!requires_init(&Commands::Search {
            query: vec!["code".to_string()],
        }));
    }
}
