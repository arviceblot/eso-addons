//! One filesystem walk feeds every addon source.
//!
//! The AddOns directory is walked once; manifests are parsed once and the
//! resulting snapshot is consumed by the ESOUI, local and Git stages. Git
//! repositories are detected during the same walk and their upstream state is
//! checked in a single blocking pass.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use eso_addon_manifest::AddonManifest;
use sea_orm::sea_query::{Expr, OnConflict};
use sea_orm::{
    ActiveModelTrait, ActiveValue, ColumnTrait, ConnectionTrait, DbBackend, EntityTrait,
    FromQueryResult, IntoActiveModel, QueryFilter, QuerySelect, Set, Statement,
};
use snafu::ResultExt;
use tracing::log::info;
use version_compare::Version;
use walkdir::WalkDir;

use entity::addon as DbAddon;
use entity::addon_dependency as AddonDep;
use entity::addon_dir as AddonDir;
use entity::category as Category;
use entity::git_addon as GitAddon;
use entity::git_repo as GitRepo;
use entity::installed_addon as InstalledAddon;
use entity::installed_git_addon as InstalledGitAddon;
use entity::installed_local_addon as InstalledLocalAddon;
use entity::local_addon as LocalAddon;

use super::fs_util::{fs_has_addon_manifest, parse_manifest_file};
use super::git;
use super::result::{AddonScanResult, AddonShowDetails, GitAddonResult, LocalAddonResult};
use super::{AddonService, check_db_result, resolve_dirs_to_addons};
use crate::error::{self, Result};

/// Depth (from the AddOns root) that the ESOUI stage considers when looking
/// for nested sub-addon manifests. Mirrors the previous walker limit.
const MAX_ESOUI_MANIFEST_DEPTH: usize = 4;

// ---------------------------------------------------------------------------
// Snapshot
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct ManifestFile {
    file_name: String,
    /// Depth of the manifest file relative to the AddOns root.
    depth: usize,
    manifest: AddonManifest,
}

#[derive(Debug, Default)]
struct ScanSnapshot {
    addon_dir: PathBuf,
    /// Direct children of the AddOns directory.
    top_level_dirs: Vec<PathBuf>,
    /// Roots of Git repositories found outside addon trees.
    git_repos: Vec<PathBuf>,
    /// Parsed manifests grouped by the directory that contains them.
    manifests: HashMap<PathBuf, Vec<ManifestFile>>,
}

impl ScanSnapshot {
    /// Manifest for `dir`, preferring `.addon` over `.txt` and an exact
    /// name match over a lowercased one (same precedence ESO uses).
    fn best_manifest(&self, dir: &Path) -> Option<&AddonManifest> {
        let dir_name = dir.file_name()?.to_str()?;
        self.manifests
            .get(dir)?
            .iter()
            .filter_map(|file| {
                manifest_rank(&file.file_name, dir_name).map(|rank| (rank, &file.manifest))
            })
            .min_by_key(|(rank, _)| *rank)
            .map(|(_, manifest)| manifest)
    }
}

/// Ordering key for manifest precedence: `.addon` before `.txt`, exact name
/// before case-insensitive match.
fn manifest_rank(file_name: &str, dir_name: &str) -> Option<(u8, u8)> {
    let (stem, ext) = file_name.rsplit_once('.')?;
    let ext_rank = match ext.to_ascii_lowercase().as_str() {
        "addon" => 0,
        "txt" => 1,
        _ => return None,
    };
    let name_rank = if stem == dir_name {
        0
    } else if stem.eq_ignore_ascii_case(dir_name) {
        1
    } else {
        return None;
    };
    Some((ext_rank, name_rank))
}

/// True when `path` is a manifest-shaped file (`<dir>/<dir>.txt` or `.addon`,
/// case-insensitive).
fn manifest_file_name(path: &Path) -> Option<&str> {
    let file_name = path.file_name()?.to_str()?;
    let stem = path.file_stem()?.to_str()?;
    let ext = path.extension()?.to_str()?;
    let parent = path.parent()?.file_name()?.to_str()?;
    if !parent.eq_ignore_ascii_case(stem) {
        return None;
    }
    if !ext.eq_ignore_ascii_case("txt") && !ext.eq_ignore_ascii_case("addon") {
        return None;
    }
    Some(file_name)
}

fn has_ancestor(path: &Path, roots: &HashSet<PathBuf>) -> bool {
    path.ancestors()
        .skip(1)
        .any(|ancestor| roots.contains(ancestor))
}

