use brew_core::Error;
use std::fs;
use std::path::{Path, PathBuf};
use tracing::warn;

/// Prefixes that upstream Homebrew builds its bottles with. These are the
/// strings to *find* inside downloaded bottles, not paths on this machine:
/// e.g. openssl ships with `OPENSSLDIR: "/opt/homebrew/etc/openssl@3"` baked
/// in, which is rewritten to our prefix (`/opt/brew`). Do not rename these to
/// our own prefix, or relocation silently becomes a no-op.
const UPSTREAM_BOTTLE_PREFIXES: &[&str] = &[
    "/opt/homebrew",
    "/usr/local/Homebrew",
    "/usr/local",
    "/home/linuxbrew/.linuxbrew",
];

/// Check whether a file starts with a Mach-O (or universal binary) magic
/// number, reading only the first four bytes.
fn is_macho_file(path: &Path) -> bool {
    let mut file = match fs::File::open(path) {
        Ok(f) => f,
        Err(_) => return false,
    };
    let mut magic_bytes = [0u8; 4];
    if std::io::Read::read_exact(&mut file, &mut magic_bytes).is_err() {
        return false;
    }
    let magic = u32::from_be_bytes(magic_bytes);
    matches!(
        magic,
        0xfeedface | 0xfeedfacf | 0xcafebabe | 0xcefaedfe | 0xcffaedfe
    )
}

/// Patch hardcoded Homebrew paths in text files.
fn patch_text_file_strings(path: &Path, new_prefix: &str, new_cellar: &str) -> Result<(), Error> {
    use std::os::unix::fs::PermissionsExt;

    let mut file = match fs::File::open(path) {
        Ok(f) => f,
        Err(_) => return Ok(()),
    };

    let mut buf = [0u8; 8192];
    let n = match std::io::Read::read(&mut file, &mut buf) {
        Ok(n) => n,
        Err(_) => return Ok(()),
    };

    if buf[..n].contains(&0) {
        return Ok(());
    }

    let content = match fs::read_to_string(path) {
        Ok(c) => c,
        Err(_) => return Ok(()),
    };

    if !content.contains("@@HOMEBREW_")
        && !content.contains("/opt/homebrew")
        && !content.contains("/usr/local")
        && !content.contains("/home/linuxbrew")
    {
        return Ok(());
    }

    let mut new_content = content.clone();
    let mut changed = false;

    new_content = new_content
        .replace("@@HOMEBREW_PREFIX@@", new_prefix)
        .replace("@@HOMEBREW_CELLAR@@", new_cellar)
        .replace("@@HOMEBREW_REPOSITORY@@", new_prefix)
        .replace("@@HOMEBREW_LIBRARY@@", &format!("{}/Library", new_prefix))
        .replace("@@HOMEBREW_PERL@@", "/usr/bin/perl")
        .replace("@@HOMEBREW_JAVA@@", "/usr/bin/java");

    if new_content != content {
        changed = true;
    }

    for old_prefix in UPSTREAM_BOTTLE_PREFIXES {
        if old_prefix == &new_prefix {
            continue;
        }
        let replaced = new_content.replace(old_prefix, new_prefix);
        if replaced != new_content {
            new_content = replaced;
            changed = true;
        }
    }

    if !changed {
        return Ok(());
    }

    let metadata = fs::metadata(path).map_err(Error::store("failed to read metadata"))?;
    let original_mode = metadata.permissions().mode();
    let is_readonly = original_mode & 0o200 == 0;

    if is_readonly {
        let mut perms = metadata.permissions();
        perms.set_mode(original_mode | 0o200);
        fs::set_permissions(path, perms).map_err(Error::store("failed to make writable"))?;
    }

    fs::write(path, new_content).map_err(Error::store("failed to write file"))?;

    if is_readonly {
        let mut perms = metadata.permissions();
        perms.set_mode(original_mode);
        fs::set_permissions(path, perms).map_err(Error::store("failed to restore permissions"))?;
    }

    Ok(())
}

/// The paths upstream's `@@HOMEBREW_*@@` placeholders stand for in bottles
/// built for Apple Silicon. Placeholders are shorter than these paths.
const UPSTREAM_PLACEHOLDERS: &[(&[u8], &[u8])] = &[
    (b"@@HOMEBREW_CELLAR@@", b"/opt/homebrew/Cellar"),
    (b"@@HOMEBREW_PREFIX@@", b"/opt/homebrew"),
    (b"@@HOMEBREW_REPOSITORY@@", b"/opt/homebrew"),
    (b"@@HOMEBREW_LIBRARY@@", b"/opt/homebrew/Library"),
];

