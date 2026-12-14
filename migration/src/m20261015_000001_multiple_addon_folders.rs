use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::{ConnectionTrait, DatabaseBackend, Statement};
use std::fs;
use std::path::PathBuf;

#[derive(DeriveMigrationName)]
pub struct Migration;

/// Canonical names for the addon_folders table and its columns.
#[derive(DeriveIden)]
enum AddonFolders {
    Table,
    Id,
    Label,
    Path,
    IsDefault,
    CreatedAt,
}

/// Column name used across local_addon, git_addon, and installed_addon.
const ADDON_FOLDER_ID: &str = "addon_folder_id";

/// Config file constants (mirrored from core/src/config.rs).
const EAM_DATA_DIR: &str = "eso-addons";
const EAM_CONF: &str = "config.json";

/// Read the `addon_dir` value from the JSON config file, falling back to `None`.
fn read_config_addon_dir() -> Option<PathBuf> {
    let config_dir = dirs::config_dir()?.join(EAM_DATA_DIR);
    let config_path = config_dir.join(EAM_CONF);
    let Ok(content) = fs::read_to_string(&config_path) else {
        return None;
    };
    let json: serde_json::Value = serde_json::from_str(&content).ok()?;
    json.get("addon_dir")?.as_str().map(PathBuf::from)
}

