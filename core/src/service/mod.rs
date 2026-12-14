use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{self, BufReader, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

use self::fs_util::{fs_delete_addon, fs_has_addon_manifest, fs_read_addon, parse_manifest_file};
use self::result::*;
use crate::addons::{Addon, get_root_dir};
use crate::api::ApiClient;
use crate::config::{self, Config, HmConfigUpdate, TTCRegion, TtcConfigUpdate};
use crate::error::{self, Result};
use entity::addon as DbAddon;
use entity::addon_dependency as AddonDep;
use entity::addon_detail as AddonDetail;
use entity::addon_dir as AddonDir;
use entity::addon_folders as AddonFolders;
use entity::addon_image as AddonImage;
use entity::category as Category;
use entity::category_parent as CategoryParent;
use entity::game_compatibility as GameCompat;
use entity::git_addon as GitAddon;
use entity::git_repo as GitRepo;
use entity::installed_addon as InstalledAddon;
use entity::installed_local_addon as InstalledLocalAddon;
use entity::local_addon as LocalAddon;
use entity::manual_dependency as ManualDependency;
use migration::{Condition, Migrator, MigratorTrait};

use futures::StreamExt;
use md5::{Digest, Md5};
use sea_orm::sea_query::{Expr, ExprTrait, IntoCondition, OnConflict};
use sea_orm::{
    ActiveModelTrait, ActiveValue, ColumnTrait, ConnectOptions, ConnectionTrait,
    DatabaseConnection, DbBackend, DbErr, EntityTrait, FromQueryResult, IntoActiveModel, JoinType,
    ModelTrait, PaginatorTrait, QueryFilter, QueryOrder, QuerySelect, RelationTrait, Set,
    Statement, TransactionTrait, Value,
};
use snafu::{OptionExt, ResultExt, ensure};
use tempfile::NamedTempFile;
use tracing::log::{self, error, info, warn};
use walkdir::WalkDir;
use zip::ZipArchive;

mod backup;
mod dependencies;
mod folders;
pub mod fs_util;
mod git;
mod install;
mod library;
mod maintenance;
mod minion;
pub mod result;
mod scan;

const TTC_NA_DOMAIN: &str = "us.tamrieltradecentre.com";
const TTC_EU_DOMAIN: &str = "eu.tamrieltradecentre.com";

/// Safe upper bound for SQLite bound parameters per statement (SQLITE_MAX_VARIABLE_NUMBER).
/// Defaults to 32766 on 3.32.0+ (bundled by libsqlite3-sys); 32000 leaves headroom.
/// Used for both `IN (?, ?, ...)` clauses and batch `INSERT … VALUES (…), (…), …`.
const SQLITE_MAX_VARS: usize = 32000;

/// Maximum rows per batched `insert_many()` chunk.
/// Based on the widest table (addon: 13 columns) so every entity stays under SQLITE_MAX_VARS
/// even if the schema adds columns later. SeaORM doesn't expose column counts at compile time.
const INSERT_CHUNK: usize = SQLITE_MAX_VARS / 13;

/// Maximum IDs per `DELETE … WHERE addon_id IN (?, ?, …)` chunk.
/// Far smaller than `SQLITE_MAX_VARS` — large IN clauses cause expensive query plan
/// compilation and memory pressure in SQLite. 500 IDs per batch keeps each DELETE
/// fast while still batching effectively.
const DELETE_CHUNK: usize = 500;

#[derive(Debug, Clone, Default)]
pub struct AddonService {
    pub api: ApiClient,
    /// Shared config. Reads return a cheap snapshot; writes are copy-on-write
    /// so every clone of the service sees the same values.
    config: Arc<RwLock<Arc<Config>>>,
    pub db: DatabaseConnection,
    pub errors: Arc<Mutex<Vec<ErrorRecord>>>,
    pub git_available: bool,
    /// Last resolved active addon directory. Shared across clones so UI code
    /// can read it without hitting the database every frame.
    active_dir_cache: Arc<Mutex<Option<PathBuf>>>,
    /// Cached addon folder list, shared across clones and invalidated on
    /// every folder mutation.
    folder_cache: Arc<Mutex<Option<Vec<AddonFolders::Model>>>>,
}
impl AddonService {
    pub async fn new() -> Result<Self> {
        // setup config
        let mut config = Config::load();

        // init api/download client
        let mut client = ApiClient::default();
        if config.file_list.is_empty() {
            client.update_endpoints().await?;
            info!("Saving config");
            client.file_details_url.clone_into(&mut config.file_details);
            client.file_list_url.clone_into(&mut config.file_list);
            client.list_files_url.clone_into(&mut config.list_files);
            client
                .category_list_url
                .clone_into(&mut config.category_list);
            config.save()?;
        } else {
            client.update_endpoints_from_config(&config);
        }

        // create db file if not exists
        let db_file = Config::default_db_path();
        if !db_file.exists() {
            if let Some(parent) = db_file.parent() {
                fs::create_dir_all(parent).context(error::IoSnafu { path: parent })?;
            }
            File::create(&db_file).context(error::IoSnafu { path: &db_file })?;
        }
        // setup database connection and apply migrations if needed
        let mut opt = ConnectOptions::new(format!("sqlite://{}", db_file.to_string_lossy()));
        opt.sqlx_logging_level(log::LevelFilter::Debug); // Setting SQLx log level
        // SQLite disables foreign key enforcement by default; enable it for
        // every pooled connection so the schema's constraints actually apply.
        opt.map_sqlx_sqlite_opts(|opts| opts.foreign_keys(true));
        let db = sea_orm::Database::connect(opt)
            .await
            .context(error::DbConnectSnafu)?;
        Migrator::up(&db, None)
            .await
            .context(error::DbMigrateSnafu)?;

        let service = Self {
            api: client,
            config: Arc::new(RwLock::new(Arc::new(config))),
            db,
            errors: Arc::new(Mutex::new(Vec::new())),
            git_available: git::is_available(),
            active_dir_cache: Arc::new(Mutex::new(None)),
            folder_cache: Arc::new(Mutex::new(None)),
        };

        // Ensure addon_folders table is seeded (no-op if migration already handled it)
        if let Err(e) = service.init_default_folder().await {
            warn!("Failed to init default addon folder: {e}");
        }

        // Drop a persisted active folder reference that no longer exists.
        if let Some(id) = service.config().active_addon_folder_id
            && AddonFolders::Entity::find_by_id(id)
                .one(&service.db)
                .await
                .ok()
                .flatten()
                .is_none()
        {
            warn!("Configured active addon folder {id} no longer exists; clearing it");
            service.clear_active_folder();
        }

        // Validate the active addon folder path exists on disk.
        if let Ok(active_dir) = service.get_active_addon_dir().await
            && !active_dir.exists()
        {
            warn!(
                "Active addon folder path does not exist: {}. \
                 Addons may not load until this is corrected.",
                active_dir.display()
            );
        }

        Ok(service)
    }

    /// Run an operation on a clone of this handle, producing a `'static`
    /// future that UI code can store and poll later.
    pub fn detached<T, F, Fut>(&self, operation: F) -> Fut
    where
        F: FnOnce(AddonService) -> Fut,
        Fut: std::future::Future<Output = Result<T>> + Send + 'static,
    {
        operation(self.clone())
    }

    /// Upper bound for the session error log. Only recent errors are useful
    /// and the list is cloned for the errors view.
    const MAX_ERRORS: usize = 500;

    pub fn record_error(&self, context: impl Into<String>, message: impl ToString) {
        let record = ErrorRecord {
            timestamp: chrono::Utc::now(),
            context: context.into(),
            message: message.to_string(),
        };
        error!("{}: {}", record.context, record.message);
        if let Ok(mut errors) = self.errors.lock() {
            if errors.len() >= Self::MAX_ERRORS {
                errors.remove(0);
            }
            errors.push(record);
        }
    }

    /// Number of recorded errors, without cloning the log.
    pub fn error_count(&self) -> usize {
        self.errors.lock().map(|errors| errors.len()).unwrap_or(0)
    }

    pub fn errors(&self) -> Vec<ErrorRecord> {
        self.errors.lock().map(|e| e.clone()).unwrap_or_default()
    }

    pub fn clear_errors(&self) {
        if let Ok(mut errors) = self.errors.lock() {
            errors.clear();
        }
    }

    // region: Config

    /// Cheap snapshot of the shared config. Safe to hold across awaits: the
    /// lock is released before this returns.
    pub fn config(&self) -> Arc<Config> {
        self.config
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Apply a change to the shared config (copy-on-write). Every clone of
    /// this service observes the result.
    pub fn update_config(&self, change: impl FnOnce(&mut Config)) {
        let mut guard = self
            .config
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut next = (**guard).clone();
        change(&mut next);
        *guard = Arc::new(next);
    }

    pub fn save_config(&self) {
        if let Err(e) = self.config().save() {
            self.record_error("Saving config", e);
        }
    }

    // --- Addon folder management --------------------------------------------------------
    // region: addon_folders

    // endregion

    // region: Multi-source addon scanning

    // endregion

    // region: Backup/restore data

    // endregion
}

async fn resolve_dirs_to_addons<C: ConnectionTrait>(
    db: &C,
    dirs: &[String],
    folder_id: i64,
) -> Result<HashMap<String, i64>> {
    if dirs.is_empty() {
        return Ok(HashMap::new());
    }
    let placeholders = vec!["?"; dirs.len()].join(", ");
    let sql = format!(
        r#"select distinct ad.addon_id, ad.dir
        from installed_addon i
        inner join addon_dir ad on ad.addon_id = i.addon_id
        where ad.dir in ({placeholders})
          and i.addon_folder_id = ?"#
    );
    let mut values: Vec<sea_orm::Value> = dirs.iter().map(|k| k.into()).collect();
    values.push(folder_id.into());
    let rows = db
        .query_all_raw(Statement::from_sql_and_values(
            sea_orm::DatabaseBackend::Sqlite,
            &sql,
            values,
        ))
        .await
        .context(error::DbGetSnafu)?;
    Ok(rows
        .iter()
        .map(|row| {
            let id: i64 = row.try_get_by(0).expect("query selects addon_id as i64");
            let dir: String = row.try_get_by(1).expect("query selects dir as text");
            (dir, id)
        })
        .collect())
}

/// Use for inserts where no updates/inserts OK
/// sea_orm now returns DbErr::RecordNotInserted when no inserts
fn check_db_result<T>(result: Result<T, DbErr>) -> Result<()> {
    match result {
        Ok(_) | Err(DbErr::RecordNotInserted) => Ok(()),
        Err(e) => Err(e).context(error::DbPutSnafu),
    }
}

// ---------------------------------------------------------------------------
// Private async helpers for multi-source addon queries
// ---------------------------------------------------------------------------

#[cfg(test)]
mod addon_folder_tests {
    use super::*;
    use tempfile::TempDir;

    /// Create an AddonService with an in-memory SQLite database for testing.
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

    /// Await a fallible operation, returning `Some(value)` on success.
    async fn resolve_promise<T, E>(
        future: impl std::future::Future<Output = std::result::Result<T, E>>,
    ) -> Option<T> {
        future.await.ok()
    }

    #[tokio::test]
    async fn test_init_default_folder_seeds_once() {
        let service = new_test_service().await;

        // new() already calls init_default_folder(), so there should be exactly 1 folder
        let folders = AddonFolders::Entity::find().all(&service.db).await.unwrap();
        assert_eq!(folders.len(), 1);
        assert_eq!(folders[0].label, "Live");
        assert_eq!(folders[0].is_default, 1);

        // Calling init_default_folder again should be a no-op
        service.init_default_folder().await.unwrap();
        let folders = AddonFolders::Entity::find().all(&service.db).await.unwrap();
        assert_eq!(folders.len(), 1);
    }

    #[tokio::test]
    async fn test_get_addon_folders() {
        let service = new_test_service().await;

        let promise = service.get_addon_folders();
        let folders = resolve_promise(promise).await.expect("should succeed");
        assert_eq!(folders.len(), 1);
        assert_eq!(folders[0].label, "Live");
    }

    #[tokio::test]
    async fn test_add_addon_folder() {
        let service = new_test_service().await;
        let tmpdir = TempDir::new().unwrap();
        let pts_dir = tmpdir.path().join("pts");
        std::fs::create_dir(&pts_dir).unwrap();

        let promise = service.add_addon_folder("PTS".to_string(), pts_dir);
        let id = resolve_promise(promise).await.expect("should succeed");
        assert_eq!(id, 2);

        let promise = service.get_addon_folders();
        let folders = resolve_promise(promise).await.expect("should succeed");
        assert_eq!(folders.len(), 2);
        assert_eq!(folders[1].label, "PTS");
        assert_eq!(folders[1].is_default, 0);
    }

    #[tokio::test]
    async fn test_set_default_addon_folder() {
        let service = new_test_service().await;
        let tmpdir = TempDir::new().unwrap();
        let pts_dir = tmpdir.path().join("pts");
        std::fs::create_dir(&pts_dir).unwrap();

        let promise = service.add_addon_folder("PTS".to_string(), pts_dir);
        let new_id = resolve_promise(promise).await.expect("should succeed");

        // Set PTS as default
        resolve_promise(service.set_default_addon_folder(new_id))
            .await
            .expect("should succeed");

        let promise = service.get_addon_folders();
        let folders = resolve_promise(promise).await.expect("should succeed");
        assert_eq!(folders[0].is_default, 0);
        assert_eq!(folders[1].is_default, 1);
    }

    #[tokio::test]
    async fn test_remove_addon_folder_success() {
        let service = new_test_service().await;
        let tmpdir = TempDir::new().unwrap();
        let pts_dir = tmpdir.path().join("pts");
        std::fs::create_dir(&pts_dir).unwrap();

        let promise = service.add_addon_folder("PTS".to_string(), pts_dir);
        let new_id = resolve_promise(promise).await.expect("should succeed");

        resolve_promise(service.remove_addon_folder(new_id))
            .await
            .expect("should succeed");

        let promise = service.get_addon_folders();
        let folders = resolve_promise(promise).await.expect("should succeed");
        assert_eq!(folders.len(), 1);
        assert_eq!(folders[0].label, "Live");
    }

    #[tokio::test]
    async fn test_remove_addon_folder_default_rejected() {
        let service = new_test_service().await;

        let default_id = service.get_active_folder_id().await.unwrap();

        let result = service.remove_addon_folder(default_id).await;
        assert!(
            matches!(&result, Err(error::Error::AddonFolderIsDefault { .. })),
            "expected AddonFolderIsDefault error, got {result:?}"
        );
    }

    #[tokio::test]
    async fn test_get_active_folder_id_default() {
        let service = new_test_service().await;

        // No active folder set, should fall back to DB default
        let id = service.get_active_folder_id().await.unwrap();
        assert_eq!(id, 1);
    }

    #[tokio::test]
    async fn test_get_active_folder_id_config_override() {
        let service = new_test_service().await;
        let tmpdir = TempDir::new().unwrap();
        let pts_dir = tmpdir.path().join("pts");
        std::fs::create_dir(&pts_dir).unwrap();

        // Add a second folder and set it as active via config
        let promise = service.add_addon_folder("PTS".to_string(), pts_dir);
        let new_id = resolve_promise(promise).await.expect("should succeed");
        service.update_config(|config| config.active_addon_folder_id = Some(new_id));

        let id = service.get_active_folder_id().await.unwrap();
        assert_eq!(id, new_id);
    }

    #[tokio::test]
    async fn test_add_addon_folder_rejects_nonexistent_path() {
        let service = new_test_service().await;

        let result = service
            .add_addon_folder(
                "NonExistent".to_string(),
                PathBuf::from("/tmp/this_path_does_not_exist_12345"),
            )
            .await;
        assert!(
            matches!(&result, Err(error::Error::AddonFolderPathInvalid { .. })),
            "expected AddonFolderPathInvalid error, got {result:?}"
        );
    }

    #[tokio::test]
    async fn test_add_addon_folder_rejects_duplicate_path() {
        let service = new_test_service().await;
        let tmpdir = TempDir::new().unwrap();
        let pts_dir = tmpdir.path().join("pts");
        std::fs::create_dir(&pts_dir).unwrap();

        // Add folder once
        let promise = service.add_addon_folder("PTS".to_string(), pts_dir.clone());
        resolve_promise(promise)
            .await
            .expect("first add should succeed");

        // Add same path again (should fail)
        let result = service
            .add_addon_folder("PTS Duplicate".to_string(), pts_dir)
            .await;
        assert!(
            matches!(&result, Err(error::Error::AddonFolderAlreadyExists { .. })),
            "expected AddonFolderAlreadyExists error, got {result:?}"
        );
    }

    #[tokio::test]
    async fn test_add_addon_folder_rejects_file_path() {
        let service = new_test_service().await;
        let tmpdir = TempDir::new().unwrap();
        let file_path = tmpdir.path().join("notadir.txt");
        std::fs::write(&file_path, "hello").unwrap();

        let result = service
            .add_addon_folder("FileNotDir".to_string(), file_path)
            .await;
        assert!(
            matches!(&result, Err(error::Error::AddonFolderPathInvalid { .. })),
            "expected AddonFolderPathInvalid error for file path, got {result:?}"
        );
    }

    #[tokio::test]
    async fn test_set_active_addon_folder_updates_config() {
        let service = new_test_service().await;
        let tmpdir = TempDir::new().unwrap();
        let pts_dir = tmpdir.path().join("pts");
        std::fs::create_dir(&pts_dir).unwrap();
        let promise = service.add_addon_folder("PTS".to_string(), pts_dir);
        let new_id = resolve_promise(promise).await.expect("should succeed");

        service.set_active_addon_folder(new_id);

        assert_eq!(service.config().active_addon_folder_id, Some(new_id));
        assert_eq!(service.get_active_folder_id().await, Some(new_id));
    }

    #[tokio::test]
    async fn test_set_default_keeps_active_selection() {
        let service = new_test_service().await;
        let tmpdir = TempDir::new().unwrap();
        let pts_dir = tmpdir.path().join("pts");
        std::fs::create_dir(&pts_dir).unwrap();
        let promise = service.add_addon_folder("PTS".to_string(), pts_dir);
        let new_id = resolve_promise(promise).await.expect("should succeed");

        service.set_active_addon_folder(1);
        let promise = service.set_default_addon_folder(new_id);
        resolve_promise(promise).await.expect("should succeed");

        // The active selection is independent from the database default.
        assert_eq!(service.config().active_addon_folder_id, Some(1));
        assert_eq!(service.get_active_folder_id().await, Some(1));
        let folders = AddonFolders::Entity::find().all(&service.db).await.unwrap();
        assert_eq!(
            folders.iter().find(|f| f.id == new_id).unwrap().is_default,
            1
        );
    }

    #[tokio::test]
    async fn test_update_active_folder_path() {
        let service = new_test_service().await;
        let tmpdir = TempDir::new().unwrap();
        let new_dir = tmpdir.path().join("AddOns");
        std::fs::create_dir(&new_dir).unwrap();

        let promise = service.update_active_folder_path(new_dir.clone());
        resolve_promise(promise).await.expect("should succeed");

        let folder = AddonFolders::Entity::find()
            .one(&service.db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            folder.path,
            new_dir.canonicalize().unwrap().to_string_lossy()
        );
        assert_eq!(
            service
                .get_active_addon_dir()
                .await
                .unwrap()
                .to_string_lossy(),
            folder.path
        );
    }

    #[tokio::test]
    async fn test_same_addon_in_multiple_folders() {
        let service = new_test_service().await;
        let second_id = AddonFolders::Entity::insert(AddonFolders::ActiveModel {
            id: ActiveValue::NotSet,
            label: ActiveValue::Set("PTS".to_string()),
            path: ActiveValue::Set("/tmp/pts-addons".to_string()),
            is_default: ActiveValue::Set(0),
            created_at: ActiveValue::Set("2026-01-01T00:00:00Z".to_string()),
        })
        .exec(&service.db)
        .await
        .unwrap()
        .last_insert_id;

        // Parent rows for the installed_addon foreign key.
        for sql in [
            "INSERT INTO category (id, title) VALUES (1, 'Category')",
            "INSERT INTO addon (id, category_id, version, date, name) \
             VALUES (42, '1', '1.0', '2026-01-01', 'Addon')",
        ] {
            service
                .db
                .execute_raw(Statement::from_string(DbBackend::Sqlite, sql))
                .await
                .unwrap();
        }

        for folder_id in [1, second_id] {
            LocalAddon::Entity::insert(LocalAddon::ActiveModel {
                id: ActiveValue::NotSet,
                directory: ActiveValue::Set("SameDir".to_string()),
                title: ActiveValue::Set("Same addon".to_string()),
                author: ActiveValue::Set(None),
                version: ActiveValue::Set(None),
                add_on_version: ActiveValue::Set(None),
                description: ActiveValue::Set(None),
                addon_folder_id: ActiveValue::Set(Some(folder_id)),
            })
            .exec(&service.db)
            .await
            .expect("same directory should be allowed in a different folder");

            InstalledAddon::Entity::insert(InstalledAddon::ActiveModel {
                addon_id: ActiveValue::Set(42),
                addon_folder_id: ActiveValue::Set(folder_id),
                version: ActiveValue::Set("1.0".to_string()),
                date: ActiveValue::Set("2026-01-01".to_string()),
            })
            .exec(&service.db)
            .await
            .expect("same addon should be allowed in a different folder");
        }

        assert_eq!(
            LocalAddon::Entity::find().count(&service.db).await.unwrap(),
            2
        );
        assert_eq!(
            InstalledAddon::Entity::find()
                .count(&service.db)
                .await
                .unwrap(),
            2
        );
    }

    #[tokio::test]
    async fn test_migration_roundtrip() {
        let db = sea_orm::Database::connect("sqlite::memory:").await.unwrap();
        migration::Migrator::up(&db, None).await.unwrap();
        migration::Migrator::down(&db, Some(1)).await.unwrap();
        migration::Migrator::up(&db, None).await.unwrap();
    }

    #[tokio::test]
    async fn test_migration_backfills_existing_rows() {
        let db = sea_orm::Database::connect("sqlite::memory:").await.unwrap();
        // Apply every migration except the addon-folder one (the last).
        migration::Migrator::up(&db, Some(9)).await.unwrap();

        for sql in [
            "INSERT INTO category (id, title) VALUES (1, 'Category')",
            "INSERT INTO addon (id, category_id, version, date, name) \
             VALUES (42, '1', '1.0', '2026-01-01', 'Addon')",
            "INSERT INTO installed_addon (addon_id, version, date) \
             VALUES (42, '1.0', '2026-01-01')",
            "INSERT INTO local_addon (id, directory, title) VALUES (7, 'SomeAddon', 'Some')",
        ] {
            db.execute_raw(Statement::from_string(DbBackend::Sqlite, sql))
                .await
                .unwrap();
        }

        migration::Migrator::up(&db, None).await.unwrap();

        let folder = AddonFolders::Entity::find()
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        let installed = InstalledAddon::Entity::find()
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(installed.addon_id, 42);
        assert_eq!(installed.addon_folder_id, folder.id);
        let local = LocalAddon::Entity::find().one(&db).await.unwrap().unwrap();
        assert_eq!(local.addon_folder_id, Some(folder.id));
    }

    #[tokio::test]
    async fn test_migrations_run_with_foreign_keys_enabled() {
        let db = sea_orm::Database::connect("sqlite::memory:").await.unwrap();
        // Mirrors the pragma AddonService applies to every connection.
        db.execute_raw(Statement::from_string(
            DbBackend::Sqlite,
            "PRAGMA foreign_keys = ON",
        ))
        .await
        .unwrap();

        migration::Migrator::up(&db, None).await.unwrap();

        // Orphaned child rows must be rejected once enforcement is on.
        let result = db
            .execute_raw(Statement::from_string(
                DbBackend::Sqlite,
                "INSERT INTO installed_local_addon (local_addon_id) VALUES (99999)",
            ))
            .await;
        assert!(result.is_err(), "foreign key violation should be rejected");
    }

    #[tokio::test]
    async fn test_cleanup_migration_removes_orphans() {
        let db = sea_orm::Database::connect("sqlite::memory:").await.unwrap();
        // Apply everything except the cleanup migration (the last one).
        migration::Migrator::up(&db, Some(10)).await.unwrap();
        // Reproduce the historical state where enforcement was off: an old
        // migration may have left the pragma on for this connection, but
        // orphan rows were created while it was off.
        db.execute_raw(Statement::from_string(
            DbBackend::Sqlite,
            "PRAGMA foreign_keys = OFF",
        ))
        .await
        .unwrap();

        let setup = [
            "INSERT INTO category (id, title) VALUES (1, 'Category')",
            "INSERT INTO addon (id, category_id, version, date, name) \
             VALUES (42, '1', '1.0', '2026-01-01', 'Addon')",
            "INSERT INTO local_addon (id, directory, title) VALUES (7, 'SomeAddon', 'Some')",
            "INSERT INTO installed_local_addon (local_addon_id) VALUES (7)",
            // Orphan: its local addon does not exist.
            "INSERT INTO installed_local_addon (local_addon_id) VALUES (99999)",
            // Dangling folder reference.
            "INSERT INTO installed_addon (addon_id, addon_folder_id, version, date) \
             VALUES (42, 999, '1.0', '2026-01-01')",
        ];
        for sql in setup {
            db.execute_raw(Statement::from_string(DbBackend::Sqlite, sql))
                .await
                .unwrap();
        }

        migration::Migrator::up(&db, None).await.unwrap();

        let installed_local = InstalledLocalAddon::Entity::find().all(&db).await.unwrap();
        assert_eq!(installed_local.len(), 1);
        assert_eq!(installed_local[0].local_addon_id, 7);

        let installed = InstalledAddon::Entity::find()
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(installed.addon_folder_id, 1, "dangling folder re-pointed");
    }

    /// Insert a second addon folder and return its id.
    async fn add_second_folder(service: &AddonService, label: &str) -> i64 {
        AddonFolders::Entity::insert(AddonFolders::ActiveModel {
            id: ActiveValue::NotSet,
            label: ActiveValue::Set(label.to_string()),
            path: ActiveValue::Set(format!("/tmp/{label}-addons")),
            is_default: ActiveValue::Set(0),
            created_at: ActiveValue::Set("2026-01-01T00:00:00Z".to_string()),
        })
        .exec(&service.db)
        .await
        .unwrap()
        .last_insert_id
    }

    #[tokio::test]
    async fn test_same_git_repo_url_in_multiple_folders() {
        let service = new_test_service().await;
        let second = add_second_folder(&service, "PTS").await;

        for folder in [1, second] {
            GitRepo::Entity::insert(GitRepo::ActiveModel {
                id: ActiveValue::NotSet,
                url: ActiveValue::Set("https://example.com/addon.git".to_string()),
                branch: ActiveValue::Set("main".to_string()),
                path: ActiveValue::Set("SomeRepo".to_string()),
                last_updated: ActiveValue::Set(None),
                created_at: ActiveValue::Set("2026-01-01T00:00:00Z".to_string()),
                addon_folder_id: ActiveValue::Set(folder),
            })
            .exec(&service.db)
            .await
            .expect("same repo URL should be allowed in a different folder");
        }

        assert_eq!(GitRepo::Entity::find().count(&service.db).await.unwrap(), 2);
    }

    #[tokio::test]
    async fn test_manual_dependency_scoped_per_folder() {
        let service = new_test_service().await;
        let second = add_second_folder(&service, "PTS").await;

        for folder in [1, second] {
            ManualDependency::Entity::insert(ManualDependency::ActiveModel {
                addon_dir: ActiveValue::Set("SomeDep".to_string()),
                addon_folder_id: ActiveValue::Set(folder),
                satisfied_by: ActiveValue::Set(None),
                ignore: ActiveValue::Set(Some(true)),
            })
            .exec(&service.db)
            .await
            .unwrap();
        }

        // Revoking in the active folder (the default, id 1) leaves PTS alone.
        let promise = service.revoke_dep_override("SomeDep".to_string());
        resolve_promise(promise).await.expect("revoke");

        let rows = ManualDependency::Entity::find()
            .all(&service.db)
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].addon_folder_id, second);
    }

    #[tokio::test]
    async fn test_addon_folder_foreign_key_is_enforced() {
        let service = new_test_service().await;
        let result = InstalledAddon::Entity::insert(InstalledAddon::ActiveModel {
            addon_id: ActiveValue::Set(42),
            addon_folder_id: ActiveValue::Set(999),
            version: ActiveValue::Set("1.0".to_string()),
            date: ActiveValue::Set("2026-01-01".to_string()),
        })
        .exec(&service.db)
        .await;
        assert!(result.is_err(), "unknown addon folder should be rejected");
    }

    #[tokio::test]
    async fn test_backup_restore_is_folder_scoped() {
        let service = new_test_service().await;
        let second = add_second_folder(&service, "PTS").await;

        for sql in [
            "INSERT INTO category (id, title) VALUES (1, 'Category')",
            "INSERT INTO addon (id, category_id, version, date, name) \
             VALUES (42, '1', '1.0', '2026-01-01', 'Addon')",
        ] {
            service
                .db
                .execute_raw(Statement::from_string(DbBackend::Sqlite, sql))
                .await
                .unwrap();
        }
        for folder in [1, second] {
            InstalledAddon::Entity::insert(InstalledAddon::ActiveModel {
                addon_id: ActiveValue::Set(42),
                addon_folder_id: ActiveValue::Set(folder),
                version: ActiveValue::Set("1.0".to_string()),
                date: ActiveValue::Set("2026-01-01".to_string()),
            })
            .exec(&service.db)
            .await
            .unwrap();
            ManualDependency::Entity::insert(ManualDependency::ActiveModel {
                addon_dir: ActiveValue::Set("SomeDep".to_string()),
                addon_folder_id: ActiveValue::Set(folder),
                satisfied_by: ActiveValue::Set(None),
                ignore: ActiveValue::Set(Some(true)),
            })
            .exec(&service.db)
            .await
            .unwrap();
        }

        let dir = TempDir::new().unwrap();
        let path = dir.path().join("backup.json");
        let promise = service.backup_data(path.clone());
        resolve_promise(promise).await.expect("backup");

        InstalledAddon::Entity::delete_many()
            .exec(&service.db)
            .await
            .unwrap();
        ManualDependency::Entity::delete_many()
            .exec(&service.db)
            .await
            .unwrap();

        let promise = service.restore_backup(path);
        resolve_promise(promise).await.expect("restore");

        let installed = InstalledAddon::Entity::find()
            .all(&service.db)
            .await
            .unwrap();
        assert_eq!(installed.len(), 2);
        assert!(installed.iter().any(|r| r.addon_folder_id == second));

        let deps = ManualDependency::Entity::find()
            .all(&service.db)
            .await
            .unwrap();
        assert_eq!(deps.len(), 2);
        assert!(deps.iter().any(|r| r.addon_folder_id == second));
    }
}