fn replace_bytes(contents: &[u8], from: &[u8], to: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(contents.len());
    let mut rest = contents;
    let mut found = false;
    while let Some(at) = rest.windows(from.len()).position(|w| w == from) {
        out.extend_from_slice(&rest[..at]);
        out.extend_from_slice(to);
        rest = &rest[at + from.len()..];
        found = true;
    }
    out.extend_from_slice(rest);
    found.then_some(out)
}

/// A file that is neither Mach-O nor text (has a NUL in its first 8 KiB) but
/// holds `@@HOMEBREW_` placeholders. Upstream's text relocation sometimes
/// treats binaries such as mingw-w64's COFF `.o` and `.a` files as text, so
/// each placeholder in the bottle is shorter than the path it replaced and
/// every offset after it is off. Such files need the path put back at its
/// original length.
fn is_binary_with_placeholders(path: &Path) -> bool {
    use std::io::Read as _;
    let Ok(mut file) = fs::File::open(path) else {
        return false;
    };
    let mut head = [0u8; 8192];
    let Ok(n) = file.read(&mut head) else {
        return false;
    };
    if !head[..n].contains(&0) {
        return false;
    }
    let mut contents = head[..n].to_vec();
    if file.read_to_end(&mut contents).is_err() {
        return false;
    }
    contents.windows(11).any(|w| w == b"@@HOMEBREW_")
}

/// Patch hardcoded Homebrew paths in Mach-O binary data sections.
/// This handles paths like /opt/homebrew/opt/git/libexec/git-core that are baked into binaries.
#[cfg(test)]
fn patch_macho_binary_strings(path: &Path, new_prefix: &str) -> Result<(), Error> {
    patch_binary_strings(path, new_prefix, false)
}