/// Walk the AddOns tree once, collecting top-level directories, Git repo roots
/// and parsed manifests. Blocking; call from `spawn_blocking`.
fn build_snapshot(service: &AddonService, addon_dir: &Path) -> ScanSnapshot {
    let mut snapshot = ScanSnapshot {
        addon_dir: addon_dir.to_path_buf(),
        ..Default::default()
    };
    let mut addon_roots: HashSet<PathBuf> = HashSet::new();
    let mut repo_roots: HashSet<PathBuf> = HashSet::new();
    let mut jj_roots: HashSet<PathBuf> = HashSet::new();

    let mut walker = WalkDir::new(addon_dir).min_depth(1).into_iter();
    while let Some(entry) = walker.next() {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                service.record_error(
                    format!("Scanning {}", error.path().unwrap_or(addon_dir).display()),
                    error,
                );
                continue;
            }
        };
        let path = entry.path();

        if entry.file_type().is_dir() {
            if entry.depth() == 1 {
                snapshot.top_level_dirs.push(path.to_path_buf());
            }
            match path.file_name().and_then(|name| name.to_str()) {
                // VCS metadata is never an addon and is expensive to walk.
                Some(".git") | Some(".jj") => {
                    walker.skip_current_dir();
                    continue;
                }
                _ => {}
            }

            let under_addon = has_ancestor(path, &addon_roots);
            let under_repo = has_ancestor(path, &repo_roots);
            let under_jj = has_ancestor(path, &jj_roots);

            if !under_addon && !under_repo && !under_jj && path.join(".git").exists() {
                snapshot.git_repos.push(path.to_path_buf());
                repo_roots.insert(path.to_path_buf());
            }
            if path.join(".jj").exists() {
                jj_roots.insert(path.to_path_buf());
            }
            // Only look for addon manifests at potential addon roots; this is
            // the expensive part of the walk.
            if !under_addon && !under_repo && !under_jj {
                match fs_has_addon_manifest(path) {
                    Ok(true) => {
                        addon_roots.insert(path.to_path_buf());
                    }
                    Ok(false) => {}
                    Err(error) => service.record_error(
                        format!("Scanning addon directory {}", path.display()),
                        error,
                    ),
                }
            }
            continue;
        }

        let Some(file_name) = manifest_file_name(path) else {
            continue;
        };
        let Some(parent) = path.parent() else {
            continue;
        };
        if let Some(manifest) = parse_manifest_file(path) {
            snapshot
                .manifests
                .entry(parent.to_path_buf())
                .or_default()
                .push(ManifestFile {
                    file_name: file_name.to_string(),
                    depth: entry.depth(),
                    manifest,
                });
        }
    }

    snapshot.top_level_dirs.sort();
    snapshot.git_repos.sort();
    snapshot
}

// ---------------------------------------------------------------------------
// Git remote state
// ---------------------------------------------------------------------------

struct RepoRemote {
    url: String,
    status: git::RemoteStatus,
}

fn collect_remote_status(
    service: &AddonService,
    repos: &[PathBuf],
) -> HashMap<PathBuf, RepoRemote> {
    let mut remotes = HashMap::new();
    for path in repos {
        let url = git::get_remote_url(path).unwrap_or_else(|_| {
            path.file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_default()
        });
        let status = match git::remote_status(path) {
            Ok(status) => status,
            Err(error) => {
                service.record_error(format!("Checking Git repository {}", path.display()), error);
                git::RemoteStatus::default()
            }
        };
        remotes.insert(path.clone(), RepoRemote { url, status });
    }
    remotes
}

// ---------------------------------------------------------------------------
// Orchestration
// ---------------------------------------------------------------------------

impl AddonService {
    /// Scan every addon source for the active folder with a single walk.
    pub async fn scan_addons(&self) -> Result<AddonScanResult> {
        let service = self.clone();
        {
            let addon_dir = service.get_active_addon_dir().await?;
            let folder_id = service.active_folder_id_required().await?;

            let walk_service = service.clone();
            let walk_dir = addon_dir.clone();
            let snapshot =
                match tokio::task::spawn_blocking(move || build_snapshot(&walk_service, &walk_dir))
                    .await
                {
                    Ok(snapshot) => snapshot,
                    Err(error) => {
                        service.record_error("Scanning addon folders", error);
                        ScanSnapshot {
                            addon_dir: addon_dir.clone(),
                            ..Default::default()
                        }
                    }
                };

            let remote_service = service.clone();
            let repo_paths = snapshot.git_repos.clone();
            let remotes = match tokio::task::spawn_blocking(move || {
                collect_remote_status(&remote_service, &repo_paths)
            })
            .await
            {
                Ok(remotes) => remotes,
                Err(error) => {
                    service.record_error("Checking Git repositories", error);
                    HashMap::new()
                }
            };

            let esoui = match apply_esoui(&service, folder_id, &snapshot).await {
                Ok(addons) => addons,
                Err(error) => {
                    service.record_error("Loading installed addons", error);
                    Vec::new()
                }
            };
            let local = match apply_local(&service, folder_id, &snapshot).await {
                Ok(addons) => addons,
                Err(error) => {
                    service.record_error("Scanning local addons", error);
                    Vec::new()
                }
            };
            let git = match apply_git(&service, folder_id, &snapshot, &remotes).await {
                Ok(addons) => addons,
                Err(error) => {
                    service.record_error("Scanning Git addons", error);
                    Vec::new()
                }
            };

            Ok(AddonScanResult { esoui, local, git })
        }
    }
}

