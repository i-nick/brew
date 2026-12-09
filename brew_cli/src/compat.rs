//! Homebrew command-line compatibility: forms that scripts written for
//! Homebrew use but that clap cannot express directly.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// Homebrew's path queries are written as leading flags (`brew --prefix llvm`).
/// They become hidden subcommands so clap can parse them. `--prefix` is also
/// b's own option for choosing the prefix (`b --prefix /some/dir install x`):
/// it stays that option when its value is a path, or given as `--prefix=PATH`.
const PATH_QUERIES: &[(&str, &str)] = &[
    ("--prefix", "__prefix"),
    ("--cellar", "__cellar"),
    ("--repository", "__repository"),
    ("--repo", "__repository"),
    ("--cache", "__cache"),
    ("--caskroom", "__caskroom"),
];

pub fn rewrite_args(args: Vec<OsString>) -> Vec<OsString> {
    let Some(first) = args.get(1).and_then(|a| a.to_str()) else {
        return args;
    };
    let Some((_, sub)) = PATH_QUERIES.iter().find(|(flag, _)| *flag == first) else {
        return args;
    };
    if first == "--prefix"
        && args
            .get(2)
            .and_then(|a| a.to_str())
            .is_some_and(looks_like_path)
    {
        return args;
    }
    let mut out = Vec::with_capacity(args.len());
    out.push(args[0].clone());
    out.push(OsString::from(*sub));
    out.extend(args.into_iter().skip(2));
    out
}

/// Formula names never start like a path does.
fn looks_like_path(arg: &str) -> bool {
    arg.starts_with('/') || arg.starts_with('.') || arg.starts_with('~')
}

/// The directories Homebrew reports for an installation.
pub struct Layout {
    pub prefix: PathBuf,
    pub root: PathBuf,
}

impl Layout {
    pub fn cellar(&self) -> PathBuf {
        self.prefix.join("Cellar")
    }

    pub fn caskroom(&self) -> PathBuf {
        self.prefix.join("Caskroom")
    }

    pub fn cache(&self) -> PathBuf {
        self.root.join("cache")
    }

    /// Homebrew's repository is its git checkout. b has none; scripts use it
    /// as a directory under the prefix, so the prefix itself stands in.
    pub fn repository(&self) -> &Path {
        &self.prefix
    }

    pub fn opt(&self, name: &str) -> PathBuf {
        self.prefix.join("opt").join(formula_basename(name))
    }
}

/// Which installed packages a `--formula` / `--cask` flag selects. b records
/// casks under the name `cask:<token>`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Any,
    Formula,
    Cask,
}

impl Kind {
    pub fn from_flags(formula: bool, cask: bool) -> Self {
        match (formula, cask) {
            (true, _) => Kind::Formula,
            (_, true) => Kind::Cask,
            _ => Kind::Any,
        }
    }

    pub fn matches(self, name: &str) -> bool {
        match self {
            Kind::Any => true,
            Kind::Formula => !is_cask(name),
            Kind::Cask => is_cask(name),
        }
    }
}

pub fn is_cask(name: &str) -> bool {
    name.starts_with("cask:")
}

/// The name Homebrew prints: casks without b's `cask:` marker, and tap
/// formulas by their short name unless `full_name` is set.
pub fn display_name(name: &str, full_name: bool) -> &str {
    let name = name.strip_prefix("cask:").unwrap_or(name);
    if full_name {
        name
    } else {
        formula_basename(name)
    }
}

/// `homebrew/core/llvm` and `user/tap/foo` live under their last component.
pub fn formula_basename(name: &str) -> &str {
    name.rsplit('/').next().unwrap_or(name)
}

