//! Split from `service/mod.rs`; shares the service internals.
use super::*;

impl AddonService {
    /// Cache the resolved active addon directory so synchronous UI reads
    /// (once per frame) don't need to query the database.
    pub fn set_cached_active_dir(&self, path: Option<PathBuf>) {
        if let Ok(mut cache) = self.active_dir_cache.lock() {
            *cache = path;
        }
    }

    pub(super) fn cached_active_dir(&self) -> Option<PathBuf> {
        self.active_dir_cache.lock().ok().and_then(|c| c.clone())
    }

    pub(super) fn cached_folders(&self) -> Option<Vec<AddonFolders::Model>> {
        self.folder_cache.lock().ok().and_then(|c| c.clone())
    }

    pub(super) fn invalidate_folder_cache(&self) {
        if let Ok(mut cache) = self.folder_cache.lock() {
            *cache = None;
        }
    }

    /// Load the folder list from the shared cache, falling back to the
    /// database. Returns `None` (after logging) if the query fails.
    pub(super) async fn load_folders(&self) -> Option<Vec<AddonFolders::Model>> {
        if let Some(folders) = self.cached_folders() {
            return Some(folders);
        }
        match AddonFolders::Entity::find()
            .order_by_asc(AddonFolders::Column::Id)
            .all(&self.db)
            .await
        {
            Ok(folders) => {
                if let Ok(mut cache) = self.folder_cache.lock() {
                    *cache = Some(folders.clone());
                }
                Some(folders)
            }
            Err(e) => {
                warn!("Failed to query addon folders: {e}");
                None
            }
        }
    }

    /// Clear the persisted active folder override, falling back to the DB default.
    pub fn clear_active_folder(&self) {
        if self.config().active_addon_folder_id.is_none() {
            return;
        }
        self.update_config(|config| config.active_addon_folder_id = None);
        self.save_config();
    }

    /// On startup, ensure the `addon_folders` table is seeded and that the
    /// default folder points at a usable path.
    pub async fn init_default_folder(&self) -> Result<()> {
        let folders = AddonFolders::Entity::find()
            .all(&self.db)
            .await
            .context(error::DbGetSnafu)?;
        let config_path = self.config().addon_dir.clone();
        let normalized_config = if config_path.as_os_str().is_empty() {
            config_path.clone()
        } else {
            config_path.canonicalize().unwrap_or(config_path.clone())
        };

        if folders.is_empty() {
            AddonFolders::Entity::insert(AddonFolders::ActiveModel {
                id: ActiveValue::NotSet,
                label: ActiveValue::Set("Live".to_string()),
                path: ActiveValue::Set(normalized_config.to_string_lossy().to_string()),
                is_default: ActiveValue::Set(1),
                created_at: ActiveValue::Set(chrono::Utc::now().to_rfc3339()),
            })
            .exec(&self.db)
            .await
            .context(error::DbPutSnafu)?;
            info!("Seeded default addon folder from config.addon_dir");
            self.invalidate_folder_cache();
            return Ok(());
        }

        // Repair a default folder left empty or stale by an earlier
        // migration. Only when the configured path actually exists.
        if let Some(default) = folders.iter().find(|f| f.is_default == 1) {
            let default_path = Path::new(&default.path);
            let config_str = normalized_config.to_string_lossy().to_string();
            let should_repair = (default.path.is_empty() || !default_path.exists())
                && !normalized_config.as_os_str().is_empty()
                && normalized_config.exists()
                && default.path != config_str;
            if should_repair {
                let mut active: AddonFolders::ActiveModel = default.clone().into_active_model();
                active.path = ActiveValue::Set(config_str);
                active.update(&self.db).await.context(error::DbPutSnafu)?;
                info!(
                    "Repaired default addon folder path to {}",
                    normalized_config.display()
                );
                self.invalidate_folder_cache();
            }
        }
        Ok(())
    }

    /// Resolve the active addon folder path and refresh the sync cache.
    /// Priority: config.active_addon_folder_id > DB row with is_default=1 > config.addon_dir.
    pub async fn get_active_addon_dir(&self) -> Result<PathBuf> {
        let config = self.config();
        let folders = self.load_folders().await;
        let resolved_id = folders.as_ref().and_then(|folders| {
            config
                .active_addon_folder_id
                .filter(|id| folders.iter().any(|f| f.id == *id))
                .or_else(|| folders.iter().find(|f| f.is_default == 1).map(|f| f.id))
        });

        // Resolve from the folder list we already loaded instead of issuing
        // another query for the row.
        let dir = match resolved_id {
            Some(folder_id) => match folders
                .as_ref()
                .and_then(|folders| folders.iter().find(|folder| folder.id == folder_id))
            {
                Some(folder) => PathBuf::from(&folder.path),
                None => {
                    warn!("Active addon folder {folder_id} not found; using config path");
                    config.addon_dir.clone()
                }
            },
            None => {
                warn!("No addon folder configured; using config path");
                config.addon_dir.clone()
            }
        };

        self.set_cached_active_dir(Some(dir.clone()));
        Ok(dir)
    }

