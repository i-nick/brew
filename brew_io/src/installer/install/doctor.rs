use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use brew_core::{Error, formula_token};
use futures::future::join_all;
use tracing::warn;

use crate::storage::db::{InstalledKeg, StoreRef};
use crate::storage::store::is_source_build_key;

use super::{Installer, LinkFormulaRequest};

#[derive(Debug, Default)]
pub struct DiagnosticReport {
    pub orphaned_cellar_kegs: Vec<OrphanedKeg>,
    pub missing_cellar_kegs: Vec<MissingKeg>,
    pub orphaned_store_entries: Vec<String>,
    pub stale_store_refs: Vec<StaleStoreRef>,
    pub broken_symlinks: Vec<PathBuf>,
    pub stale_keg_file_records: usize,
}

#[derive(Debug)]
pub struct OrphanedKeg {
    pub name: String,
    pub version: String,
    pub path: PathBuf,
}

#[derive(Debug)]
pub struct MissingKeg {
    pub name: String,
    pub version: String,
    pub expected_path: PathBuf,
}

#[derive(Debug)]
pub struct StaleStoreRef {
    pub store_key: String,
    pub refcount: i64,
    pub on_disk: bool,
    pub referenced_by_any_keg: bool,
}

/// An installed formula whose links differ from how it would be linked today,
/// typically because an earlier version installed it under other rules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkDrift {
    pub name: String,
    pub kind: LinkDriftKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkDriftKind {
    /// A keg-only dependency with executables in the brew bin directory, where
    /// they can shadow system tools such as `clang` or `sqlite3`.
    ExposedDependency { executables: usize },
    /// Kept in an isolated prefix although the formula is not keg-only and
    /// nothing in the shared prefix conflicts with it.
    NeedlesslyIsolated,
}

impl DiagnosticReport {
    pub fn is_healthy(&self) -> bool {
        self.orphaned_cellar_kegs.is_empty()
            && self.missing_cellar_kegs.is_empty()
            && self.orphaned_store_entries.is_empty()
            && self.stale_store_refs.is_empty()
            && self.broken_symlinks.is_empty()
            && self.stale_keg_file_records == 0
    }
}

impl Installer {
    pub fn doctor(&mut self) -> Result<DiagnosticReport, Error> {
        let mut report = DiagnosticReport::default();

        let installed = self.db.list_installed()?;
        let db_store_refs = self.db.list_store_refs()?;
        let disk_store_entries = self.store.list_entries()?;
        let cellar_kegs = self.cellar.list_kegs()?;

        let installed_by_token: HashMap<&str, &InstalledKeg> = installed
            .iter()
            .map(|k| (formula_token(&k.name), k))
            .collect();

        for keg in &cellar_kegs {
            if !installed_by_token.contains_key(keg.name.as_str()) {
                report.orphaned_cellar_kegs.push(OrphanedKeg {
                    name: keg.name.clone(),
                    version: keg.version.clone(),
                    path: keg.path.clone(),
                });
            }
        }

        for keg in &installed {
            let token = formula_token(&keg.name);
            let expected_path = self.cellar.keg_path(token, &keg.version);
            if !expected_path.exists() {
                report.missing_cellar_kegs.push(MissingKeg {
                    name: keg.name.clone(),
                    version: keg.version.clone(),
                    expected_path,
                });
            }
        }

        let store_keys_in_db: HashSet<&str> =
            db_store_refs.iter().map(|r| r.store_key.as_str()).collect();

        let disk_store_set: HashSet<&str> = disk_store_entries.iter().map(String::as_str).collect();

        let store_keys_used: HashSet<&str> =
            installed.iter().map(|k| k.store_key.as_str()).collect();
        let expected_refs = expected_store_refcounts(&installed, &disk_store_set);

        for entry in &disk_store_entries {
            if !store_keys_in_db.contains(entry.as_str())
                && !store_keys_used.contains(entry.as_str())
            {
                report.orphaned_store_entries.push(entry.clone());
            }
        }

        for store_ref in &db_store_refs {
            let key = store_ref.store_key.as_str();
            let expected = expected_refs.get(key).copied().unwrap_or(0);
            let on_disk = disk_store_set.contains(key);
            let missing_on_disk = !on_disk && (expected > 0 || !store_keys_used.contains(key));

            if store_ref.refcount != expected || missing_on_disk {
                report.stale_store_refs.push(StaleStoreRef {
                    store_key: store_ref.store_key.clone(),
                    refcount: store_ref.refcount,
                    on_disk,
                    referenced_by_any_keg: expected > 0,
                });
            }
        }

        let keg_files = self.db.list_keg_files()?;
        let installed_set: HashSet<(&str, &str)> = installed
            .iter()
            .map(|k| (k.name.as_str(), k.version.as_str()))
            .collect();

        for keg in &installed {
            let token = formula_token(&keg.name);
            let keg_path = self.cellar.keg_path(token, &keg.version);
            if keg_path.exists() {
                let linked = self.linker.collect_linked_files(&keg_path)?;
                for file in linked {
                    if !file.target_path.exists() {
                        report.broken_symlinks.push(file.link_path);
                    }
                }
            }
        }

        for record in &keg_files {
            if !installed_set.contains(&(record.name.as_str(), record.version.as_str())) {
                continue;
            }
            let link = PathBuf::from(&record.linked_path);
            if link.is_symlink() && !link.exists() && !report.broken_symlinks.contains(&link) {
                report.broken_symlinks.push(link);
            }
        }

        report.stale_keg_file_records = self.db.count_stale_keg_file_records()?;

        Ok(report)
    }

