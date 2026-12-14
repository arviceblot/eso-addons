use super::*;
use sea_orm::FromQueryResult;
use serde::{Deserialize, Serialize};

#[derive(FromQueryResult, Clone, Default, Debug, Serialize, Deserialize)]
/// Backup type of InstalledAddon without version numbers (so all can be updated on backup restore)
pub struct BackupInstalledAddon {
    pub addon_id: i64,
    pub date: String,
    /// Folder the addon was installed in. Missing in backups created before
    /// multi-folder support; those entries restore into the active folder.
    #[serde(default)]
    pub addon_folder_id: Option<i64>,
}

#[derive(FromQueryResult, Clone, Default, Debug, Serialize, Deserialize)]
pub struct BackupManualDependency {
    pub addon_dir: String,
    pub satisfied_by: Option<i64>,
    pub ignore: Option<bool>,
    /// Folder the override belongs to; see [`BackupInstalledAddon`].
    #[serde(default)]
    pub addon_folder_id: Option<i64>,
}

#[derive(Serialize, Deserialize)]
pub struct BackupData {
    pub installed_addons: Vec<BackupInstalledAddon>,
    pub manual_dependencies: Vec<BackupManualDependency>,
}

impl AddonService {
    /// Backup installed addon data to file
    pub async fn backup_data(&self, file: PathBuf) -> Result<()> {
        let installed_addons = InstalledAddon::Entity::find()
            .column(InstalledAddon::Column::AddonId)
            .column(InstalledAddon::Column::Date)
            .column(InstalledAddon::Column::AddonFolderId)
            .into_model::<BackupInstalledAddon>()
            .all(&self.db)
            .await
            .context(error::DbGetSnafu)?;
        let manual_deps = ManualDependency::Entity::find()
            .into_model::<BackupManualDependency>()
            .all(&self.db)
            .await
            .context(error::DbGetSnafu)?;
        let backup_data = BackupData {
            installed_addons,
            manual_dependencies: manual_deps,
        };

        let file = File::create(&file).context(error::IoSnafu { path: &file })?;
        serde_json::to_writer(file, &backup_data).context(error::JsonSerializeSnafu)?;
        Ok(())
    }