    /// Path of the given addon folder, falling back to the active folder when
    /// it is unset or no longer exists.
    pub(super) async fn folder_path_or_active(&self, folder_id: Option<i64>) -> Result<PathBuf> {
        if let Some(id) = folder_id
            && let Some(folder) = AddonFolders::Entity::find_by_id(id)
                .one(&self.db)
                .await
                .context(error::DbGetSnafu)?
        {
            return Ok(PathBuf::from(folder.path));
        }
        self.get_active_addon_dir().await
    }

    /// Synchronous variant of [`get_active_addon_dir`].
    /// Reads the cache refreshed by folder operations instead of querying the
    /// database on every frame. Falls back to the configured path when the
    /// cache has not been populated yet.
    pub fn get_active_addon_dir_sync(&self) -> PathBuf {
        self.cached_active_dir()
            .unwrap_or_else(|| self.config().addon_dir.clone())
    }

    /// Resolve the active addon folder ID.
    /// Priority: config.active_addon_folder_id > DB row with is_default=1 > None.
    pub(super) async fn get_active_folder_id(&self) -> Option<i64> {
        let folders = self.load_folders().await?;

        // Try config reference first
        if let Some(id) = self.config().active_addon_folder_id
            && folders.iter().any(|f| f.id == id)
        {
            return Some(id);
        }

        // Fall back to DB default
        folders.iter().find(|f| f.is_default == 1).map(|f| f.id)
    }

    /// Like [`get_active_folder_id`], but fails when no folder is configured.
    pub(super) async fn active_folder_id_required(&self) -> Result<i64> {
        self.get_active_folder_id()
            .await
            .context(error::AddonFolderNotConfiguredSnafu)
    }

    /// Switch the active folder for this session. Persisted in the config;
    /// the database default is managed separately by
    /// [`set_default_addon_folder`](Self::set_default_addon_folder).
    pub fn set_active_addon_folder(&self, id: i64) {
        self.update_config(|config| config.active_addon_folder_id = Some(id));
        self.save_config();
    }

    /// List all registered addon folders.
    pub async fn get_addon_folders(&self) -> Result<Vec<AddonFolders::Model>> {
        let folders = AddonFolders::Entity::find()
            .order_by_asc(AddonFolders::Column::Id)
            .all(&self.db)
            .await
            .context(error::DbGetSnafu)?;
        if let Ok(mut cache) = self.folder_cache.lock() {
            *cache = Some(folders.clone());
        }
        Ok(folders)
    }

    /// Add a new addon folder.
    /// Validates that the path exists, is a directory, and is not already registered.
    pub async fn add_addon_folder(&self, label: String, path: PathBuf) -> Result<i64> {
        let service = self.clone();
        {
            // Validate path exists and is a directory
            if !(path.exists() && path.is_dir()) {
                Err(error::Error::AddonFolderPathInvalid {
                    path: path.to_string_lossy().to_string(),
                })?;
            }

            // Normalize path for comparison (canonicalize if possible)
            let normalized = path
                .canonicalize()
                .unwrap_or_else(|_| path.clone())
                .to_string_lossy()
                .to_string();

            let txn = service.db.begin().await.context(error::DbPutSnafu)?;

            // Check for duplicate path inside the transaction.
            let exists = AddonFolders::Entity::find()
                .filter(AddonFolders::Column::Path.eq(normalized.clone()))
                .one(&txn)
                .await
                .context(error::DbGetSnafu)?
                .is_some();
            if exists {
                Err(error::Error::AddonFolderAlreadyExists {
                    path: normalized.clone(),
                })?;
            }

            let active = AddonFolders::ActiveModel {
                id: ActiveValue::NotSet,
                label: ActiveValue::Set(label),
                path: ActiveValue::Set(normalized),
                is_default: ActiveValue::Set(0),
                created_at: ActiveValue::Set(chrono::Utc::now().to_rfc3339()),
            };
            let result = active.insert(&txn).await.context(error::DbPutSnafu)?;
            txn.commit().await.context(error::DbPutSnafu)?;
            service.invalidate_folder_cache();
            Ok(result.id)
        }
    }