// ---------------------------------------------------------------------------
// ESOUI stage
// ---------------------------------------------------------------------------

/// Update the detected version for a directory, keeping the highest one.
fn update_version(versions: &mut HashMap<String, String>, dir_name: &str, new_version: &str) {
    let Some(version) = versions.get(dir_name) else {
        return;
    };
    let should_update = if version == "0" {
        !new_version.trim().is_empty() && new_version != "0"
    } else {
        match (Version::from(version), Version::from(new_version)) {
            (Some(current), Some(candidate)) => current < candidate,
            (None, Some(_)) => true,
            _ => false,
        }
    };
    if should_update {
        versions.insert(dir_name.to_string(), new_version.to_string());
    }
}

/// Detect untracked ESOUI addons, register nested sub-addon directories and
/// dependency rows, then return the installed set for the folder.
async fn apply_esoui(
    service: &AddonService,
    folder_id: i64,
    snapshot: &ScanSnapshot,
) -> Result<Vec<AddonShowDetails>> {
    let addon_dir = &snapshot.addon_dir;

    let mut addon_versions: HashMap<String, String> = snapshot
        .top_level_dirs
        .iter()
        .filter_map(|dir| {
            dir.file_name()
                .and_then(|name| name.to_str())
                .map(|name| (name.to_string(), "0".to_string()))
        })
        .collect();
    let mut manifest_deps: HashMap<String, Vec<String>> = HashMap::new();
    let mut nested_dirs: HashMap<String, Vec<String>> = HashMap::new();

    for (dir, files) in &snapshot.manifests {
        let Ok(relative) = dir.strip_prefix(addon_dir) else {
            continue;
        };
        let Some(top_level) = relative
            .components()
            .next()
            .and_then(|component| component.as_os_str().to_str())
        else {
            continue;
        };
        let Some(dir_name) = dir.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        for file in files {
            if file.depth > MAX_ESOUI_MANIFEST_DEPTH {
                continue;
            }
            if dir_name != top_level {
                // nested sub-addon, e.g. CombatMetrics/CombatMetricsFightData/
                nested_dirs
                    .entry(top_level.to_string())
                    .or_default()
                    .push(dir_name.to_string());
                continue;
            }
            if let Some(new_version) = file.manifest.version.as_deref() {
                update_version(&mut addon_versions, dir_name, new_version);
            }
            if !file.manifest.depends_on.is_empty() {
                manifest_deps.insert(
                    dir_name.to_string(),
                    file.manifest
                        .depends_on
                        .iter()
                        .map(|dep| dep.title.clone())
                        .collect(),
                );
            }
        }
    }

    // Check the database for untracked addons.
    let keys: Vec<String> = addon_versions.keys().cloned().collect();
    let placeholders = vec!["?"; keys.len()].join(", ");
    let sql = format!(
        r#"SELECT
	a.id,
	a.name,
	d.dir,
	a.download_monthly
from addon a
inner join addon_dir d on a.id = d.addon_id
inner join (
SELECT
	d.dir,
	max(cast(a.download_monthly as int)) download_monthly
from addon_dir d
inner join addon a on d.addon_id = a.id
where d.dir in ({})
GROUP by d.dir) m on d.dir = m.dir and a.download_monthly = m.download_monthly
left outer join installed_addon i on a.id = i.addon_id and i.addon_folder_id = ?
where i.addon_id is null
    and d.dir not in (
        select d.dir
        from addon_dir d
        inner join installed_addon i on d.addon_id = i.addon_id
        where i.addon_folder_id = ?
    )"#,
        placeholders
    );

    let mut query_values: Vec<sea_orm::Value> = keys.iter().map(|key| key.into()).collect();
    query_values.push(folder_id.into());
    query_values.push(folder_id.into());
    let db_results = service
        .db
        .query_all_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            &sql,
            query_values,
        ))
        .await
        .context(error::DbGetSnafu)?;

    let now = format!("{}", chrono::Utc::now().format("%Y-%m-%d %H:%M:%S UTC"));
    let mut detected_versions: HashMap<i64, String> = HashMap::with_capacity(db_results.len());

    for row in db_results.iter() {
        let addon_id: i64 = row.try_get_by(0).context(error::DbGetSnafu)?;
        let dir: String = row.try_get_by(2).context(error::DbGetSnafu)?;

        let candidate_version = addon_versions
            .get(&dir)
            .cloned()
            .unwrap_or_else(|| "0".to_string());

        let selected_version = detected_versions
            .entry(addon_id)
            .or_insert_with(|| "0".to_string());

        if candidate_version.trim().is_empty() || candidate_version == "0" {
            continue;
        }

        let should_update = if selected_version == "0" {
            true
        } else {
            match (
                Version::from(&*selected_version),
                Version::from(&candidate_version),
            ) {
                (Some(current), Some(candidate)) => current < candidate,
                (None, Some(_)) => true,
                _ => false,
            }
        };

        if should_update {
            *selected_version = candidate_version;
        }
    }

    let inserts: Vec<InstalledAddon::ActiveModel> = detected_versions
        .into_iter()
        .map(|(addon_id, version)| InstalledAddon::ActiveModel {
            addon_id: ActiveValue::Set(addon_id),
            version: ActiveValue::Set(version),
            date: ActiveValue::Set(now.to_string()),
            addon_folder_id: ActiveValue::Set(folder_id),
        })
        .collect();

    if !inserts.is_empty() {
        info!("Adding {} untracked addons", inserts.len());
        InstalledAddon::Entity::insert_many(inserts)
            .exec(&service.db)
            .await
            .context(error::DbPutSnafu)?;
    }

    // Register nested sub-addon dirs under the parent's addon_id.
    if !nested_dirs.is_empty() {
        let parent_dirs: Vec<String> = nested_dirs.keys().cloned().collect();
        let parent_to_addon = resolve_dirs_to_addons(&service.db, &parent_dirs, folder_id).await?;

        let mut dir_inserts: Vec<AddonDir::ActiveModel> =
            Vec::with_capacity(nested_dirs.values().map(|dirs| dirs.len()).sum());
        for (parent, subs) in nested_dirs {
            let Some(&addon_id) = parent_to_addon.get(&parent) else {
                continue;
            };
            for sub in subs {
                dir_inserts.push(AddonDir::ActiveModel {
                    addon_id: ActiveValue::Set(addon_id),
                    dir: ActiveValue::Set(sub),
                });
            }
        }
        if !dir_inserts.is_empty() {
            let result = AddonDir::Entity::insert_many(dir_inserts)
                .on_conflict(
                    OnConflict::columns([AddonDir::Column::AddonId, AddonDir::Column::Dir])
                        .do_nothing()
                        .to_owned(),
                )
                .exec(&service.db)
                .await;
            check_db_result(result)?;
        }
    }

    // Refresh dependency rows from manifests.
    if !manifest_deps.is_empty() {
        let manifest_dirs: Vec<String> = manifest_deps.keys().cloned().collect();
        let addon_for_dir = resolve_dirs_to_addons(&service.db, &manifest_dirs, folder_id).await?;

        let affected: Vec<i64> = addon_for_dir.values().copied().collect();
        if !affected.is_empty() {
            AddonDep::Entity::delete_many()
                .filter(AddonDep::Column::AddonId.is_in(affected))
                .exec(&service.db)
                .await
                .context(error::DbDeleteSnafu)?;
        }

        let mut dep_inserts: Vec<AddonDep::ActiveModel> =
            Vec::with_capacity(manifest_deps.values().map(|deps| deps.len()).sum());
        for (dir, deps) in manifest_deps {
            let Some(&addon_id) = addon_for_dir.get(&dir) else {
                continue;
            };
            for dep_title in deps {
                dep_inserts.push(AddonDep::ActiveModel {
                    addon_id: ActiveValue::Set(addon_id),
                    dependency_dir: ActiveValue::Set(dep_title),
                });
            }
        }
        if !dep_inserts.is_empty() {
            let result = AddonDep::Entity::insert_many(dep_inserts)
                .on_conflict(
                    OnConflict::columns([
                        AddonDep::Column::AddonId,
                        AddonDep::Column::DependencyDir,
                    ])
                    .do_nothing()
                    .to_owned(),
                )
                .exec(&service.db)
                .await;
            check_db_result(result)?;
        }
    }

    info!("Getting installed addons");
    let results = DbAddon::Entity::find()
        .column_as(DbAddon::Column::Version, "version")
        .column_as(InstalledAddon::Column::Version, "installed_version")
        .column_as(InstalledAddon::Column::AddonId.is_not_null(), "installed")
        .column_as(Category::Column::Title, "category")
        .column_as(Expr::value("NULL"), "description")
        .column_as(Expr::value("NULL"), "change_log")
        .column_as(Expr::value("NULL"), "game_compat_version")
        .column_as(Expr::value("NULL"), "game_compat_name")
        .column_as(Category::Column::Icon, "category_icon")
        .inner_join(Category::Entity)
        .inner_join(InstalledAddon::Entity)
        .filter(InstalledAddon::Column::AddonFolderId.eq(folder_id))
        .into_model::<AddonShowDetails>()
        .all(&service.db)
        .await
        .context(error::DbGetSnafu)?;
    info!("Done getting addons!");
    Ok(results)
}

