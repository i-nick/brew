use clap::{Parser, Subcommand};
use std::path::PathBuf;

#[derive(Parser)]
#[command(name = "b")]
#[command(about = "brew - A fast package manager for Apple Silicon Macs")]
#[command(version)]
pub struct Cli {
    #[arg(long, env = "BREW_ROOT")]
    pub root: Option<PathBuf>,

    #[arg(long, env = "BREW_PREFIX")]
    pub prefix: Option<PathBuf>,

    #[arg(
        long,
        default_value = "20",
        value_parser = parse_concurrency
    )]
    pub concurrency: usize,

    /// Maximum number of packages to download at the same time (1-10)
    #[arg(
        long,
        short = 'j',
        global = true,
        env = "BREW_JOBS",
        default_value_t = brew_io::DEFAULT_DOWNLOAD_JOBS,
        value_parser = parse_jobs
    )]
    pub jobs: usize,

    #[arg(long = "auto-init", global = true, env = "BREW_AUTO_INIT")]
    pub auto_init: bool,

    #[arg(long, short = 'v', global = true, action = clap::ArgAction::Count)]
    pub verbose: u8,

    #[arg(long, short = 'q', global = true, conflicts_with = "verbose")]
    pub quiet: bool,

    #[command(subcommand)]
    pub command: Commands,
}

fn parse_concurrency(value: &str) -> Result<usize, String> {
    let parsed = value
        .parse::<usize>()
        .map_err(|_| format!("invalid value '{}': expected a positive integer", value))?;
    if parsed == 0 {
        return Err("concurrency must be at least 1".to_string());
    }
    Ok(parsed)
}

fn parse_jobs(value: &str) -> Result<usize, String> {
    let max = brew_io::MAX_DOWNLOAD_JOBS;
    match value.parse::<usize>() {
        Ok(jobs) if (1..=max).contains(&jobs) => Ok(jobs),
        _ => Err(format!("expected a whole number from 1 to {max}")),
    }
}

#[cfg(test)]
mod tests {
    use super::Cli;
    use clap::Parser;

    #[test]
    fn jobs_defaults_to_five() {
        let cli = Cli::try_parse_from(["b", "list"]).unwrap();
        assert_eq!(cli.jobs, brew_io::DEFAULT_DOWNLOAD_JOBS);
        assert_eq!(cli.jobs, 5);
    }

    #[test]
    fn jobs_accepted_before_or_after_subcommand() {
        let cli = Cli::try_parse_from(["b", "--jobs", "10", "upgrade"]).unwrap();
        assert_eq!(cli.jobs, 10);

        let cli = Cli::try_parse_from(["b", "upgrade", "-j", "3", "jq", "wget"]).unwrap();
        assert_eq!(cli.jobs, 3);
        let super::Commands::Upgrade { formulas, .. } = cli.command else {
            panic!("expected upgrade command");
        };
        assert_eq!(formulas, vec!["jq".to_string(), "wget".to_string()]);
    }

    #[test]
    fn jobs_rejects_values_outside_one_to_ten() {
        for bad in ["0", "11", "five"] {
            let result = Cli::try_parse_from(["b", "--jobs", bad, "upgrade"]);
            let err = result.err().map(|e| e.to_string()).unwrap_or_default();
            assert!(err.contains("from 1 to 10"), "--jobs {bad}: {err}");
        }
    }

    #[test]
    fn accepts_positive_concurrency() {
        let cli = Cli::try_parse_from(["b", "--concurrency", "4", "list"]).unwrap();
        assert_eq!(cli.concurrency, 4);
    }

    #[test]
    fn rejects_zero_concurrency() {
        let result = Cli::try_parse_from(["b", "--concurrency", "0", "list"]);
        assert!(result.is_err());
        let err = result.err().map(|e| e.to_string()).unwrap_or_default();
        assert!(err.contains("at least 1"));
    }

    #[test]
    fn accepts_verbose_levels() {
        let cli = Cli::try_parse_from(["b", "-vv", "list"]).unwrap();
        assert_eq!(cli.verbose, 2);
        assert!(!cli.quiet);
    }

    #[test]
    fn rejects_quiet_with_verbose() {
        let result = Cli::try_parse_from(["b", "-v", "-q", "list"]);
        assert!(result.is_err());
    }

