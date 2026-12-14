use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::{ConnectionTrait, DatabaseBackend, Statement};

#[derive(DeriveMigrationName)]
pub struct Migration;

/// Remove rows that reference missing parents. SQLite did not enforce foreign
/// keys before this release, so uninstalls and manual edits could leave
/// orphans behind; `PRAGMA foreign_keys = ON` is enabled from now on and the
/// schema's constraints must start from a clean state.
#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();

        let cleanup = [
            // Installation state whose addon rows no longer exist.
            "DELETE FROM installed_local_addon \
             WHERE local_addon_id NOT IN (SELECT id FROM local_addon)",
            "DELETE FROM installed_git_addon \
             WHERE git_addon_id NOT IN (SELECT id FROM git_addon)",
            "DELETE FROM installed_addon \
             WHERE addon_id NOT IN (SELECT id FROM addon)",
            // Child metadata whose addon rows no longer exist.
            "DELETE FROM addon_dir \
             WHERE addon_id NOT IN (SELECT id FROM addon)",
            "DELETE FROM addon_dependency \
             WHERE addon_id NOT IN (SELECT id FROM addon)",
            "DELETE FROM addon_detail \
             WHERE id NOT IN (SELECT id FROM addon)",
            "DELETE FROM addon_image \
             WHERE addon_id NOT IN (SELECT id FROM addon)",
            "DELETE FROM game_compatibility \
             WHERE addon_id NOT IN (SELECT id FROM addon)",
            // Manual overrides pointing at a vanished addon become unresolved
            // rather than dangling.
            "UPDATE manual_dependency SET satisfied_by = NULL \
             WHERE satisfied_by IS NOT NULL \
               AND satisfied_by NOT IN (SELECT id FROM addon)",
        ];
        for sql in cleanup {
            db.execute_raw(Statement::from_string(DatabaseBackend::Sqlite, sql))
                .await?;
        }

        // Re-point folder references at the default folder when the folder
        // they referenced no longer exists.
        for table in ["installed_addon", "local_addon", "git_addon"] {
            db.execute_raw(Statement::from_string(
                DatabaseBackend::Sqlite,
                format!(
                    "UPDATE {table} \
                     SET addon_folder_id = \
                         (SELECT id FROM addon_folders ORDER BY is_default DESC, id ASC LIMIT 1) \
                     WHERE addon_folder_id IS NOT NULL \
                       AND addon_folder_id NOT IN (SELECT id FROM addon_folders) \
                       AND EXISTS (SELECT 1 FROM addon_folders)"
                ),
            ))
            .await?;
        }

        Ok(())
    }

    async fn down(&self, _manager: &SchemaManager) -> Result<(), DbErr> {
        // Deleted orphan rows cannot be reconstructed.
        Ok(())
    }
}