// ---------------------------------------------------------------------------
// Local stage
// ---------------------------------------------------------------------------

/// Scan top-level directories that are neither Git repositories nor managed
/// by ESOUI, and upsert their manifest metadata.
async fn apply_local(
    service: &AddonService,
    folder_id: i64,
    snapshot: &ScanSnapshot,
) -> Result<Vec<LocalAddonResult>> {
    info!("Scanning for local addons");

    let existing: Vec<LocalAddon::Model> = LocalAddon::Entity::find()
        .filter(LocalAddon::Column::AddonFolderId.eq(folder_id))
        .all(&service.db)
        .await
        .context(error::DbGetSnafu)?;
    let mut existing_map: HashMap<String, LocalAddon::Model> = existing
        .into_iter()
        .map(|addon| (addon.directory.clone(), addon))
        .collect();

    // directory -> ESOUI addon_id, for promotion suggestions.
    #[derive(FromQueryResult)]
    struct AddonDirRow {
        dir: String,
        addon_id: i64,
    }
    let addon_dir_rows: Vec<AddonDirRow> = AddonDirRow::find_by_statement(Statement::from_string(
        DbBackend::Sqlite,
        "SELECT dir, addon_id FROM addon_dir",
    ))
    .all(&service.db)
    .await
    .context(error::DbGetSnafu)?;
    let esoui_match: HashMap<String, i64> = addon_dir_rows
        .into_iter()
        .map(|row| (row.dir, row.addon_id))
        .collect();

    // Directories managed by ESOUI for this folder must not appear as local.
    #[derive(FromQueryResult)]
    struct InstalledAddonDir {
        dir: String,
    }
    let installed_dirs: Vec<InstalledAddonDir> =
        InstalledAddonDir::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "SELECT d.dir FROM addon_dir d \
             INNER JOIN installed_addon i ON d.addon_id = i.addon_id \
             WHERE d.dir != '' AND i.addon_folder_id = ?",
            [sea_orm::Value::BigInt(Some(folder_id))],
        ))
        .all(&service.db)
        .await
        .context(error::DbGetSnafu)?;
    let installed_dir_names: HashSet<String> =
        installed_dirs.into_iter().map(|row| row.dir).collect();

    // Top-level directories that contain Git repositories.
    let git_dirs: HashSet<String> = snapshot
        .git_repos
        .iter()
        .filter_map(|path| {
            path.strip_prefix(&snapshot.addon_dir)
                .ok()
                .and_then(|relative| relative.components().next())
                .and_then(|component| component.as_os_str().to_str())
                .map(String::from)
        })
        .collect();

    let mut results = Vec::new();

    for dir_path in &snapshot.top_level_dirs {
        let Some(dir_name) = dir_path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if git_dirs.contains(dir_name) || installed_dir_names.contains(dir_name) {
            continue;
        }

        let manifest = snapshot.best_manifest(dir_path);
        let title = manifest.map_or_else(
            || dir_name.to_string(),
            |manifest| {
                if manifest.title.is_empty() {
                    dir_name.to_string()
                } else {
                    manifest.title.clone()
                }
            },
        );
        let author = manifest.and_then(|manifest| {
            if manifest.author.is_empty() {
                None
            } else {
                Some(manifest.author.clone())
            }
        });
        let version = manifest.and_then(|manifest| manifest.version.clone());
        let add_on_version = manifest.and_then(|manifest| manifest.addon_version.map(|v| v as i64));
        let api_version = manifest.map(|manifest| manifest.api_version);
        let depends_on = manifest.map_or_else(Vec::new, |manifest| {
            manifest
                .depends_on
                .iter()
                .map(|dep| dep.title.clone())
                .collect()
        });
        let optional_depends_on = manifest.map_or_else(Vec::new, |manifest| {
            manifest
                .optional_depends_on
                .iter()
                .map(|dep| dep.title.clone())
                .collect()
        });
        let description = manifest.and_then(|manifest| manifest.description.clone());
        let category = manifest.and_then(|manifest| match manifest.is_library {
            Some(true) => Some("Libraries".to_string()),
            Some(false) | None => None,
        });

        let addon_id = if let Some(existing) = existing_map.remove(dir_name) {
            let id = existing.id;
            let mut active: LocalAddon::ActiveModel = existing.into_active_model();
            active.title = Set(title.clone());
            active.author = Set(author.clone());
            active.version = Set(version.clone());
            active.add_on_version = Set(add_on_version);
            active.description = Set(description.clone());
            active.addon_folder_id = Set(Some(folder_id));
            if let Err(error) = active.update(&service.db).await {
                service.record_error(format!("Updating local addon {dir_name}"), error);
            }
            id
        } else {
            let active = LocalAddon::ActiveModel {
                id: ActiveValue::NotSet,
                directory: Set(dir_name.to_string()),
                title: Set(title.clone()),
                author: Set(author.clone()),
                version: Set(version.clone()),
                add_on_version: Set(add_on_version),
                description: Set(description.clone()),
                addon_folder_id: Set(Some(folder_id)),
            };
            match active.insert(&service.db).await {
                Ok(model) => model.id,
                Err(error) => {
                    service.record_error(format!("Inserting local addon {dir_name}"), error);
                    continue;
                }
            }
        };

        let upsert = InstalledLocalAddon::Entity::insert(InstalledLocalAddon::ActiveModel {
            local_addon_id: Set(addon_id),
            installed_version: Set(version.clone()),
            installed_add_on_version: Set(add_on_version),
        })
        .on_conflict(
            OnConflict::column(InstalledLocalAddon::Column::LocalAddonId)
                .update_columns([
                    InstalledLocalAddon::Column::InstalledVersion,
                    InstalledLocalAddon::Column::InstalledAddOnVersion,
                ])
                .to_owned(),
        )
        .exec(&service.db)
        .await;
        if let Err(error) = upsert {
            service.record_error(format!("Recording installed state for {dir_name}"), error);
        }

        results.push(LocalAddonResult {
            id: addon_id,
            directory: dir_name.to_string(),
            title,
            author,
            version,
            add_on_version,
            api_version,
            depends_on,
            optional_depends_on,
            description,
            category,
            esoui_match_id: esoui_match.get(dir_name).copied(),
        });
    }

    info!("Done scanning local addons: {} found", results.len());
    Ok(results)
}