    #[test]
    fn outdated_quiet_and_verbose_conflict() {
        let result = Cli::try_parse_from(["b", "outdated", "--quiet", "--verbose"]);
        assert!(result.is_err());
    }

    #[test]
    fn outdated_quiet_and_json_conflict() {
        let result = Cli::try_parse_from(["b", "outdated", "--quiet", "--json"]);
        assert!(result.is_err());
    }

    #[test]
    fn outdated_verbose_and_json_conflict() {
        let result = Cli::try_parse_from(["b", "outdated", "--verbose", "--json"]);
        assert!(result.is_err());
    }

    #[test]
    fn uninstall_accepts_remove_alias() {
        let cli = Cli::try_parse_from(["b", "remove", "jq"]).unwrap();
        assert!(matches!(cli.command, super::Commands::Uninstall { .. }));
    }

    #[test]
    fn install_accepts_i_alias() {
        let cli = Cli::try_parse_from(["b", "i", "jq"]).unwrap();
        assert!(matches!(cli.command, super::Commands::Install { .. }));
    }

    #[test]
    fn install_accepts_cask_flag_with_multiple_names() {
        let cli =
            Cli::try_parse_from(["b", "install", "--cask", "zed", "visual-studio-code"]).unwrap();
        let super::Commands::Install { formulas, cask, .. } = cli.command else {
            panic!("expected install command");
        };
        assert!(cask);
        assert_eq!(
            formulas,
            vec!["zed".to_string(), "visual-studio-code".to_string()]
        );
    }

    #[test]
    fn install_cask_conflicts_with_build_from_source() {
        let result = Cli::try_parse_from(["b", "install", "--cask", "-s", "zed"]);
        assert!(result.is_err());
    }

    #[test]
    fn uninstall_accepts_rm_alias() {
        let cli = Cli::try_parse_from(["b", "rm", "jq"]).unwrap();
        assert!(matches!(cli.command, super::Commands::Uninstall { .. }));
    }

    #[test]
    fn list_accepts_all_flag() {
        let cli = Cli::try_parse_from(["b", "list", "--all"]).unwrap();
        assert!(matches!(
            cli.command,
            super::Commands::List { all: true, .. }
        ));
    }

    #[test]
    fn cleanup_accepts_dry_run_flag() {
        let cli = Cli::try_parse_from(["b", "cleanup", "--dry-run"]).unwrap();
        assert!(matches!(
            cli.command,
            super::Commands::Cleanup { dry_run: true }
        ));
    }

    #[test]
    fn uninstall_accepts_cleanup_flag() {
        let cli = Cli::try_parse_from(["b", "uninstall", "jq", "--cleanup"]).unwrap();
        assert!(matches!(
            cli.command,
            super::Commands::Uninstall { cleanup: true, .. }
        ));
    }

    #[test]
    fn uninstall_accepts_keep_data_flag() {
        let cli = Cli::try_parse_from(["b", "uninstall", "jq", "--keep-data"]).unwrap();
        assert!(matches!(
            cli.command,
            super::Commands::Uninstall {
                keep_data: true,
                ..
            }
        ));
    }

    #[test]
    fn upgrade_accepts_no_args() {
        let cli = Cli::try_parse_from(["b", "upgrade"]).unwrap();
        assert!(matches!(cli.command, super::Commands::Upgrade { .. }));
    }

    #[test]
    fn upgrade_cask_accepts_names_like_homebrew() {
        let cli = Cli::try_parse_from(["b", "upgrade", "--cask", "zed"]).unwrap();
        let super::Commands::Upgrade {
            formulas, casks, ..
        } = cli.command
        else {
            panic!("expected upgrade command");
        };
        assert!(casks);
        assert_eq!(formulas, ["zed"]);
        assert!(Cli::try_parse_from(["b", "upgrade", "--cask", "--formula"]).is_err());
    }

    #[test]
    fn homebrew_flags_parse() {
        for args in [
            &["b", "install", "--formula", "-f", "--overwrite", "jq"][..],
            &["b", "install", "--cask", "--no-quarantine", "zed"],
            &["b", "uninstall", "--force", "--ignore-dependencies", "jq"],
            &["b", "uninstall", "--cask", "--zap", "zed"],
            &["b", "upgrade", "--formula", "--greedy"],
            &["b", "reinstall", "jq"],
            &["b", "outdated", "--formula", "--json=v2"],
            &["b", "list", "--formula", "-1", "--versions"],
            &["b", "ls", "--cask"],
            &["b", "info", "--json=v2", "--installed"],
            &["b", "info", "--json", "jq", "wget"],
            &["b", "deps", "--installed", "--tree"],
            &["b", "uses", "--installed", "--recursive", "zlib"],
            &["b", "leaves", "-r"],
            &["b", "autoremove", "--dry-run"],
            &["b", "analytics", "off"],
            &["b", "shellenv", "zsh"],
        ] {
            let result = Cli::try_parse_from(args);
            assert!(result.is_ok(), "{args:?}: {:?}", result.err());
        }
    }