    pub fn repair(&mut self, report: &DiagnosticReport) -> Result<RepairSummary, Error> {
        let mut summary = RepairSummary::default();

        for orphan in &report.orphaned_cellar_kegs {
            self.linker.unlink_keg(&orphan.path).ok();
            self.cellar.remove_keg(&orphan.name, &orphan.version)?;
            summary.removed_orphaned_kegs += 1;
        }

        for missing in &report.missing_cellar_kegs {
            let tx = self.db.transaction()?;
            tx.delete_installed_record(&missing.name)?;
            tx.commit()?;
            summary.removed_missing_records += 1;
        }

        let needs_refcount_recompute =
            !report.stale_store_refs.is_empty() || !report.missing_cellar_kegs.is_empty();

        if needs_refcount_recompute {
            let installed = self.db.list_installed()?;
            let disk_store_entries = self.store.list_entries()?;
            let disk_store_set: HashSet<&str> =
                disk_store_entries.iter().map(String::as_str).collect();

            let corrected_refs: Vec<StoreRef> =
                expected_store_refcounts(&installed, &disk_store_set)
                    .into_iter()
                    .map(|(store_key, refcount)| StoreRef {
                        store_key: store_key.to_owned(),
                        refcount,
                    })
                    .collect();

            self.db.replace_store_refs(&corrected_refs)?;
            summary.fixed_store_refs =
                report.stale_store_refs.len() + report.missing_cellar_kegs.len();
        }

        for key in &report.orphaned_store_entries {
            self.store.remove_entry(key)?;
            summary.removed_orphaned_store_entries += 1;
        }

        for link in &report.broken_symlinks {
            let _ = std::fs::remove_file(link);
            summary.removed_broken_symlinks += 1;
        }

        if report.stale_keg_file_records > 0 {
            summary.pruned_keg_file_records = self.db.prune_stale_keg_file_records()?;
        }

        Ok(summary)
    }