// ---------------------------------------------------------------------------
// Git stage
// ---------------------------------------------------------------------------

/// Direct child directories of `root` that hold a manifest.
fn manifest_subdirs(snapshot: &ScanSnapshot, root: &Path) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = snapshot
        .manifests
        .keys()
        .filter(|dir| dir.parent() == Some(root) && snapshot.best_manifest(dir).is_some())
        .cloned()
        .collect();
    dirs.sort();
    dirs
}

/// Upsert Git repositories and their addons, refreshing metadata and
/// upstream state.
async fn apply_git(
    service: &AddonService,
    folder_id: i64,
    snapshot: &ScanSnapshot,
    remotes: &HashMap<PathBuf, RepoRemote>,
) -> Result<Vec<GitAddonResult>> {
    info!("Scanning Git addon repositories");
    let mut results = Vec::new();

    for repo_path in &snapshot.git_repos {
        let fallback_url = repo_path
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_default();
        let (url, status) = match remotes.get(repo_path) {
            Some(remote) => (remote.url.clone(), remote.status.clone()),
            None => (fallback_url, git::RemoteStatus::default()),
        };

        let path_str = repo_path
            .strip_prefix(&snapshot.addon_dir)
            .unwrap_or(repo_path)
            .to_string_lossy()
            .to_string();

        let existing_repo = GitRepo::Entity::find()
            .filter(GitRepo::Column::Url.eq(url.clone()))
            .filter(GitRepo::Column::AddonFolderId.eq(folder_id))
            .one(&service.db)
            .await
            .context(error::DbGetSnafu)?;

        let repo_id = if let Some(repo) = existing_repo {
            let id = repo.id;
            if repo.path != path_str {
                let mut active: GitRepo::ActiveModel = repo.into_active_model();
                active.path = Set(path_str.clone());
                if let Err(error) = active.update(&service.db).await {
                    service.record_error(format!("Updating Git repository {url}"), error);
                }
            }
            id
        } else {
            let now = chrono::Utc::now().to_rfc3339();
            let active = GitRepo::ActiveModel {
                id: ActiveValue::NotSet,
                url: Set(url.clone()),
                branch: Set(String::from("main")),
                path: Set(path_str.clone()),
                last_updated: Set(Some(now.clone())),
                created_at: Set(now),
                addon_folder_id: Set(folder_id),
            };
            match active.insert(&service.db).await {
                Ok(model) => model.id,
                Err(error) => {
                    service.record_error(format!("Registering Git repository {url}"), error);
                    continue;
                }
            }
        };

        let addon_paths: Vec<PathBuf> = if snapshot.best_manifest(repo_path).is_some() {
            vec![repo_path.clone()]
        } else {
            let subdirs = manifest_subdirs(snapshot, repo_path);
            if subdirs.is_empty() {
                vec![repo_path.clone()]
            } else {
                subdirs
            }
        };

        for addon_path in addon_paths {
            let dir_name = addon_path
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_default();
            let manifest = snapshot.best_manifest(&addon_path);

            let title = manifest.map_or_else(
                || dir_name.clone(),
                |manifest| {
                    if manifest.title.is_empty() {
                        dir_name.clone()
                    } else {
                        manifest.title.clone()
                    }
                },
            );
            let author = manifest.and_then(|manifest| {
                if manifest.author.is_empty() {
                    None
                } else {
                    Some(manifest.author.clone())
                }
            });
            let version = manifest.and_then(|manifest| manifest.version.clone());
            let add_on_version =
                manifest.and_then(|manifest| manifest.addon_version.map(|v| v as i64));
            let api_version = manifest.map(|manifest| manifest.api_version);
            let depends_on = manifest.map_or_else(Vec::new, |manifest| {
                manifest
                    .depends_on
                    .iter()
                    .map(|dep| dep.title.clone())
                    .collect()
            });
            let optional_depends_on = manifest.map_or_else(Vec::new, |manifest| {
                manifest
                    .optional_depends_on
                    .iter()
                    .map(|dep| dep.title.clone())
                    .collect()
            });
            let description = manifest.and_then(|manifest| manifest.description.clone());
            let category = manifest.and_then(|manifest| match manifest.is_library {
                Some(true) => Some("Libraries".to_string()),
                Some(false) | None => None,
            });
            let remote_version = status.upstream.clone().or_else(|| version.clone());

            let existing_addon = GitAddon::Entity::find()
                .filter(GitAddon::Column::GitRepoId.eq(repo_id))
                .filter(GitAddon::Column::Directory.eq(dir_name.clone()))
                .one(&service.db)
                .await
                .context(error::DbGetSnafu)?;

            let addon_id = if let Some(addon) = existing_addon {
                let id = addon.id;
                let mut active: GitAddon::ActiveModel = addon.into_active_model();
                active.title = Set(title.clone());
                active.author = Set(author.clone());
                active.version = Set(version.clone());
                active.add_on_version = Set(add_on_version);
                active.description = Set(description.clone());
                active.remote_version = Set(remote_version.clone());
                active.remote_add_on_version = Set(None);
                active.addon_folder_id = Set(Some(folder_id));
                if let Err(error) = active.update(&service.db).await {
                    service.record_error(format!("Updating Git addon {dir_name}"), error);
                }
                id
            } else {
                let active = GitAddon::ActiveModel {
                    id: ActiveValue::NotSet,
                    git_repo_id: Set(repo_id),
                    directory: Set(dir_name.clone()),
                    title: Set(title.clone()),
                    author: Set(author.clone()),
                    version: Set(version.clone()),
                    add_on_version: Set(add_on_version),
                    description: Set(description.clone()),
                    remote_version: Set(remote_version.clone()),
                    remote_add_on_version: Set(None),
                    addon_folder_id: Set(Some(folder_id)),
                };
                match active.insert(&service.db).await {
                    Ok(model) => model.id,
                    Err(error) => {
                        service.record_error(format!("Inserting Git addon {dir_name}"), error);
                        continue;
                    }
                }
            };

            let upsert = InstalledGitAddon::Entity::insert(InstalledGitAddon::ActiveModel {
                git_addon_id: Set(addon_id),
                installed_version: Set(version.clone()),
                installed_add_on_version: Set(add_on_version),
            })
            .on_conflict(
                OnConflict::column(InstalledGitAddon::Column::GitAddonId)
                    .update_columns([
                        InstalledGitAddon::Column::InstalledVersion,
                        InstalledGitAddon::Column::InstalledAddOnVersion,
                    ])
                    .to_owned(),
            )
            .exec(&service.db)
            .await;
            if let Err(error) = upsert {
                service.record_error(format!("Recording installed state for {dir_name}"), error);
            }

            results.push(GitAddonResult {
                id: addon_id,
                repo_id,
                repo_url: url.clone(),
                directory: dir_name,
                title,
                author,
                remote_version,
                remote_add_on_version: None,
                version,
                add_on_version,
                api_version,
                depends_on,
                optional_depends_on,
                description,
                is_upgradable: status.behind > 0,
                category,
            });
        }
    }

    info!(
        "Done scanning Git addons: {} found across {} repos",
        results.len(),
        snapshot.git_repos.len()
    );
    Ok(results)
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex, RwLock};

    use migration::MigratorTrait;
    use sea_orm::{ActiveModelTrait, EntityTrait};
    use tempfile::TempDir;

    use super::*;
    use crate::api::ApiClient;
    use crate::config::Config;

    async fn new_test_service() -> AddonService {
        let db = sea_orm::Database::connect("sqlite::memory:").await.unwrap();
        migration::Migrator::up(&db, None).await.unwrap();
        AddonService {
            api: ApiClient::default(),
            config: Arc::new(RwLock::new(Arc::new(Config::default()))),
            db,
            errors: Arc::new(Mutex::new(Vec::new())),
            git_available: false,
            active_dir_cache: Arc::new(Mutex::new(None)),
            folder_cache: Arc::new(Mutex::new(None)),
        }
    }

    /// Point the seeded default folder at a temporary AddOns directory.
    async fn point_folder_at(service: &AddonService, path: &Path) {
        let folder = entity::addon_folders::Entity::find_by_id(1)
            .one(&service.db)
            .await
            .unwrap()
            .unwrap();
        let mut active: entity::addon_folders::ActiveModel = folder.into_active_model();
        active.path = Set(path.to_string_lossy().to_string());
        active.update(&service.db).await.unwrap();
        *service.folder_cache.lock().unwrap() = None;
    }

    fn write_manifest(dir: &Path, name: &str, ext: &str, body: &str) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join(format!("{name}.{ext}")), body).unwrap();
    }

    async fn scan(service: &AddonService) -> AddonScanResult {
        service.scan_addons().await.expect("scan succeeds")
    }

    #[tokio::test]
    async fn local_addon_is_detected_and_metadata_refreshed() {
        let addons_dir = TempDir::new().unwrap();
        let service = new_test_service().await;
        point_folder_at(&service, addons_dir.path()).await;

        let addon_dir = addons_dir.path().join("MyAddon");
        write_manifest(
            &addon_dir,
            "MyAddon",
            "txt",
            "## Title: My Addon\n## Version: 1.0\n## Author: Someone\n",
        );

        let result = scan(&service).await;
        assert_eq!(result.local.len(), 1);
        let local = &result.local[0];
        assert_eq!(local.directory, "MyAddon");
        assert_eq!(local.title, "My Addon");
        assert_eq!(local.version.as_deref(), Some("1.0"));
        assert!(result.esoui.is_empty());
        assert!(result.git.is_empty());

        // A manifest update must refresh the stored metadata, not just the
        // first scan.
        write_manifest(
            &addon_dir,
            "MyAddon",
            "txt",
            "## Title: My Addon\n## Version: 2.0\n## Author: Someone\n",
        );
        let result = scan(&service).await;
        assert_eq!(result.local[0].version.as_deref(), Some("2.0"));
        let stored = LocalAddon::Entity::find()
            .one(&service.db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.version.as_deref(), Some("2.0"));
    }

    #[tokio::test]
    async fn addon_manifest_takes_precedence_over_txt() {
        let addons_dir = TempDir::new().unwrap();
        let service = new_test_service().await;
        point_folder_at(&service, addons_dir.path()).await;

        let addon_dir = addons_dir.path().join("MyAddon");
        write_manifest(&addon_dir, "MyAddon", "txt", "## Title: From txt\n");
        write_manifest(&addon_dir, "MyAddon", "addon", "## Title: From addon\n");

        let result = scan(&service).await;
        assert_eq!(result.local[0].title, "From addon");
    }

    #[tokio::test]
    async fn esoui_installed_addon_and_nested_dirs_are_registered() {
        let addons_dir = TempDir::new().unwrap();
        let service = new_test_service().await;
        point_folder_at(&service, addons_dir.path()).await;

        for sql in [
            "INSERT INTO category (id, title) VALUES (1, 'Category')",
            "INSERT INTO addon \
             (id, category_id, version, date, name, author_name, file_info_url, download_monthly) \
             VALUES (42, '1', '1.0', '2026-01-01', 'Esoui Addon', 'Someone', \
                     'https://www.esoui.com/downloads/info42', '100')",
            "INSERT INTO addon_dir (addon_id, dir) VALUES (42, 'EsouiAddon')",
        ] {
            service
                .db
                .execute_raw(Statement::from_string(DbBackend::Sqlite, sql))
                .await
                .unwrap();
        }

        let addon_dir = addons_dir.path().join("EsouiAddon");
        write_manifest(&addon_dir, "EsouiAddon", "txt", "## Version: 2.0\n");
        write_manifest(
            &addon_dir.join("Nested"),
            "Nested",
            "txt",
            "## Version: 1.0\n",
        );

        let result = scan(&service).await;
        assert_eq!(result.esoui.len(), 1, "scan errors: {:?}", service.errors());
        assert_eq!(result.esoui[0].id, 42);
        assert_eq!(result.esoui[0].installed_version.as_deref(), Some("2.0"));
        // The nested sub-addon was not reported as a local addon.
        assert!(result.local.is_empty());

        let installed = InstalledAddon::Entity::find()
            .filter(InstalledAddon::Column::AddonId.eq(42))
            .one(&service.db)
            .await
            .unwrap()
            .expect("installed addon row");
        assert_eq!(installed.addon_folder_id, 1);

        let nested = AddonDir::Entity::find()
            .filter(AddonDir::Column::Dir.eq("Nested"))
            .one(&service.db)
            .await
            .unwrap();
        assert!(nested.is_some(), "nested sub-addon directory registered");
    }

    #[tokio::test]
    async fn git_repository_is_detected_and_kept_out_of_local() {
        let addons_dir = TempDir::new().unwrap();
        let service = new_test_service().await;
        point_folder_at(&service, addons_dir.path()).await;

        let repo_dir = addons_dir.path().join("MyRepo");
        std::fs::create_dir_all(repo_dir.join(".git")).unwrap();
        write_manifest(&repo_dir, "MyRepo", "txt", "## Title: My Git Addon\n");

        let result = scan(&service).await;
        assert!(
            result.local.is_empty(),
            "git repo must not be a local addon"
        );
        assert_eq!(result.git.len(), 1);
        assert_eq!(result.git[0].title, "My Git Addon");
        // The fake repo has no remote, so the directory name is the fallback.
        assert_eq!(result.git[0].repo_url, "MyRepo");
        assert!(!result.git[0].is_upgradable);

        let repo = GitRepo::Entity::find()
            .one(&service.db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(repo.addon_folder_id, 1);
    }
}