    #[test]
    fn self_update_accepts_check_and_version() {
        let cli = Cli::try_parse_from(["b", "self-update", "--check"]).unwrap();
        assert!(matches!(
            cli.command,
            super::Commands::SelfUpdate {
                check: true,
                target: None
            }
        ));

        let cli = Cli::try_parse_from(["b", "self-update", "0.2.1"]).unwrap();
        let super::Commands::SelfUpdate { target, .. } = cli.command else {
            panic!("expected self-update command");
        };
        assert_eq!(target.as_deref(), Some("0.2.1"));
    }

    #[test]
    fn tap_accepts_optional_name() {
        let cli = Cli::try_parse_from(["b", "tap"]).unwrap();
        assert!(matches!(cli.command, super::Commands::Tap { name: None }));

        let cli = Cli::try_parse_from(["b", "tap", "hashicorp/tap"]).unwrap();
        let super::Commands::Tap { name } = cli.command else {
            panic!("expected tap command");
        };
        assert_eq!(name.as_deref(), Some("hashicorp/tap"));
    }

    #[test]
    fn untap_requires_name_and_accepts_force() {
        assert!(Cli::try_parse_from(["b", "untap"]).is_err());
        let cli = Cli::try_parse_from(["b", "untap", "-f", "hashicorp/tap"]).unwrap();
        assert!(matches!(
            cli.command,
            super::Commands::Untap { force: true, .. }
        ));
    }

    #[test]
    fn search_accepts_single_term() {
        let cli = Cli::try_parse_from(["b", "search", "code"]).unwrap();
        assert!(matches!(cli.command, super::Commands::Search { .. }));
    }

    #[test]
    fn search_preserves_multiple_terms() {
        let cli = Cli::try_parse_from(["b", "search", "visual", "code"]).unwrap();
        let super::Commands::Search { query } = cli.command else {
            panic!("expected search command");
        };
        assert_eq!(query, vec!["visual".to_string(), "code".to_string()]);
    }
}