    /// Restore backed up data from file to database.
    ///
    /// Entries carry the folder they belong to; backups made before
    /// multi-folder support (and folders unknown on this machine) restore
    /// into the active folder. Every affected folder is replaced inside one
    /// transaction.
    pub async fn restore_backup(&self, file: PathBuf) -> Result<()> {
        let service = self.clone();
        {
            let active_folder = service.active_folder_id_required().await?;
            let mut f = File::open(&file).context(error::IoSnafu { path: &file })?;
            let mut buf = String::new();
            f.read_to_string(&mut buf)
                .context(error::IoSnafu { path: &file })?;

            let data: BackupData =
                serde_json::from_str(&buf).context(error::JsonDeserializeSnafu)?;

            let db = service.db.clone();
            let txn = db.begin().await.context(error::DbPutSnafu)?;

            let valid_folders: HashSet<i64> = AddonFolders::Entity::find()
                .all(&txn)
                .await
                .context(error::DbGetSnafu)?
                .into_iter()
                .map(|folder| folder.id)
                .collect();
            let resolve_folder = |folder: Option<i64>| -> i64 {
                folder
                    .filter(|id| valid_folders.contains(id))
                    .unwrap_or(active_folder)
            };

            // Restore installed addons.
            // Addons may have been removed from the site since the backup was created,
            // so we only insert entries whose addon_id still exists in the addon table.
            if !data.installed_addons.is_empty() {
                let backup_ids: Vec<i64> =
                    data.installed_addons.iter().map(|a| a.addon_id).collect();

                // Batch-check which backup IDs still exist in the addon table
                let existing_ids: HashSet<i64> = DbAddon::Entity::find()
                    .filter(DbAddon::Column::Id.is_in(backup_ids.clone()))
                    .all(&txn)
                    .await
                    .context(error::DbGetSnafu)?
                    .into_iter()
                    .map(|a| a.id)
                    .collect();

                // Report addon IDs from the backup that no longer exist
                let missing_ids: Vec<i64> = backup_ids
                    .iter()
                    .copied()
                    .filter(|id| !existing_ids.contains(id))
                    .collect();
                if !missing_ids.is_empty() {
                    warn!(
                        "Backup contains {} installed addon ID(s) that no longer exist in the addon table: {:?}",
                        missing_ids.len(),
                        missing_ids
                    );
                }

                // Group by folder so each folder is replaced exactly once.
                let mut by_folder: HashMap<i64, Vec<InstalledAddon::ActiveModel>> = HashMap::new();
                for entry in data.installed_addons {
                    if !existing_ids.contains(&entry.addon_id) {
                        continue;
                    }
                    let folder = resolve_folder(entry.addon_folder_id);
                    by_folder
                        .entry(folder)
                        .or_default()
                        .push(InstalledAddon::ActiveModel {
                            addon_id: ActiveValue::Set(entry.addon_id),
                            version: ActiveValue::Set("0".to_owned()),
                            date: ActiveValue::Set(entry.date),
                            addon_folder_id: ActiveValue::Set(folder),
                        });
                }

                for (folder, inserts) in by_folder {
                    InstalledAddon::Entity::delete_many()
                        .filter(InstalledAddon::Column::AddonFolderId.eq(folder))
                        .exec(&txn)
                        .await
                        .context(error::DbPutSnafu)?;
                    for chunk in inserts.chunks(INSERT_CHUNK) {
                        InstalledAddon::Entity::insert_many(chunk.to_vec())
                            .exec(&txn)
                            .await
                            .context(error::DbPutSnafu)?;
                    }
                }
            }

            if !data.manual_dependencies.is_empty() {
                // Batch-check which satisfied_by IDs still exist in the addon table
                let satisfied_by_ids: Vec<i64> = data
                    .manual_dependencies
                    .iter()
                    .filter_map(|x| x.satisfied_by)
                    .collect();

                let existing_ids: HashSet<i64> = DbAddon::Entity::find()
                    .filter(DbAddon::Column::Id.is_in(satisfied_by_ids.clone()))
                    .all(&txn)
                    .await
                    .context(error::DbGetSnafu)?
                    .into_iter()
                    .map(|a| a.id)
                    .collect();

                // Report satisfied_by IDs from the backup that no longer exist
                let missing_ids: Vec<i64> = satisfied_by_ids
                    .iter()
                    .copied()
                    .filter(|id| !existing_ids.contains(id))
                    .collect();
                if !missing_ids.is_empty() {
                    warn!(
                        "Backup contains {} manual dependency satisfied_by ID(s) that no longer exist in the addon table: {:?}",
                        missing_ids.len(),
                        missing_ids
                    );
                }

                // Insert only entries whose referenced addon still exists.
                // Entries with no satisfied_by or marked as ignored always pass.
                let mut by_folder: HashMap<i64, Vec<ManualDependency::ActiveModel>> =
                    HashMap::new();
                for entry in data.manual_dependencies {
                    if !entry.ignore.unwrap_or(false)
                        && let Some(satisfied_by) = entry.satisfied_by
                        && !existing_ids.contains(&satisfied_by)
                    {
                        continue;
                    }
                    let folder = resolve_folder(entry.addon_folder_id);
                    by_folder
                        .entry(folder)
                        .or_default()
                        .push(ManualDependency::ActiveModel {
                            addon_dir: ActiveValue::Set(entry.addon_dir),
                            addon_folder_id: ActiveValue::Set(folder),
                            satisfied_by: ActiveValue::Set(entry.satisfied_by),
                            ignore: ActiveValue::Set(entry.ignore),
                        });
                }

                for (folder, inserts) in by_folder {
                    ManualDependency::Entity::delete_many()
                        .filter(ManualDependency::Column::AddonFolderId.eq(folder))
                        .exec(&txn)
                        .await
                        .context(error::DbPutSnafu)?;
                    for chunk in inserts.chunks(INSERT_CHUNK) {
                        ManualDependency::Entity::insert_many(chunk.to_vec())
                            .exec(&txn)
                            .await
                            .context(error::DbPutSnafu)?;
                    }
                }
            }

            txn.commit().await.context(error::DbPutSnafu)?;
            Ok(())
        }
    }
}