/// Patch a binary file. With `restore_placeholders`, `@@HOMEBREW_*@@`
/// placeholders are first replaced by the upstream paths they stand for, which
/// restores the file's original length, and those paths are then relocated
/// in place like any other.
fn patch_binary_strings(
    path: &Path,
    new_prefix: &str,
    restore_placeholders: bool,
) -> Result<(), Error> {
    use std::io::{Read as _, Write as _};
    use std::os::unix::fs::PermissionsExt;

    let metadata = fs::metadata(path).map_err(Error::store("failed to read metadata"))?;
    let original_mode = metadata.permissions().mode();
    let is_readonly = original_mode & 0o200 == 0;

    if is_readonly {
        let mut perms = metadata.permissions();
        perms.set_mode(original_mode | 0o200);
        fs::set_permissions(path, perms).map_err(Error::store("failed to make writable"))?;
    }

    let mut file = fs::File::open(path).map_err(Error::store("failed to open file"))?;
    let mut contents = Vec::new();
    file.read_to_end(&mut contents)
        .map_err(Error::store("failed to read file"))?;
    drop(file);

    let original_contents = contents.clone();
    let mut patched = false;

    if restore_placeholders {
        for (placeholder, upstream) in UPSTREAM_PLACEHOLDERS {
            if let Some(restored) = replace_bytes(&contents, placeholder, upstream) {
                contents = restored;
                patched = true;
            }
        }
    }

    for old_prefix in UPSTREAM_BOTTLE_PREFIXES {
        if old_prefix == &new_prefix {
            continue;
        }

        let old_bytes = old_prefix.as_bytes();
        let new_bytes = new_prefix.as_bytes();

        if new_bytes.len() > old_bytes.len() {
            // Cannot expand shorter paths in-place in Mach-O binaries.
            // Skip this prefix — the install_name_tool pass handles load
            // command changes regardless of length, and many binaries
            // legitimately reference shorter prefixes like /usr/local for
            // system libraries (not Homebrew paths).
            //
            // See: https://github.com/i-nick/brew/issues/286
            let has_old_paths = contains_homebrew_owned_path(&contents, old_prefix);
            if has_old_paths {
                warn!(
                    path = %path.display(),
                    old_prefix = %old_prefix,
                    new_prefix = %new_prefix,
                    "binary contains hardcoded paths under {old_prefix} that \
                    could not be rewritten to {new_prefix} (new path is longer). \
                    this package may not work correctly
                    tracking issue: https://github.com/i-nick/brew/issues/286
                    ",
                );
            }
            continue;
        }

        let mut i = 0;
        while i + old_bytes.len() <= contents.len() {
            if contents[i..i + old_bytes.len()] == *old_bytes
                && matches!(
                    contents.get(i + old_bytes.len()).copied(),
                    None | Some(0) | Some(b'/')
                )
            {
                // Pad the shorter prefix with '/' so "/opt/homebrew/Cellar/x"
                // becomes "/opt/brew/////Cellar/x", the same path. NUL padding
                // would cut C strings down to "/opt/brew" and put NULs inside
                // Rust strings (which are not NUL-terminated); shifting the
                // rest of the string would move the neighbouring literals that
                // Rust packs right after it.
                contents[i..i + new_bytes.len()].copy_from_slice(new_bytes);
                contents[i + new_bytes.len()..i + old_bytes.len()].fill(b'/');
                patched = true;
            }
            i += 1;
        }
    }

    if patched && contents != original_contents {
        let parent = path.parent().unwrap_or_else(|| Path::new("."));
        let mut temp_file = tempfile::NamedTempFile::new_in(parent)
            .map_err(Error::store("failed to create temp file"))?;
        temp_file
            .write_all(&contents)
            .map_err(Error::store("failed to write temp file"))?;
        temp_file
            .persist(path)
            .map_err(|err| Error::StoreCorruption {
                message: format!("failed to rename temp file: {}", err.error),
            })?;

        // Restore original permissions — fs::File::create uses 0644 by default,
        // which drops the execute bit from patched binaries.
        fs::set_permissions(path, metadata.permissions())
            .map_err(Error::store("failed to restore permissions after patching"))?;

        // Only Mach-O files carry a code signature.
        let codesign = (!restore_placeholders).then(|| {
            std::process::Command::new("codesign")
                .args(["--force", "--sign", "-", &path.to_string_lossy()])
                .output()
        });
        match codesign {
            None => {}
            Some(Ok(output)) if !output.status.success() => {
                warn!(
                    path = %path.display(),
                    error = %String::from_utf8_lossy(&output.stderr),
                    "failed to re-sign patched file"
                );
            }
            Some(Err(e)) => {
                warn!(
                    path = %path.display(),
                    error = %e,
                    "failed to execute codesign for patched file"
                );
            }
            _ => {}
        }
    }

    if is_readonly {
        let mut perms = metadata.permissions();
        perms.set_mode(original_mode);
        let _ = fs::set_permissions(path, perms);
    }

    Ok(())
}

fn contains_homebrew_owned_path(contents: &[u8], old_prefix: &str) -> bool {
    let old_bytes = old_prefix.as_bytes();
    let owned_segments: &[&[u8]] = if old_prefix == "/usr/local" {
        &[b"/Cellar", b"/opt", b"/Homebrew"]
    } else {
        &[
            b"/Cellar",
            b"/opt",
            b"/Homebrew",
            b"/bin",
            b"/lib",
            b"/include",
        ]
    };

    let mut i = 0;
    while i + old_bytes.len() <= contents.len() {
        if contents[i..i + old_bytes.len()] == *old_bytes {
            let suffix = &contents[i + old_bytes.len()..];
            if owned_segments
                .iter()
                .any(|segment| suffix.starts_with(segment))
            {
                return true;
            }
        }
        i += 1;
    }

    false
}

/// `otool` prints a `<file>:` header, or `<file> (architecture <arch>):` once per
/// slice of a universal binary, before each block of output.
fn is_otool_header(line: &str) -> bool {
    !line.starts_with(char::is_whitespace) && line.ends_with(':')
}

/// Unique load command paths from `otool -L` output, across all architectures.
fn otool_load_paths(stdout: &str) -> Vec<&str> {
    let mut paths: Vec<&str> = Vec::new();
    for line in stdout.lines().filter(|line| !is_otool_header(line)) {
        if let Some(path) = line.split_whitespace().next()
            && !paths.contains(&path)
        {
            paths.push(path);
        }
    }
    paths
}

/// The install name from `otool -D` output. Every slice of a universal binary
/// reports its own copy, so the first one is used.
fn otool_install_id(stdout: &str) -> Option<&str> {
    stdout
        .lines()
        .filter(|line| !is_otool_header(line))
        .map(str::trim)
        .find(|line| !line.is_empty())
}