    /// Set the default addon folder by ID. Does not change the active folder
    /// selection (see [`set_active_addon_folder`](Self::set_active_addon_folder)).
    pub async fn set_default_addon_folder(&self, id: i64) -> Result<()> {
        let service = self.clone();
        {
            let txn = service.db.begin().await.context(error::DbPutSnafu)?;
            AddonFolders::Entity::find_by_id(id)
                .one(&txn)
                .await
                .context(error::DbGetSnafu)?
                .context(error::AddonFolderNotFoundSnafu { id })?;

            AddonFolders::Entity::update_many()
                .col_expr(
                    AddonFolders::Column::IsDefault,
                    Expr::value(Value::Int(Some(0))),
                )
                .exec(&txn)
                .await
                .context(error::DbPutSnafu)?;

            AddonFolders::Entity::update(AddonFolders::ActiveModel {
                id: ActiveValue::Set(id),
                is_default: ActiveValue::Set(1),
                ..Default::default()
            })
            .exec(&txn)
            .await
            .context(error::DbPutSnafu)?;
            txn.commit().await.context(error::DbPutSnafu)?;

            service.invalidate_folder_cache();
            // Refresh the cache: with no explicit active folder, the default
            // determines the active path.
            let _ = service.get_active_addon_dir().await;

            Ok(())
        }
    }

    /// Point the currently active addon folder at `path`.
    /// Used by onboarding and settings when the user picks a new game folder.
    /// The caller updates `config.addon_dir` once this succeeds.
    pub async fn update_active_folder_path(&self, path: PathBuf) -> Result<()> {
        let service = self.clone();
        {
            let active_id = service.active_folder_id_required().await?;
            let normalized = path
                .canonicalize()
                .unwrap_or(path)
                .to_string_lossy()
                .to_string();

            let txn = service.db.begin().await.context(error::DbPutSnafu)?;

            // Reject a path that belongs to a different folder entry.
            if let Some(other) = AddonFolders::Entity::find()
                .filter(AddonFolders::Column::Path.eq(normalized.clone()))
                .one(&txn)
                .await
                .context(error::DbGetSnafu)?
                && other.id != active_id
            {
                Err(error::Error::AddonFolderAlreadyExists {
                    path: normalized.clone(),
                })?;
            }

            let folder = AddonFolders::Entity::find_by_id(active_id)
                .one(&txn)
                .await
                .context(error::DbGetSnafu)?
                .context(error::AddonFolderNotFoundSnafu { id: active_id })?;
            let mut active: AddonFolders::ActiveModel = folder.into_active_model();
            active.path = ActiveValue::Set(normalized);
            active.update(&txn).await.context(error::DbPutSnafu)?;
            txn.commit().await.context(error::DbPutSnafu)?;

            service.invalidate_folder_cache();
            let _ = service.get_active_addon_dir().await;
            Ok(())
        }
    }

    /// Remove an addon folder. Fails if it's the default or has associated addons.
    pub async fn remove_addon_folder(&self, id: i64) -> Result<()> {
        let service = self.clone();
        {
            let txn = service.db.begin().await.context(error::DbPutSnafu)?;

            let folder = AddonFolders::Entity::find_by_id(id)
                .one(&txn)
                .await
                .context(error::DbGetSnafu)?
                .context(error::AddonFolderNotFoundSnafu { id })?;

            if folder.is_default == 1 {
                Err(error::Error::AddonFolderIsDefault {
                    label: folder.label.clone(),
                })?;
            }

            let local_count = LocalAddon::Entity::find()
                .filter(LocalAddon::Column::AddonFolderId.eq(Some(id)))
                .count(&txn)
                .await
                .context(error::DbGetSnafu)?;

            let git_count = GitAddon::Entity::find()
                .filter(GitAddon::Column::AddonFolderId.eq(Some(id)))
                .count(&txn)
                .await
                .context(error::DbGetSnafu)?;

            let installed_count = InstalledAddon::Entity::find()
                .filter(InstalledAddon::Column::AddonFolderId.eq(id))
                .count(&txn)
                .await
                .context(error::DbGetSnafu)?;

            let total_count = local_count + git_count + installed_count;
            if total_count > 0 {
                Err(error::Error::AddonFolderHasAddons {
                    label: folder.label.clone(),
                    count: total_count,
                })?;
            }

            folder.delete(&txn).await.context(error::DbDeleteSnafu)?;
            txn.commit().await.context(error::DbPutSnafu)?;

            service.invalidate_folder_cache();
            // Refresh the cache in case the removed folder was active.
            let _ = service.get_active_addon_dir().await;

            Ok(())
        }
    }
}