    /// Finds installed formulae whose links predate the current linking rules.
    ///
    /// Whether a formula is keg-only comes from its metadata, so a formula that
    /// cannot be looked up (offline, tap removed) is left out, not reported.
    pub async fn link_drift(&self) -> Result<Vec<LinkDrift>, Error> {
        struct Candidate {
            keg: InstalledKeg,
            executables: usize,
            isolated: bool,
        }

        let bin_dir = self.prefix.join("bin");
        let isolated_root = self.prefix.join("isolated");

        let mut candidates = Vec::new();
        for keg in self.db.list_installed()? {
            if keg.name.starts_with("cask:") {
                continue;
            }

            let mut executables = 0usize;
            let mut isolated = false;
            let mut shared = false;
            for record in self.db.list_keg_files_for_name(&keg.name)? {
                let path = Path::new(&record.linked_path);
                if path.starts_with(&bin_dir) {
                    executables += 1;
                } else if path.starts_with(&isolated_root) {
                    isolated = true;
                } else if path.starts_with(&self.prefix) {
                    shared = true;
                }
            }

            // Files in the shared lib/, share/, ... mean the keg was linked as
            // a regular formula, so only its metadata changing could make it
            // drift; skip the lookup for those.
            let maybe_exposed = !keg.requested && executables > 0 && !shared;
            if maybe_exposed || isolated {
                candidates.push(Candidate {
                    keg,
                    executables,
                    isolated,
                });
            }
        }

        let lookups = join_all(
            candidates
                .iter()
                .map(|candidate| self.api_client.get_formula(&candidate.keg.name)),
        )
        .await;

        let mut drift = Vec::new();
        for (candidate, formula) in candidates.into_iter().zip(lookups) {
            let Ok(formula) = formula else {
                continue;
            };
            let Candidate {
                keg,
                executables,
                isolated,
            } = candidate;

            if formula.is_keg_only() {
                if !keg.requested && executables > 0 {
                    drift.push(LinkDrift {
                        name: keg.name,
                        kind: LinkDriftKind::ExposedDependency { executables },
                    });
                }
            } else if isolated {
                let keg_path = self.cellar.keg_path(formula_token(&keg.name), &keg.version);
                if keg_path.exists() && self.linker.check_conflicts(&keg_path).is_ok() {
                    drift.push(LinkDrift {
                        name: keg.name,
                        kind: LinkDriftKind::NeedlesslyIsolated,
                    });
                }
            }
        }

        Ok(drift)
    }

    /// Removes the links of each named formula and links it again under the
    /// current rules. Returns how many formulae were relinked.
    pub async fn relink(&mut self, names: &[String]) -> Result<usize, Error> {
        let _lock = self.lock_installs()?;

        let mut relinked = 0usize;
        for name in names {
            let Some(keg) = self.db.get_installed(name) else {
                continue;
            };
            let keg_path = self.cellar.keg_path(formula_token(&keg.name), &keg.version);
            if !keg_path.exists() {
                continue;
            }
            let formula = self.api_client.get_formula(name).await?;

            self.linker.unlink_keg(&keg_path)?;
            self.linker.unlink_isolated(name)?;
            if let Err(e) = self.linker.link_opt(&keg_path) {
                warn!(formula = %name, error = %e, "failed to create opt link");
            }
            self.link_formula_keg(
                LinkFormulaRequest {
                    install_name: name,
                    formula: &formula,
                    version: &keg.version,
                    keg_path: &keg_path,
                    link: true,
                    requested: keg.requested,
                },
                &|_| {},
            )?;
            relinked += 1;
        }

        Ok(relinked)
    }
}

/// Refcount each store key should have. Formula kegs always hold a ref; cask
/// kegs only do when they were extracted into the store (DMG and raw-binary
/// casks record their download sha256 as `store_key` but never populate it).
/// The store refs the installed kegs should hold. A bottled formula always
/// holds one. A cask holds one only if it was extracted into the store, and a
/// formula built from source never has a store entry, so neither is counted
/// unless its entry exists.
fn expected_store_refcounts<'a>(
    installed: &'a [InstalledKeg],
    disk_store_set: &HashSet<&str>,
) -> HashMap<&'a str, i64> {
    let mut map = HashMap::new();
    for keg in installed {
        let key = keg.store_key.as_str();
        let may_bypass_store = keg.name.starts_with("cask:") || is_source_build_key(key);
        if may_bypass_store && !disk_store_set.contains(key) {
            continue;
        }
        *map.entry(key).or_insert(0) += 1;
    }
    map
}

#[derive(Debug, Default)]
pub struct RepairSummary {
    pub removed_orphaned_kegs: usize,
    pub removed_missing_records: usize,
    pub fixed_store_refs: usize,
    pub removed_orphaned_store_entries: usize,
    pub removed_broken_symlinks: usize,
    pub pruned_keg_file_records: usize,
}