/// Patch @@HOMEBREW_CELLAR@@ and @@HOMEBREW_PREFIX@@ placeholders in Mach-O binaries.
/// Also fixes version mismatches where a bottle references a different version of itself.
/// Additionally patches hardcoded Homebrew paths in binary data sections and text files.
/// Uses rayon for parallel processing.
pub fn patch_homebrew_placeholders(
    keg_path: &Path,
    cellar_dir: &Path,
    pkg_name: &str,
    pkg_version: &str,
) -> Result<(), Error> {
    use rayon::prelude::*;
    use regex::Regex;
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    // Derive prefix from cellar (cellar_dir is typically prefix/Cellar)
    let prefix = cellar_dir.parent().unwrap_or(Path::new("/opt/homebrew"));

    let cellar_str = cellar_dir.to_string_lossy().to_string();
    let prefix_str = prefix.to_string_lossy().to_string();

    let version_pattern = format!(r"(/Cellar/{}/)([^/]+)(/)", regex::escape(pkg_name));
    let version_regex = Regex::new(&version_pattern).ok();

    // Walk the keg once (skip symlinks to avoid double-processing) and
    // classify files by their magic bytes.
    let all_files: Vec<PathBuf> = walkdir::WalkDir::new(keg_path)
        .follow_links(false)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_file())
        .map(|e| e.path().to_path_buf())
        .collect();

    let macho_files: Vec<PathBuf> = all_files
        .iter()
        .filter(|path| is_macho_file(path))
        .cloned()
        .collect();

    let patch_failures = AtomicUsize::new(0);
    let first_patch_error: Arc<Mutex<Option<Error>>> = Arc::new(Mutex::new(None));

    // Non-Mach-O binaries that upstream relocated as text (see
    // is_binary_with_placeholders).
    let placeholder_binaries: Vec<PathBuf> = all_files
        .par_iter()
        .filter(|path| !is_macho_file(path) && is_binary_with_placeholders(path))
        .cloned()
        .collect();

    // First pass: patch binary strings in Mach-O files and placeholder binaries
    let binaries = macho_files
        .iter()
        .map(|path| (path, false))
        .chain(placeholder_binaries.iter().map(|path| (path, true)))
        .collect::<Vec<_>>();
    binaries
        .par_iter()
        .for_each(|(path, restore_placeholders)| {
            if let Err(e) = patch_binary_strings(path, &prefix_str, *restore_placeholders) {
                patch_failures.fetch_add(1, Ordering::Relaxed);
                if let Ok(mut guard) = first_patch_error.lock()
                    && guard.is_none()
                {
                    *guard = Some(e);
                }
            }
        });

    if let Ok(mut guard) = first_patch_error.lock()
        && let Some(e) = guard.take()
    {
        return Err(e);
    }

    // Second pass: patch text files
    all_files.par_iter().for_each(|path| {
        let _ = patch_text_file_strings(path, &prefix_str, &cellar_str);
    });

    // Helper to patch a single path reference
    let patch_path = |old_path: &str| -> Option<String> {
        let mut new_path = old_path.to_string();
        let mut changed = false;

        // Replace Homebrew placeholders
        if old_path.contains("@@HOMEBREW_CELLAR@@") || old_path.contains("@@HOMEBREW_PREFIX@@") {
            new_path = new_path
                .replace("@@HOMEBREW_CELLAR@@", &cellar_str)
                .replace("@@HOMEBREW_PREFIX@@", &prefix_str);
            changed = true;
        }

        // Fix version mismatches for this package
        if let Some(re) = &version_regex
            && re.is_match(&new_path)
        {
            let replacement = format!("/Cellar/{}/{}/", pkg_name, pkg_version);
            let fixed = re.replace(&new_path, |caps: &regex::Captures| {
                let matched_version = &caps[2];
                if matched_version != pkg_version {
                    replacement.clone()
                } else {
                    caps[0].to_string()
                }
            });
            if fixed != new_path {
                new_path = fixed.to_string();
                changed = true;
            }
        }

        if changed && new_path != old_path {
            Some(new_path)
        } else {
            None
        }
    };

    // Third pass: Process Mach-O files for install_name_tool patching
    macho_files.par_iter().for_each(|path| {
        // Get file permissions and make writable if needed
        let metadata = match fs::metadata(path) {
            Ok(m) => m,
            Err(_) => return,
        };
        let original_mode = metadata.permissions().mode();
        let is_readonly = original_mode & 0o200 == 0;

        // Make writable for patching
        if is_readonly {
            let mut perms = metadata.permissions();
            perms.set_mode(original_mode | 0o200);
            if fs::set_permissions(path, perms).is_err() {
                patch_failures.fetch_add(1, Ordering::Relaxed);
                return;
            }
        }

        // Collect all load command edits so install_name_tool runs at most
        // once per file instead of once per dependency.
        let mut tool_args: Vec<String> = Vec::new();

        // Library dependencies (-L). Universal binaries repeat the list once per
        // architecture; one -change per old path rewrites every slice.
        if let Ok(output) = Command::new("otool")
            .args(["-L", &path.to_string_lossy()])
            .output()
            && output.status.success()
        {
            let stdout = String::from_utf8_lossy(&output.stdout);
            for old_path in otool_load_paths(&stdout) {
                if let Some(new_path) = patch_path(old_path) {
                    tool_args.push("-change".to_string());
                    tool_args.push(old_path.to_string());
                    tool_args.push(new_path);
                }
            }
        }

        // Install name ID (-D). install_name_tool accepts only one -id, which
        // applies to every architecture slice.
        if let Ok(output) = Command::new("otool")
            .args(["-D", &path.to_string_lossy()])
            .output()
            && output.status.success()
        {
            let stdout = String::from_utf8_lossy(&output.stdout);
            if let Some(new_id) = otool_install_id(&stdout).and_then(patch_path) {
                tool_args.push("-id".to_string());
                tool_args.push(new_id);
            }
        }

        if !tool_args.is_empty() {
            let patched = match Command::new("install_name_tool")
                .args(&tool_args)
                .arg(path)
                .output()
            {
                Ok(output) if output.status.success() => true,
                Ok(output) => {
                    warn!(
                        path = %path.display(),
                        error = %String::from_utf8_lossy(&output.stderr),
                        "install_name_tool failed to patch load commands"
                    );
                    patch_failures.fetch_add(1, Ordering::Relaxed);
                    false
                }
                Err(e) => {
                    warn!(path = %path.display(), error = %e, "failed to run install_name_tool");
                    patch_failures.fetch_add(1, Ordering::Relaxed);
                    false
                }
            };

            // Re-sign if we patched anything (patching invalidates code signature)
            if patched {
                let _ = Command::new("codesign")
                    .args(["--force", "--sign", "-", &path.to_string_lossy()])
                    .output();
            }
        }

        // Restore original permissions
        if is_readonly {
            let mut perms = metadata.permissions();
            perms.set_mode(original_mode);
            let _ = fs::set_permissions(path, perms);
        }
    });

    let failures = patch_failures.load(Ordering::Relaxed);
    if failures > 0 {
        return Err(Error::StoreCorruption {
            message: format!(
                "failed to patch {} Mach-O files in {}",
                failures,
                keg_path.display()
            ),
        });
    }

    Ok(())
}