/// Fetch the id of the seeded default folder. Never assumes it is 1: the
/// table may already contain rows on an upgraded database.
async fn seeded_folder_id(db: &impl ConnectionTrait) -> Result<i64, DbErr> {
    let row = db
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Sqlite,
            "SELECT id FROM addon_folders ORDER BY is_default DESC, id ASC LIMIT 1",
        ))
        .await?
        .ok_or_else(|| DbErr::Custom("addon_folders is empty after seeding".to_string()))?;
    row.try_get("", "id")
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // 1. Create addon_folders table. `created_at` uses a real SQL default
        //    instead of the literal string 'CURRENT_TIMESTAMP'.
        manager
            .create_table(
                Table::create()
                    .table(AddonFolders::Table)
                    .if_not_exists()
                    .col(
                        ColumnDef::new(AddonFolders::Id)
                            .integer()
                            .not_null()
                            .auto_increment()
                            .primary_key(),
                    )
                    .col(ColumnDef::new(AddonFolders::Label).string().not_null())
                    .col(
                        ColumnDef::new(AddonFolders::Path)
                            .string()
                            .not_null()
                            .unique_key(),
                    )
                    .col(
                        ColumnDef::new(AddonFolders::IsDefault)
                            .integer()
                            .not_null()
                            .default(0),
                    )
                    .col(
                        ColumnDef::new(AddonFolders::CreatedAt)
                            .string()
                            .not_null()
                            .default(Expr::current_timestamp()),
                    )
                    .to_owned(),
            )
            .await?;

        let db = manager.get_connection();

        // 2. Seed a default folder from the config's addon_dir (label "Live").
        //    Canonicalize when possible so later duplicate checks match the
        //    paths stored by `AddonService::add_addon_folder`.
        let seed_path = read_config_addon_dir()
            .filter(|p| !p.as_os_str().is_empty())
            .map(|p| p.canonicalize().unwrap_or(p))
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default();
        db.execute_raw(Statement::from_string(
            DatabaseBackend::Sqlite,
            format!(
                r#"INSERT INTO "addon_folders" (label, "path", is_default) VALUES ('Live', '{escaped}', 1)"#,
                escaped = seed_path.replace('\'', "''"),
            ),
        ))
        .await?;
        let folder_id = seeded_folder_id(db).await?;

        // 3. Add nullable addon_folder_id to git_addon. No DEFAULT: new rows
        //    must state their folder explicitly instead of being silently
        //    attributed to folder 1.
        db.execute_raw(Statement::from_string(
            DatabaseBackend::Sqlite,
            format!("ALTER TABLE git_addon ADD COLUMN {ADDON_FOLDER_ID} INTEGER"),
        ))
        .await?;
        db.execute_raw(Statement::from_string(
            DatabaseBackend::Sqlite,
            format!("UPDATE git_addon SET {ADDON_FOLDER_ID} = {folder_id}"),
        ))
        .await?;

        // 4. local_addon: the original schema has a global UNIQUE on
        //    `directory`, which rejects the same addon installed in two
        //    folders. Rebuild the table and scope the constraint to
        //    (directory, addon_folder_id).
        //    Preserve installed_local_addon rows in case FK enforcement is on
        //    and dropping the parent cascades.
        db.execute_raw(Statement::from_string(
            DatabaseBackend::Sqlite,
            "CREATE TEMP TABLE installed_local_addon_backup AS SELECT * FROM installed_local_addon",
        ))
        .await?;
        db.execute_raw(Statement::from_string(
            DatabaseBackend::Sqlite,
            format!(
                r#"CREATE TABLE local_addon_new (
                    id INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
                    directory VARCHAR NOT NULL,
                    title VARCHAR NOT NULL,
                    author VARCHAR,
                    version VARCHAR,
                    add_on_version INTEGER,
                    description VARCHAR,
                    {ADDON_FOLDER_ID} INTEGER
                )"#
            ),
        ))
        .await?;
        db.execute_raw(Statement::from_string(
            DatabaseBackend::Sqlite,
            format!(
                "INSERT INTO local_addon_new \
                 (id, directory, title, author, version, add_on_version, description, {ADDON_FOLDER_ID}) \
                 SELECT id, directory, title, author, version, add_on_version, description, {folder_id} \
                 FROM local_addon"
            ),
        ))
        .await?;
        db.execute_raw(Statement::from_string(
            DatabaseBackend::Sqlite,
            "DROP TABLE local_addon",
        ))
        .await?;
        db.execute_raw(Statement::from_string(
            DatabaseBackend::Sqlite,
            "ALTER TABLE local_addon_new RENAME TO local_addon",
        ))
        .await?;
        db.execute_raw(Statement::from_string(
            DatabaseBackend::Sqlite,
            format!(
                "CREATE UNIQUE INDEX idx_local_addon_dir_folder \
                 ON local_addon (directory, {ADDON_FOLDER_ID})"
            ),
        ))
        .await?;
        db.execute_raw(Statement::from_string(
            DatabaseBackend::Sqlite,
            "INSERT OR REPLACE INTO installed_local_addon \
             SELECT * FROM installed_local_addon_backup",
        ))
        .await?;
        db.execute_raw(Statement::from_string(
            DatabaseBackend::Sqlite,
            "DROP TABLE installed_local_addon_backup",
        ))
        .await?;

        // 5. installed_addon needs addon_folder_id in its primary key so the
        //    same addon can be tracked in more than one folder. SQLite cannot
        //    alter a primary key, so rebuild the table.
        db.execute_raw(Statement::from_string(
            DatabaseBackend::Sqlite,
            format!(
                r#"CREATE TABLE installed_addon_new (
                    addon_id INTEGER NOT NULL,
                    {ADDON_FOLDER_ID} INTEGER NOT NULL,
                    version VARCHAR NOT NULL,
                    date VARCHAR NOT NULL,
                    PRIMARY KEY (addon_id, {ADDON_FOLDER_ID}),
                    CONSTRAINT FK_installed_addon FOREIGN KEY (addon_id)
                        REFERENCES addon (id) ON DELETE NO ACTION ON UPDATE NO ACTION
                )"#
            ),
        ))
        .await?;
        db.execute_raw(Statement::from_string(
            DatabaseBackend::Sqlite,
            format!(
                "INSERT INTO installed_addon_new (addon_id, {ADDON_FOLDER_ID}, version, date) \
                 SELECT addon_id, {folder_id}, version, date FROM installed_addon"
            ),
        ))
        .await?;
        db.execute_raw(Statement::from_string(
            DatabaseBackend::Sqlite,
            "DROP TABLE installed_addon",
        ))
        .await?;
        db.execute_raw(Statement::from_string(
            DatabaseBackend::Sqlite,
            "ALTER TABLE installed_addon_new RENAME TO installed_addon",
        ))
        .await?;

        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();

        // Restore installed_addon to its original addon_id primary key.
        // Keep one row per addon (prefer the highest folder id).
        db.execute_raw(Statement::from_string(
            DatabaseBackend::Sqlite,
            r#"CREATE TABLE installed_addon_old (
                addon_id INTEGER NOT NULL PRIMARY KEY,
                version VARCHAR NOT NULL,
                date VARCHAR NOT NULL,
                CONSTRAINT FK_installed_addon FOREIGN KEY (addon_id)
                    REFERENCES addon (id) ON DELETE NO ACTION ON UPDATE NO ACTION
            )"#,
        ))
        .await?;
        db.execute_raw(Statement::from_string(
            DatabaseBackend::Sqlite,
            r#"INSERT INTO installed_addon_old (addon_id, version, date)
               SELECT addon_id, version, date FROM installed_addon i
               WHERE rowid = (
                   SELECT rowid FROM installed_addon j
                   WHERE j.addon_id = i.addon_id
                   ORDER BY j.addon_folder_id DESC LIMIT 1
               )"#,
        ))
        .await?;
        db.execute_raw(Statement::from_string(
            DatabaseBackend::Sqlite,
            "DROP TABLE installed_addon",
        ))
        .await?;
        db.execute_raw(Statement::from_string(
            DatabaseBackend::Sqlite,
            "ALTER TABLE installed_addon_old RENAME TO installed_addon",
        ))
        .await?;

        // Drop addon_folder_id from local_addon and git_addon. Requires
        // SQLite >= 3.35; failing here is preferable to silently rebuilding
        // the table without its constraints.
        db.execute_raw(Statement::from_string(
            DatabaseBackend::Sqlite,
            "DROP INDEX IF EXISTS idx_local_addon_dir_folder",
        ))
        .await?;
        for table in &["local_addon", "git_addon"] {
            db.execute_raw(Statement::from_string(
                DatabaseBackend::Sqlite,
                format!("ALTER TABLE {table} DROP COLUMN {ADDON_FOLDER_ID}"),
            ))
            .await?;
        }
        // Restore the original global UNIQUE on local_addon.directory.
        db.execute_raw(Statement::from_string(
            DatabaseBackend::Sqlite,
            "CREATE UNIQUE INDEX idx_local_addon_directory ON local_addon (directory)",
        ))
        .await?;

        manager
            .drop_table(Table::drop().table(AddonFolders::Table).to_owned())
            .await?;

        Ok(())
    }
}