/// What `brew shellenv` prints, for the shell named (or found in `$SHELL`).
pub fn shellenv(layout: &Layout, shell: Option<&str>) -> String {
    let shell = shell
        .map(str::to_string)
        .or_else(|| std::env::var("SHELL").ok())
        .unwrap_or_default();
    let shell = shell.rsplit('/').next().unwrap_or("").to_string();
    let prefix = layout.prefix.display();
    let cellar = layout.cellar();
    let cellar = cellar.display();
    let repo = layout.repository().display();
    match shell.as_str() {
        "fish" => format!(
            "set --global --export HOMEBREW_PREFIX \"{prefix}\";\n\
             set --global --export HOMEBREW_CELLAR \"{cellar}\";\n\
             set --global --export HOMEBREW_REPOSITORY \"{repo}\";\n\
             fish_add_path --global --move --path \"{prefix}/bin\" \"{prefix}/sbin\";\n\
             if test -n \"$MANPATH[1]\"; set --global --export MANPATH '' $MANPATH; end;\n\
             if not contains \"{prefix}/share/info\" $INFOPATH; set --global --export INFOPATH \"{prefix}/share/info\" $INFOPATH; end;\n"
        ),
        "csh" | "tcsh" => format!(
            "setenv HOMEBREW_PREFIX {prefix};\n\
             setenv HOMEBREW_CELLAR {cellar};\n\
             setenv HOMEBREW_REPOSITORY {repo};\n\
             setenv PATH {prefix}/bin:{prefix}/sbin:$PATH;\n\
             test ${{?MANPATH}} -eq 1 && setenv MANPATH :${{MANPATH}};\n\
             setenv INFOPATH {prefix}/share/info`test ${{?INFOPATH}} -eq 1 && echo :${{INFOPATH}}`;\n"
        ),
        _ => format!(
            "export HOMEBREW_PREFIX=\"{prefix}\";\n\
             export HOMEBREW_CELLAR=\"{cellar}\";\n\
             export HOMEBREW_REPOSITORY=\"{repo}\";\n\
             export PATH=\"{prefix}/bin:{prefix}/sbin${{PATH+:$PATH}}\";\n\
             [ -z \"${{MANPATH-}}\" ] || export MANPATH=\":${{MANPATH#:}}\";\n\
             export INFOPATH=\"{prefix}/share/info:${{INFOPATH:-}}\";\n"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rewrite(args: &[&str]) -> Vec<String> {
        rewrite_args(args.iter().map(OsString::from).collect())
            .into_iter()
            .map(|a| a.into_string().unwrap())
            .collect()
    }

    #[test]
    fn prefix_query_becomes_subcommand() {
        assert_eq!(rewrite(&["brew", "--prefix"]), ["brew", "__prefix"]);
        assert_eq!(
            rewrite(&["brew", "--prefix", "llvm", "lld"]),
            ["brew", "__prefix", "llvm", "lld"]
        );
        assert_eq!(
            rewrite(&["brew", "--prefix", "--installed", "llvm"]),
            ["brew", "__prefix", "--installed", "llvm"]
        );
        assert_eq!(rewrite(&["brew", "--repo"]), ["brew", "__repository"]);
        assert_eq!(
            rewrite(&["brew", "--cellar", "jq"]),
            ["brew", "__cellar", "jq"]
        );
    }

    #[test]
    fn prefix_option_with_a_path_is_left_alone() {
        for args in [
            &["b", "--prefix", "/opt/x", "list"][..],
            &["b", "--prefix", "./x", "list"],
            &["b", "--prefix=/opt/x", "list"],
            &["b", "list", "--prefix"],
        ] {
            assert_eq!(rewrite(args), args);
        }
    }

    #[test]
    fn layout_paths() {
        let layout = Layout {
            prefix: PathBuf::from("/opt/brew"),
            root: PathBuf::from("/opt/brew"),
        };
        assert_eq!(layout.cellar(), Path::new("/opt/brew/Cellar"));
        assert_eq!(layout.opt("llvm"), Path::new("/opt/brew/opt/llvm"));
        assert_eq!(
            layout.opt("hashicorp/tap/terraform"),
            Path::new("/opt/brew/opt/terraform")
        );
    }

    #[test]
    fn shellenv_sets_homebrew_variables() {
        let layout = Layout {
            prefix: PathBuf::from("/opt/brew"),
            root: PathBuf::from("/opt/brew"),
        };
        let sh = shellenv(&layout, Some("zsh"));
        assert!(sh.contains("export HOMEBREW_PREFIX=\"/opt/brew\";"));
        assert!(sh.contains("export HOMEBREW_CELLAR=\"/opt/brew/Cellar\";"));
        assert!(sh.contains("export PATH=\"/opt/brew/bin:/opt/brew/sbin${PATH+:$PATH}\";"));
        let fish = shellenv(&layout, Some("/usr/local/bin/fish"));
        assert!(fish.contains("set --global --export HOMEBREW_PREFIX \"/opt/brew\";"));
    }
}