/// Strip quarantine extended attributes and ad-hoc sign unsigned Mach-O binaries.
/// Homebrew bottles from ghcr.io are already adhoc signed, so this is mostly a no-op.
/// We use a fast heuristic: only process binaries that fail signature verification.
pub fn codesign_and_strip_xattrs(keg_path: &Path) -> Result<(), Error> {
    use rayon::prelude::*;
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;

    // First, do a quick recursive xattr strip (single command, very fast)
    let _ = Command::new("xattr")
        .args(["-rd", "com.apple.quarantine", &keg_path.to_string_lossy()])
        .stderr(std::process::Stdio::null())
        .output();
    let _ = Command::new("xattr")
        .args(["-rd", "com.apple.provenance", &keg_path.to_string_lossy()])
        .stderr(std::process::Stdio::null())
        .output();

    // Find executables in bin/ directories only (where signing matters)
    // Skip dylibs and other Mach-O files - they inherit signing from their loader
    let bin_files: Vec<PathBuf> = walkdir::WalkDir::new(keg_path)
        .follow_links(false)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| {
            let path = e.path();
            path.is_file() && path.to_string_lossy().contains("/bin/")
        })
        .map(|e| e.path().to_path_buf())
        .collect();

    // Only process files that need signing
    bin_files.par_iter().for_each(|path| {
        if !is_macho_file(path) {
            return;
        }

        // Verify signature - if valid, skip
        let verify = Command::new("codesign")
            .args(["-v", &path.to_string_lossy()])
            .stderr(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .status();

        if verify.map(|s| s.success()).unwrap_or(false) {
            return; // Already signed
        }

        // Get permissions and make writable
        let metadata = match fs::metadata(path) {
            Ok(m) => m,
            Err(_) => return,
        };
        let original_mode = metadata.permissions().mode();
        let is_readonly = original_mode & 0o200 == 0;

        if is_readonly {
            let mut perms = metadata.permissions();
            perms.set_mode(original_mode | 0o200);
            let _ = fs::set_permissions(path, perms);
        }

        // Sign the binary
        let _ = Command::new("codesign")
            .args(["--force", "--sign", "-", &path.to_string_lossy()])
            .output();

        // Restore permissions
        if is_readonly {
            let mut perms = metadata.permissions();
            perms.set_mode(original_mode);
            let _ = fs::set_permissions(path, perms);
        }
    });

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use tempfile::TempDir;

    const UNIVERSAL_OTOOL_D: &str = "\
/x/libfoo.dylib (architecture x86_64):
@@HOMEBREW_PREFIX@@/opt/foo/lib/libfoo.dylib
/x/libfoo.dylib (architecture arm64):
@@HOMEBREW_PREFIX@@/opt/foo/lib/libfoo.dylib
";

    const UNIVERSAL_OTOOL_L: &str = "\
/x/libfoo.dylib (architecture x86_64):
\t@@HOMEBREW_PREFIX@@/opt/foo/lib/libfoo.dylib (compatibility version 0.0.0, current version 0.0.0)
\t/usr/lib/libSystem.B.dylib (compatibility version 1.0.0, current version 1359.0.0)
/x/libfoo.dylib (architecture arm64):
\t@@HOMEBREW_PREFIX@@/opt/foo/lib/libfoo.dylib (compatibility version 0.0.0, current version 0.0.0)
\t/usr/lib/libSystem.B.dylib (compatibility version 1.0.0, current version 1359.0.0)
";

    #[test]
    fn otool_install_id_returns_single_id_for_universal_binary() {
        assert_eq!(
            otool_install_id(UNIVERSAL_OTOOL_D),
            Some("@@HOMEBREW_PREFIX@@/opt/foo/lib/libfoo.dylib")
        );
        assert_eq!(
            otool_install_id("/x/bin/foo:\n"),
            None,
            "executables have no install name"
        );
    }

    #[test]
    fn otool_load_paths_dedupes_across_architectures_and_skips_headers() {
        assert_eq!(
            otool_load_paths(UNIVERSAL_OTOOL_L),
            vec![
                "@@HOMEBREW_PREFIX@@/opt/foo/lib/libfoo.dylib",
                "/usr/lib/libSystem.B.dylib",
            ]
        );
    }

    #[test]
    fn test_patch_macho_preserves_execute_bit() {
        let tmp = TempDir::new().unwrap();
        let test_file = tmp.path().join("test_binary");

        let old_prefix = "/home/linuxbrew/.linuxbrew";
        let new_prefix = "/opt/brew/prefix";

        let mut contents = Vec::new();
        contents.extend_from_slice(b"\xfe\xed\xfa\xcf");
        contents.extend_from_slice(old_prefix.as_bytes());
        contents.extend_from_slice(b"/bin/hello\0");

        fs::write(&test_file, &contents).unwrap();

        // Set executable permissions (0755)
        let mut perms = fs::metadata(&test_file).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&test_file, perms).unwrap();

        patch_macho_binary_strings(&test_file, new_prefix).unwrap();

        let mode = fs::metadata(&test_file).unwrap().permissions().mode();
        assert!(
            mode & 0o111 != 0,
            "execute bit lost after patching: mode = {:#o}",
            mode
        );
    }

    #[test]
    fn test_patch_macho_binary_strings() {
        let tmp = TempDir::new().unwrap();
        let test_file = tmp.path().join("test_binary");

        let old_prefix = "/home/linuxbrew/.linuxbrew";
        let new_prefix = "/opt/brew/prefix";

        let mut contents = Vec::new();
        contents.extend_from_slice(b"\xfe\xed\xfa\xcf");
        contents.extend_from_slice(b"some random data\0");
        contents.extend_from_slice(old_prefix.as_bytes());
        contents.extend_from_slice(b"/opt/git/libexec/git-core\0");
        contents.extend_from_slice(b"more data\0");
        contents.extend_from_slice(old_prefix.as_bytes());
        contents.extend_from_slice(b"/lib/libfoo.dylib\0");
        contents.extend_from_slice(b"end\0");

        fs::write(&test_file, &contents).unwrap();

        let result = patch_macho_binary_strings(&test_file, new_prefix);
        assert!(result.is_ok());

        let patched = fs::read(&test_file).unwrap();
        let patched_str = String::from_utf8_lossy(&patched);

        assert!(patched_str.contains(new_prefix));
        assert!(!patched_str.contains(old_prefix));
    }

    #[test]
    fn patch_macho_binary_strings_keeps_path_after_shorter_prefix() {
        let tmp = TempDir::new().unwrap();
        let test_file = tmp.path().join("test_binary");

        let mut contents = Vec::new();
        contents.extend_from_slice(b"\xfe\xed\xfa\xcf");
        contents.extend_from_slice(b"/opt/homebrew/Cellar/gcc/1.0/libexec/gcc/\0");
        contents.extend_from_slice(b"--prefix=/opt/homebrew/Cellar/a --with=/opt/homebrew/opt/b\0");
        contents.extend_from_slice(b"/opt/homebrew\0end\0");
        fs::write(&test_file, &contents).unwrap();

        patch_macho_binary_strings(&test_file, "/opt/brew").unwrap();

        let mut expected = Vec::new();
        expected.extend_from_slice(b"\xfe\xed\xfa\xcf");
        expected.extend_from_slice(b"/opt/brew/////Cellar/gcc/1.0/libexec/gcc/\0");
        expected.extend_from_slice(b"--prefix=/opt/brew/////Cellar/a --with=/opt/brew/////opt/b\0");
        expected.extend_from_slice(b"/opt/brew////\0end\0");
        let patched = fs::read(&test_file).unwrap();
        assert_eq!(patched.len(), contents.len(), "file size must not change");
        assert_eq!(patched, expected);
    }

    #[test]
    fn binary_placeholders_are_restored_at_original_length() {
        let tmp = TempDir::new().unwrap();
        let obj = tmp.path().join("dllcrt2.o");

        // A COFF object that upstream relocated as text: the 20-byte cellar
        // path became a 19-byte placeholder.
        let mut contents = Vec::new();
        contents.extend_from_slice(b"\x64\x86\x18\0");
        contents.extend_from_slice(b"@@HOMEBREW_CELLAR@@/mingw-w64/1.0/src/crt.c\0");
        contents.extend_from_slice(b"@@HOMEBREW_PREFIX@@/include\0tail");
        fs::write(&obj, &contents).unwrap();
        assert!(is_binary_with_placeholders(&obj));

        patch_binary_strings(&obj, "/opt/brew", true).unwrap();

        let mut expected = Vec::new();
        expected.extend_from_slice(b"\x64\x86\x18\0");
        expected.extend_from_slice(b"/opt/brew/////Cellar/mingw-w64/1.0/src/crt.c\0");
        expected.extend_from_slice(b"/opt/brew/////include\0tail");
        assert_eq!(fs::read(&obj).unwrap(), expected);
        // Back to the original size: the cellar placeholder is 1 byte shorter
        // than its path, the prefix placeholder 6 bytes longer.
        assert_eq!(expected.len(), contents.len() + 1 - 6);
    }

    #[test]
    fn text_files_and_plain_binaries_are_not_placeholder_binaries() {
        let tmp = TempDir::new().unwrap();
        let text = tmp.path().join("foo.pc");
        fs::write(&text, b"prefix=@@HOMEBREW_PREFIX@@\n").unwrap();
        let plain = tmp.path().join("data.bin");
        fs::write(&plain, b"\0\x01binary").unwrap();
        assert!(!is_binary_with_placeholders(&text));
        assert!(!is_binary_with_placeholders(&plain));
    }

    #[test]
    fn test_patch_macho_skips_when_new_prefix_longer() {
        let tmp = TempDir::new().unwrap();
        let test_file = tmp.path().join("test_binary");

        let old_prefix = "/opt/homebrew";
        let new_prefix = "/opt/brew/prefix";

        let mut contents = Vec::new();
        contents.extend_from_slice(b"\xfe\xed\xfa\xcf");
        contents.extend_from_slice(b"some random data\0");
        contents.extend_from_slice(old_prefix.as_bytes());
        contents.extend_from_slice(b"/opt/git/libexec/git-core\0");
        contents.extend_from_slice(b"more data\0");

        let original = contents.clone();
        fs::write(&test_file, &contents).unwrap();

        // Should succeed (skip) rather than error when the new prefix is
        // longer than the old one — install_name_tool handles load command
        // changes regardless of length.
        let result = patch_macho_binary_strings(&test_file, new_prefix);
        assert!(
            result.is_ok(),
            "should skip when new prefix is longer than old prefix"
        );

        let unchanged = fs::read(&test_file).unwrap();
        assert_eq!(
            unchanged, original,
            "binary must be unchanged when prefix cannot be expanded in-place"
        );
    }

    #[test]
    fn hardcoded_path_warning_ignores_plain_usr_local_lib() {
        assert!(!contains_homebrew_owned_path(
            b"DYLD_FALLBACK_LIBRARY_PATH\0/usr/local/lib\0",
            "/usr/local"
        ));
        assert!(contains_homebrew_owned_path(
            b"/usr/local/Cellar/foo/1.0/bin/foo\0",
            "/usr/local"
        ));
        assert!(contains_homebrew_owned_path(
            b"/usr/local/opt/foo/lib/libfoo.dylib\0",
            "/usr/local"
        ));
    }

    #[test]
    fn test_version_regex_only_matches_cellar_paths() {
        use regex::Regex;

        let pkg_name = "mpdecimal";
        let pkg_version = "4.0.1";
        let pattern = format!(r"(/Cellar/{}/)([^/]+)(/)", regex::escape(pkg_name));
        let re = Regex::new(&pattern).expect("version regex should compile");

        let cellar_path = "/opt/brew/Cellar/mpdecimal/3.9.0/lib/libmpdec.4.dylib";
        assert!(re.is_match(cellar_path));

        let replacement = format!("/Cellar/{}/{}/", pkg_name, pkg_version);
        let fixed = re.replace(cellar_path, |caps: &regex::Captures| {
            let matched_version = &caps[2];
            if matched_version != pkg_version {
                replacement.clone()
            } else {
                caps[0].to_string()
            }
        });
        assert_eq!(
            fixed,
            "/opt/brew/Cellar/mpdecimal/4.0.1/lib/libmpdec.4.dylib"
        );

        let opt_path = "/opt/brew/opt/mpdecimal/lib/libmpdec.4.dylib";
        assert!(!re.is_match(opt_path));

        let cellar_same_version = "/opt/brew/Cellar/mpdecimal/4.0.1/lib/libmpdec.4.dylib";
        let unchanged = re.replace(cellar_same_version, |caps: &regex::Captures| {
            let matched_version = &caps[2];
            if matched_version != pkg_version {
                replacement.clone()
            } else {
                caps[0].to_string()
            }
        });
        assert_eq!(unchanged, cellar_same_version);
    }

    #[test]
    fn test_patch_text_file_strings() {
        let tmp = TempDir::new().unwrap();
        let test_file = tmp.path().join("test_script.sh");

        let content = r#"#!/bin/bash
export GIT_EXEC_PATH=/opt/homebrew/opt/git/libexec/git-core
export PREFIX=@@HOMEBREW_PREFIX@@
export CELLAR=@@HOMEBREW_CELLAR@@
export LIBRARY=@@HOMEBREW_LIBRARY@@
export PERL=@@HOMEBREW_PERL@@
echo "Hello from $PREFIX"
"#;

        fs::write(&test_file, content).unwrap();

        let new_prefix = "/opt/brew/prefix";
        let new_cellar = format!("{}/Cellar", new_prefix);

        let result = patch_text_file_strings(&test_file, new_prefix, &new_cellar);
        assert!(result.is_ok());

        let patched = fs::read_to_string(&test_file).unwrap();
        assert!(patched.contains(new_prefix));
        assert!(!patched.contains("/opt/homebrew"));
        assert!(!patched.contains("@@HOMEBREW_"));
        assert!(patched.contains("/opt/brew/prefix/opt/git/libexec/git-core"));
        assert!(patched.contains("/opt/brew/prefix/Cellar"));
        assert!(patched.contains("/opt/brew/prefix/Library"));
        assert!(patched.contains("/usr/bin/perl"));
    }
}