#[derive(Subcommand)]
pub enum Commands {
    #[command(visible_alias = "i")]
    Install {
        #[arg(required = true, num_args = 1..)]
        formulas: Vec<String>,
        /// Treat all given names as casks
        #[arg(long, visible_alias = "casks", conflicts_with = "build_from_source")]
        cask: bool,
        #[arg(long)]
        no_link: bool,
        #[arg(long, short = 's')]
        build_from_source: bool,
        #[command(flatten)]
        homebrew: HomebrewInstallFlags,
    },
    /// Uninstall and install packages again
    Reinstall {
        #[arg(required = true, num_args = 1..)]
        formulas: Vec<String>,
        /// Treat all given names as casks
        #[arg(long, visible_alias = "casks")]
        cask: bool,
        #[command(flatten)]
        homebrew: HomebrewInstallFlags,
    },
    Bundle {
        #[command(subcommand)]
        command: Option<BundleCommands>,
    },
    Upgrade {
        #[arg(num_args = 0..)]
        formulas: Vec<String>,
        /// Only casks (all outdated casks, or the casks named); --formula
        /// limits it to formulas
        #[arg(long, visible_alias = "cask", conflicts_with = "formula")]
        casks: bool,
        #[command(flatten)]
        homebrew: HomebrewInstallFlags,
        /// Accepted for Homebrew compatibility
        #[arg(long, short = 'g', hide = true)]
        greedy: bool,
    },
    Search {
        #[arg(required = true, num_args = 1..)]
        query: Vec<String>,
    },
    #[command(visible_aliases = ["remove", "rm"])]
    Uninstall {
        #[arg(required_unless_present = "all", num_args = 1..)]
        formulas: Vec<String>,
        #[arg(long)]
        all: bool,
        #[arg(long)]
        cleanup: bool,
        #[arg(long)]
        keep_data: bool,
        /// Treat all given names as casks
        #[arg(long, visible_alias = "casks", conflicts_with = "formula")]
        cask: bool,
        /// Accepted for Homebrew compatibility (names are formulas by default)
        #[arg(long, visible_alias = "formulae", hide = true)]
        formula: bool,
        /// Accepted for Homebrew compatibility
        #[arg(long, short = 'f', hide = true)]
        force: bool,
        /// Accepted for Homebrew compatibility
        #[arg(long, hide = true)]
        zap: bool,
        /// Accepted for Homebrew compatibility
        #[arg(long, hide = true)]
        ignore_dependencies: bool,
    },
    Cleanup {
        #[arg(long, short = 'n')]
        dry_run: bool,
    },
    /// Uninstall dependencies no installed package needs (same as cleanup)
    Autoremove {
        #[arg(long, short = 'n')]
        dry_run: bool,
    },
    #[command(visible_alias = "ls")]
    List {
        /// Installed packages to list the files of; fails if any is missing
        names: Vec<String>,
        /// Include dependencies (Homebrew always does, and so does b when
        /// output is not a terminal or a Homebrew flag is given)
        #[arg(long)]
        all: bool,
        /// Only formulas
        #[arg(long, visible_alias = "formulae", conflicts_with = "cask")]
        formula: bool,
        /// Only casks
        #[arg(long, visible_alias = "casks")]
        cask: bool,
        /// One name per line
        #[arg(short = '1')]
        one_per_line: bool,
        /// Print each name with its installed version
        #[arg(long)]
        versions: bool,
        /// Print tap formulas with their tap (user/tap/name)
        #[arg(long)]
        full_name: bool,
        /// Only pinned formulas (b has none)
        #[arg(long)]
        pinned: bool,
        /// Accepted for Homebrew compatibility
        #[arg(short = 'l', hide = true)]
        long: bool,
    },
    Info {
        #[arg(num_args = 0..)]
        formulas: Vec<String>,
        /// Print JSON (v1 or v2) as Homebrew does
        #[arg(long, num_args = 0..=1, require_equals = true, default_missing_value = "v1")]
        json: Option<String>,
        /// With --json, all installed packages
        #[arg(long)]
        installed: bool,
        /// Only formulas
        #[arg(long, visible_alias = "formulae", conflicts_with = "cask")]
        formula: bool,
        /// Only casks
        #[arg(long, visible_alias = "casks")]
        cask: bool,
    },
    /// Show the dependencies of installed formulas
    Deps {
        #[arg(num_args = 0..)]
        formulas: Vec<String>,
        /// Every installed formula's dependencies
        #[arg(long)]
        installed: bool,
        /// Only direct dependencies
        #[arg(long, short = '1')]
        direct: bool,
        /// Show as a tree
        #[arg(long)]
        tree: bool,
        /// With several formulas, all their dependencies instead of the shared ones
        #[arg(long)]
        union: bool,
        /// Accepted for Homebrew compatibility (b only knows installed dependencies)
        #[arg(long, hide = true)]
        include_build: bool,
        #[arg(long, hide = true)]
        include_test: bool,
        #[arg(long, hide = true)]
        include_optional: bool,
        #[arg(long, hide = true)]
        topological: bool,
        #[arg(long, visible_alias = "formulae", hide = true)]
        formula: bool,
        #[arg(long, hide = true)]
        full_name: bool,
    },
    /// Show installed formulas that depend on the given ones
    Uses {
        #[arg(required = true, num_args = 1..)]
        formulas: Vec<String>,
        /// Only installed formulas (always the case in b)
        #[arg(long)]
        installed: bool,
        /// Also indirect dependents
        #[arg(long)]
        recursive: bool,
        #[arg(long, hide = true)]
        include_build: bool,
        #[arg(long, hide = true)]
        include_test: bool,
        #[arg(long, hide = true)]
        include_optional: bool,
        #[arg(long, visible_alias = "formulae", hide = true)]
        formula: bool,
    },
    /// Installed formulas that no other installed formula depends on
    Leaves {
        /// Only those installed on request
        #[arg(long, short = 'r', conflicts_with = "installed_as_dependency")]
        installed_on_request: bool,
        /// Only those installed as dependencies
        #[arg(long, short = 'p')]
        installed_as_dependency: bool,
    },
    /// Homebrew's analytics settings; b collects no analytics
    Analytics {
        #[arg(value_parser = ["on", "off", "state", "regenerate-uuid"])]
        action: Option<String>,
    },
    /// Print shell commands that put this prefix on PATH, like `brew shellenv`
    Shellenv {
        shell: Option<String>,
    },
    #[command(name = "__prefix", hide = true)]
    PrefixQuery {
        formulas: Vec<String>,
        #[arg(long)]
        installed: bool,
    },
    #[command(name = "__cellar", hide = true)]
    CellarQuery {
        formulas: Vec<String>,
    },
    #[command(name = "__repository", hide = true)]
    RepositoryQuery {
        taps: Vec<String>,
    },
    #[command(name = "__cache", hide = true)]
    CacheQuery {
        formulas: Vec<String>,
    },
    #[command(name = "__caskroom", hide = true)]
    CaskroomQuery {
        casks: Vec<String>,
    },
    Doctor {
        #[arg(long)]
        repair: bool,
    },
    Gc,
    Reset {
        #[arg(long, short = 'y')]
        yes: bool,
    },
    Init {
        #[arg(long)]
        no_modify_path: bool,
    },
    Completion {
        #[arg(value_enum)]
        shell: clap_complete::shells::Shell,
    },
    #[command(disable_help_flag = true)]
    Run {
        formula: String,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    Update,
    /// Update b and bx to the latest release
    SelfUpdate {
        /// Only report whether a newer release is available
        #[arg(long)]
        check: bool,
        /// Install this release (e.g. 0.2.1) instead of the latest; allows downgrades
        #[arg(value_name = "VERSION")]
        target: Option<String>,
    },
    /// Add a third-party tap (user/repo), or list tapped repositories
    Tap {
        /// Tap to add, e.g. hashicorp/tap
        #[arg(value_name = "USER/REPO")]
        name: Option<String>,
    },
    /// Remove tapped repositories
    Untap {
        #[arg(value_name = "USER/REPO", required = true, num_args = 1..)]
        names: Vec<String>,
        /// Untap even if packages installed from the tap remain
        #[arg(long, short = 'f')]
        force: bool,
    },
    Outdated {
        /// Output as JSON
        #[arg(
            long,
            conflicts_with_all = ["quiet", "verbose"],
            num_args = 0..=1,
            require_equals = true,
            default_missing_value = "v1"
        )]
        json: Option<String>,
        /// Only formulas
        #[arg(long, visible_alias = "formulae", conflicts_with = "cask")]
        formula: bool,
        /// Only casks
        #[arg(long, visible_alias = "casks")]
        cask: bool,
        /// Accepted for Homebrew compatibility
        #[arg(long, short = 'g', hide = true)]
        greedy: bool,
        /// Accepted for Homebrew compatibility
        #[arg(long, hide = true)]
        fetch_head: bool,
    },
}