impl RepairSummary {
    pub fn total_fixes(&self) -> usize {
        self.removed_orphaned_kegs
            + self.removed_missing_records
            + self.fixed_store_refs
            + self.removed_orphaned_store_entries
            + self.removed_broken_symlinks
            + self.pruned_keg_file_records
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::Write;

    use flate2::Compression;
    use flate2::write::GzEncoder;
    use tempfile::TempDir;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use crate::cellar::Cellar;
    use crate::installer::install::test_support::{get_test_bottle_tag, sha256_hex};
    use crate::network::api::ApiClient;
    use crate::storage::blob::BlobCache;
    use crate::storage::db::Database;
    use crate::storage::store::{Store, source_build_key};
    use crate::{Installer, Linker};

    use super::{LinkDrift, LinkDriftKind};

    const KEG_ONLY: &str = r#""keg_only": true, "keg_only_reason": { "reason": ":provided_by_macos", "explanation": "" },"#;

    /// Serves a formula at version 1.0.0 whose bottle holds `bin/<name>` plus
    /// `files`.
    async fn mount_formula(
        server: &MockServer,
        name: &str,
        extra_fields: &str,
        dependencies: &[&str],
        files: &[&str],
    ) {
        let mut builder = tar::Builder::new(Vec::new());
        let bin = format!("bin/{name}");
        for relative in std::iter::once(bin.as_str()).chain(files.iter().copied()) {
            let contents = format!("{name} {relative}\n");
            let mut header = tar::Header::new_gnu();
            header.set_path(format!("{name}/1.0.0/{relative}")).unwrap();
            header.set_size(contents.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            builder.append(&header, contents.as_bytes()).unwrap();
        }
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&builder.into_inner().unwrap()).unwrap();
        let bottle = encoder.finish().unwrap();

        let tag = get_test_bottle_tag();
        let bottle_path = format!("/bottles/{name}-1.0.0.{tag}.bottle.tar.gz");
        let dependencies = dependencies
            .iter()
            .map(|dep| format!("\"{dep}\""))
            .collect::<Vec<_>>()
            .join(",");
        let json = format!(
            r#"{{
                "name": "{name}",
                "versions": {{ "stable": "1.0.0" }},
                "dependencies": [{dependencies}],
                {extra_fields}
                "bottle": {{ "stable": {{ "files": {{ "{tag}": {{
                    "url": "{uri}{bottle_path}",
                    "sha256": "{sha}"
                }} }} }} }}
            }}"#,
            uri = server.uri(),
            sha = sha256_hex(&bottle),
        );

        Mock::given(method("GET"))
            .and(path(format!("/formula/{name}.json")))
            .respond_with(ResponseTemplate::new(200).set_body_string(json))
            .mount(server)
            .await;
        Mock::given(method("GET"))
            .and(path(bottle_path))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(bottle))
            .mount(server)
            .await;
    }

    /// Links an installed keg the way versions before the keg-only fixes did:
    /// executables in the brew bin directory, everything else isolated.
    fn link_like_old_versions(installer: &mut Installer, name: &str) {
        let keg = installer.keg_path(name, "1.0.0");
        installer.linker.unlink_keg(&keg).unwrap();
        installer.linker.unlink_isolated(name).unwrap();
        installer.linker.link_opt(&keg).unwrap();
        let linked = installer
            .linker
            .link_keg_isolated(name, &keg, true)
            .unwrap();
        installer.record_linked_files(name, "1.0.0", &linked.linked_files);
    }

    fn make_installer(tmp: &TempDir, server: &MockServer) -> Installer {
        let root = tmp.path().join("root");
        let prefix = tmp.path().join("prefix");
        fs::create_dir_all(root.join("db")).unwrap();

        Installer::new(
            ApiClient::with_base_url(format!("{}/formula", server.uri())).unwrap(),
            BlobCache::new(&root.join("cache")).unwrap(),
            Store::new(&root).unwrap(),
            Cellar::new(&root).unwrap(),
            Linker::new(&prefix).unwrap(),
            Database::open(&root.join("db/brew.sqlite3")).unwrap(),
            prefix.clone(),
            root.join("locks"),
        )
    }

    fn record(installer: &mut Installer, name: &str, store_key: &str) {
        let tx = installer.db.transaction().unwrap();
        tx.record_install_with_requested(name, "1.0.0", store_key, true)
            .unwrap();
        tx.commit().unwrap();
    }

    #[tokio::test]
    async fn cask_installed_without_store_is_healthy_ref_wise() {
        let server = MockServer::start().await;
        let tmp = TempDir::new().unwrap();
        let mut installer = make_installer(&tmp, &server);

        let tx = installer.db.transaction().unwrap();
        tx.record_cask_install("cask:zed", "1.0.0", "zed_sha", true, false)
            .unwrap();
        tx.commit().unwrap();

        assert!(installer.db.list_store_refs().unwrap().is_empty());
        let report = installer.doctor().unwrap();
        assert!(report.stale_store_refs.is_empty());
    }

    #[tokio::test]
    async fn repair_drops_legacy_cask_store_ref_without_store_entry() {
        let server = MockServer::start().await;
        let tmp = TempDir::new().unwrap();
        let mut installer = make_installer(&tmp, &server);

        // Older installs took a store ref for every cask.
        record(&mut installer, "cask:zed", "zed_sha");

        let report = installer.doctor().unwrap();
        assert_eq!(report.stale_store_refs.len(), 1);
        assert!(!report.stale_store_refs[0].referenced_by_any_keg);

        installer.repair(&report).unwrap();

        assert!(installer.db.list_store_refs().unwrap().is_empty());
        let report = installer.doctor().unwrap();
        assert!(report.stale_store_refs.is_empty());
    }

    #[tokio::test]
    async fn formula_built_from_source_is_healthy_ref_wise() {
        let server = MockServer::start().await;
        let tmp = TempDir::new().unwrap();
        let mut installer = make_installer(&tmp, &server);

        let tx = installer.db.transaction().unwrap();
        tx.record_source_install_with_dependencies(
            "example/tap/tool",
            "1.0.0",
            &source_build_key("tool", "1.0.0"),
            true,
            &[],
        )
        .unwrap();
        tx.commit().unwrap();
        fs::create_dir_all(installer.keg_path("tool", "1.0.0")).unwrap();

        assert!(installer.db.list_store_refs().unwrap().is_empty());
        let report = installer.doctor().unwrap();
        assert!(report.is_healthy(), "{report:?}");
    }

    #[tokio::test]
    async fn repair_drops_legacy_source_build_store_ref() {
        let server = MockServer::start().await;
        let tmp = TempDir::new().unwrap();
        let mut installer = make_installer(&tmp, &server);

        // Older installs took a store ref for every source build, and repair
        // used to write the same ref straight back.
        record(
            &mut installer,
            "example/tap/tool",
            &source_build_key("tool", "1.0.0"),
        );
        fs::create_dir_all(installer.keg_path("tool", "1.0.0")).unwrap();

        let report = installer.doctor().unwrap();
        assert_eq!(report.stale_store_refs.len(), 1);
        assert!(!report.stale_store_refs[0].referenced_by_any_keg);

        installer.repair(&report).unwrap();

        assert!(installer.db.list_store_refs().unwrap().is_empty());
        assert!(installer.db.get_installed("example/tap/tool").is_some());
        let report = installer.doctor().unwrap();
        assert!(report.is_healthy(), "{report:?}");
    }

    #[tokio::test]
    async fn formula_store_ref_without_store_entry_is_stale() {
        let server = MockServer::start().await;
        let tmp = TempDir::new().unwrap();
        let mut installer = make_installer(&tmp, &server);

        record(&mut installer, "jq", "jq_sha");

        let report = installer.doctor().unwrap();
        assert_eq!(report.stale_store_refs.len(), 1);
        assert!(!report.stale_store_refs[0].on_disk);
    }

    #[tokio::test]
    async fn relink_takes_keg_only_dependency_executables_off_path() {
        let server = MockServer::start().await;
        let tmp = TempDir::new().unwrap();
        let prefix = tmp.path().join("prefix");
        let mut installer = make_installer(&tmp, &server);

        mount_formula(&server, "sqlite", KEG_ONLY, &[], &["lib/libsqlite3.a"]).await;
        mount_formula(&server, "python", "", &["sqlite"], &[]).await;
        installer
            .install(&["python".to_string()], true)
            .await
            .unwrap();
        assert!(installer.link_drift().await.unwrap().is_empty());

        link_like_old_versions(&mut installer, "sqlite");
        assert!(prefix.join("bin/sqlite").exists());

        assert_eq!(
            installer.link_drift().await.unwrap(),
            vec![LinkDrift {
                name: "sqlite".to_string(),
                kind: LinkDriftKind::ExposedDependency { executables: 1 },
            }]
        );

        assert_eq!(installer.relink(&["sqlite".to_string()]).await.unwrap(), 1);

        assert!(!prefix.join("bin/sqlite").exists());
        assert!(prefix.join("bin/python").exists());
        assert!(prefix.join("isolated/sqlite/bin/sqlite").exists());
        assert!(prefix.join("isolated/sqlite/lib/libsqlite3.a").exists());
        assert!(prefix.join("opt/sqlite/lib/libsqlite3.a").exists());
        assert!(installer.link_drift().await.unwrap().is_empty());
        assert!(installer.doctor().unwrap().broken_symlinks.is_empty());
    }

    #[tokio::test]
    async fn keg_only_formula_installed_by_name_is_not_drift() {
        let server = MockServer::start().await;
        let tmp = TempDir::new().unwrap();
        let prefix = tmp.path().join("prefix");
        let mut installer = make_installer(&tmp, &server);

        mount_formula(&server, "sqlite", KEG_ONLY, &[], &["lib/libsqlite3.a"]).await;
        installer
            .install(&["sqlite".to_string()], true)
            .await
            .unwrap();

        assert!(prefix.join("bin/sqlite").exists());
        assert!(installer.link_drift().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn relink_moves_wrongly_isolated_formula_into_shared_prefix() {
        let server = MockServer::start().await;
        let tmp = TempDir::new().unwrap();
        let prefix = tmp.path().join("prefix");
        let mut installer = make_installer(&tmp, &server);

        mount_formula(&server, "openssl@4", "", &[], &["lib/pkgconfig/openssl.pc"]).await;
        installer
            .install(&["openssl@4".to_string()], true)
            .await
            .unwrap();
        assert!(prefix.join("lib/pkgconfig/openssl.pc").exists());
        assert!(installer.link_drift().await.unwrap().is_empty());

        // Earlier versions treated every `@` name as keg-only.
        link_like_old_versions(&mut installer, "openssl@4");
        assert!(!prefix.join("lib/pkgconfig/openssl.pc").exists());
        assert!(
            prefix
                .join("isolated/openssl@4/lib/pkgconfig/openssl.pc")
                .exists()
        );

        assert_eq!(
            installer.link_drift().await.unwrap(),
            vec![LinkDrift {
                name: "openssl@4".to_string(),
                kind: LinkDriftKind::NeedlesslyIsolated,
            }]
        );

        assert_eq!(
            installer.relink(&["openssl@4".to_string()]).await.unwrap(),
            1
        );

        assert!(prefix.join("lib/pkgconfig/openssl.pc").exists());
        assert!(prefix.join("bin/openssl@4").exists());
        assert!(prefix.join("opt/openssl@4").exists());
        assert!(!prefix.join("isolated/openssl@4").exists());
        assert!(installer.link_drift().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn formula_isolated_by_a_real_conflict_is_not_drift() {
        let server = MockServer::start().await;
        let tmp = TempDir::new().unwrap();
        let prefix = tmp.path().join("prefix");
        let mut installer = make_installer(&tmp, &server);

        mount_formula(&server, "alpha", "", &[], &["share/common/data"]).await;
        mount_formula(&server, "beta", "", &[], &["share/common/data"]).await;
        installer
            .install(&["alpha".to_string()], true)
            .await
            .unwrap();
        installer
            .install(&["beta".to_string()], true)
            .await
            .unwrap();

        assert!(prefix.join("isolated/beta/share/common/data").exists());
        assert!(installer.link_drift().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn link_drift_skips_formulae_without_metadata() {
        let server = MockServer::start().await;
        let tmp = TempDir::new().unwrap();
        let mut installer = make_installer(&tmp, &server);

        mount_formula(&server, "sqlite", KEG_ONLY, &[], &["lib/libsqlite3.a"]).await;
        mount_formula(&server, "python", "", &["sqlite"], &[]).await;
        installer
            .install(&["python".to_string()], true)
            .await
            .unwrap();
        link_like_old_versions(&mut installer, "sqlite");

        // The API no longer answers, as when offline.
        server.reset().await;
        assert!(installer.link_drift().await.unwrap().is_empty());
    }
}