/// Install flags Homebrew scripts pass that change nothing in b.
#[derive(clap::Args, Debug, Default, Clone)]
pub struct HomebrewInstallFlags {
    /// Accepted for Homebrew compatibility (names are formulas by default)
    #[arg(long, visible_alias = "formulae", hide = true)]
    pub formula: bool,
    /// Accepted for Homebrew compatibility
    #[arg(long, short = 'f', hide = true)]
    pub force: bool,
    /// Accepted for Homebrew compatibility
    #[arg(long, hide = true)]
    pub overwrite: bool,
    /// Accepted for Homebrew compatibility
    #[arg(long, hide = true)]
    pub no_quarantine: bool,
    /// Accepted for Homebrew compatibility
    #[arg(long, hide = true)]
    pub adopt: bool,
    /// Accepted for Homebrew compatibility
    #[arg(long, hide = true)]
    pub force_bottle: bool,
    /// Accepted for Homebrew compatibility
    #[arg(long, hide = true)]
    pub display_times: bool,
    /// Accepted for Homebrew compatibility
    #[arg(long, short = 'd', hide = true)]
    pub debug: bool,
}

#[derive(Subcommand)]
pub enum BundleCommands {
    Install {
        #[arg(long, short = 'f', value_name = "FILE", default_value = "Brewfile")]
        file: PathBuf,
        #[arg(long)]
        no_link: bool,
    },
    Dump {
        #[arg(long, short = 'f', value_name = "FILE", default_value = "Brewfile")]
        file: PathBuf,
        #[arg(long)]
        force: bool,
    },
}
