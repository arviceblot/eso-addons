use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::{ConnectionTrait, DatabaseBackend, Statement, TransactionTrait};

#[derive(DeriveMigrationName)]
pub struct Migration;

/// Fallback folder for rows that have no folder yet.
const DEFAULT_FOLDER: &str =
    "(SELECT id FROM addon_folders ORDER BY is_default DESC, id ASC LIMIT 1)";

async fn exec(db: &impl ConnectionTrait, sql: &str) -> Result<(), DbErr> {
    db.execute_raw(Statement::from_string(
        DatabaseBackend::Sqlite,
        sql.to_string(),
    ))
    .await?;
    Ok(())
}

async fn assert_no_fk_violations(db: &impl ConnectionTrait) -> Result<(), DbErr> {
    let rows = db
        .query_all_raw(Statement::from_string(
            DatabaseBackend::Sqlite,
            "PRAGMA foreign_key_check",
        ))
        .await?;
    if rows.is_empty() {
        Ok(())
    } else {
        Err(DbErr::Custom(format!(
            "{} foreign key violation(s) after multi-folder migration",
            rows.len()
        )))
    }
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        // SQLite's documented table-rebuild procedure: constraints are off
        // while tables are copied, then re-enabled after the transaction.
        exec(db, "PRAGMA foreign_keys = OFF").await?;
        let txn = db.begin().await?;

        // --- git_repo: scope a repository row to an addon folder -----------
        exec(
            &txn,
            r#"CREATE TABLE git_repo_new (
                id INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
                url VARCHAR NOT NULL,
                branch VARCHAR NOT NULL DEFAULT 'main',
                path VARCHAR NOT NULL,
                last_updated VARCHAR,
                created_at VARCHAR NOT NULL DEFAULT CURRENT_TIMESTAMP,
                addon_folder_id INTEGER NOT NULL,
                CONSTRAINT FK_git_repo_folder FOREIGN KEY (addon_folder_id)
                    REFERENCES addon_folders (id) ON DELETE CASCADE ON UPDATE NO ACTION
            )"#,
        )
        .await?;
        exec(
            &txn,
            &format!(
                r#"INSERT INTO git_repo_new
                   (id, url, branch, path, last_updated, created_at, addon_folder_id)
                   SELECT r.id, r.url, r.branch, r.path, r.last_updated, r.created_at,
                       COALESCE(
                           (SELECT MIN(ga.addon_folder_id) FROM git_addon ga
                            WHERE ga.git_repo_id = r.id AND ga.addon_folder_id IS NOT NULL),
                           {DEFAULT_FOLDER})
                   FROM git_repo r"#
            ),
        )
        .await?;
        // A repo that was scanned from more than one folder keeps its original
        // row for the first folder and gets a clone for every other folder.
        exec(
            &txn,
            r#"INSERT INTO git_repo_new
               (url, branch, path, last_updated, created_at, addon_folder_id)
               SELECT DISTINCT r.url, r.branch, r.path, r.last_updated, r.created_at,
                   ga.addon_folder_id
               FROM git_addon ga
               JOIN git_repo r ON r.id = ga.git_repo_id
               WHERE ga.addon_folder_id IS NOT NULL
                 AND ga.addon_folder_id !=
                     (SELECT r2.addon_folder_id FROM git_repo_new r2 WHERE r2.id = r.id)
                 AND NOT EXISTS (
                     SELECT 1 FROM git_repo_new r2
                     WHERE r2.url = r.url
                       AND r2.addon_folder_id = ga.addon_folder_id)"#,
        )
        .await?;
        exec(&txn, "DROP TABLE git_repo").await?;
        exec(&txn, "ALTER TABLE git_repo_new RENAME TO git_repo").await?;
        // Point each addon at the repository row for its own folder.
        exec(
            &txn,
            r#"UPDATE git_addon
               SET git_repo_id = COALESCE(
                   (SELECT r2.id FROM git_repo r2
                    WHERE r2.url =
                        (SELECT r1.url FROM git_repo r1 WHERE r1.id = git_addon.git_repo_id)
                      AND r2.addon_folder_id = git_addon.addon_folder_id),
                   git_repo_id)
               WHERE addon_folder_id IS NOT NULL"#,
        )
        .await?;

        // --- git_addon: folder FK ------------------------------------------
        exec(
            &txn,
            r#"CREATE TABLE git_addon_new (
                id INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
                git_repo_id INTEGER NOT NULL,
                directory VARCHAR NOT NULL,
                title VARCHAR NOT NULL,
                author VARCHAR,
                version VARCHAR,
                add_on_version INTEGER,
                description VARCHAR,
                remote_version VARCHAR,
                remote_add_on_version INTEGER,
                addon_folder_id INTEGER,
                CONSTRAINT FK_git_addon_repo FOREIGN KEY (git_repo_id)
                    REFERENCES git_repo (id) ON DELETE CASCADE ON UPDATE NO ACTION,
                CONSTRAINT FK_git_addon_folder FOREIGN KEY (addon_folder_id)
                    REFERENCES addon_folders (id) ON DELETE CASCADE ON UPDATE NO ACTION
            )"#,
        )
        .await?;
        exec(
            &txn,
            &format!(
                r#"INSERT INTO git_addon_new
                   (id, git_repo_id, directory, title, author, version, add_on_version,
                    description, remote_version, remote_add_on_version, addon_folder_id)
                   SELECT id, git_repo_id, directory, title, author, version, add_on_version,
                       description, remote_version, remote_add_on_version,
                       COALESCE(addon_folder_id, {DEFAULT_FOLDER})
                   FROM git_addon"#
            ),
        )
        .await?;
        exec(&txn, "DROP TABLE git_addon").await?;
        exec(&txn, "ALTER TABLE git_addon_new RENAME TO git_addon").await?;
        exec(
            &txn,
            "CREATE UNIQUE INDEX idx_git_addon_repo_dir ON git_addon (git_repo_id, directory)",
        )
        .await?;

        // --- local_addon: folder FK ----------------------------------------
        exec(
            &txn,
            r#"CREATE TABLE local_addon_new (
                id INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
                directory VARCHAR NOT NULL,
                title VARCHAR NOT NULL,
                author VARCHAR,
                version VARCHAR,
                add_on_version INTEGER,
                description VARCHAR,
                addon_folder_id INTEGER,
                CONSTRAINT FK_local_addon_folder FOREIGN KEY (addon_folder_id)
                    REFERENCES addon_folders (id) ON DELETE CASCADE ON UPDATE NO ACTION
            )"#,
        )
        .await?;
        exec(
            &txn,
            &format!(
                r#"INSERT INTO local_addon_new
                   (id, directory, title, author, version, add_on_version, description,
                    addon_folder_id)
                   SELECT id, directory, title, author, version, add_on_version, description,
                       COALESCE(addon_folder_id, {DEFAULT_FOLDER})
                   FROM local_addon"#
            ),
        )
        .await?;
        exec(&txn, "DROP TABLE local_addon").await?;
        exec(&txn, "ALTER TABLE local_addon_new RENAME TO local_addon").await?;
        exec(
            &txn,
            "CREATE UNIQUE INDEX idx_local_addon_dir_folder \
             ON local_addon (directory, addon_folder_id)",
        )
        .await?;

        // --- installed_addon: folder FK ------------------------------------
        exec(
            &txn,
            r#"CREATE TABLE installed_addon_new (
                addon_id INTEGER NOT NULL,
                addon_folder_id INTEGER NOT NULL,
                version VARCHAR NOT NULL,
                date VARCHAR NOT NULL,
                PRIMARY KEY (addon_id, addon_folder_id),
                CONSTRAINT FK_installed_addon FOREIGN KEY (addon_id)
                    REFERENCES addon (id) ON DELETE NO ACTION ON UPDATE NO ACTION,
                CONSTRAINT FK_installed_addon_folder FOREIGN KEY (addon_folder_id)
                    REFERENCES addon_folders (id) ON DELETE CASCADE ON UPDATE NO ACTION
            )"#,
        )
        .await?;
        exec(
            &txn,
            "INSERT INTO installed_addon_new (addon_id, addon_folder_id, version, date) \
             SELECT addon_id, addon_folder_id, version, date FROM installed_addon",
        )
        .await?;
        exec(&txn, "DROP TABLE installed_addon").await?;
        exec(
            &txn,
            "ALTER TABLE installed_addon_new RENAME TO installed_addon",
        )
        .await?;

        // --- manual_dependency: folder-scoped primary key ------------------
        exec(
            &txn,
            r#"CREATE TABLE manual_dependency_new (
                addon_dir VARCHAR NOT NULL,
                addon_folder_id INTEGER NOT NULL,
                satisfied_by INTEGER,
                ignore BOOLEAN,
                PRIMARY KEY (addon_dir, addon_folder_id),
                CONSTRAINT FK_manual_dependency_addon FOREIGN KEY (satisfied_by)
                    REFERENCES addon (id) ON DELETE NO ACTION ON UPDATE NO ACTION,
                CONSTRAINT FK_manual_dependency_folder FOREIGN KEY (addon_folder_id)
                    REFERENCES addon_folders (id) ON DELETE CASCADE ON UPDATE NO ACTION
            )"#,
        )
        .await?;
        exec(
            &txn,
            &format!(
                r#"INSERT INTO manual_dependency_new
                   (addon_dir, addon_folder_id, satisfied_by, ignore)
                   SELECT addon_dir, {DEFAULT_FOLDER}, satisfied_by, ignore
                   FROM manual_dependency"#
            ),
        )
        .await?;
        exec(&txn, "DROP TABLE manual_dependency").await?;
        exec(
            &txn,
            "ALTER TABLE manual_dependency_new RENAME TO manual_dependency",
        )
        .await?;

        // --- lookup indexes ------------------------------------------------
        for sql in [
            "CREATE UNIQUE INDEX idx_git_repo_url_folder ON git_repo (url, addon_folder_id)",
            "CREATE INDEX idx_installed_addon_folder ON installed_addon (addon_folder_id)",
            "CREATE INDEX idx_local_addon_folder ON local_addon (addon_folder_id)",
            "CREATE INDEX idx_git_addon_folder ON git_addon (addon_folder_id)",
            "CREATE INDEX idx_addon_dir_dir ON addon_dir (dir)",
            "CREATE INDEX idx_addon_dependency_dep_dir ON addon_dependency (dependency_dir)",
            "CREATE INDEX idx_addon_author ON addon (author_name)",
        ] {
            exec(&txn, sql).await?;
        }

        assert_no_fk_violations(&txn).await?;
        txn.commit().await?;
        exec(db, "PRAGMA foreign_keys = ON").await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        exec(db, "PRAGMA foreign_keys = OFF").await?;
        let txn = db.begin().await?;

        for sql in [
            "DROP INDEX IF EXISTS idx_git_repo_url_folder",
            "DROP INDEX IF EXISTS idx_installed_addon_folder",
            "DROP INDEX IF EXISTS idx_local_addon_folder",
            "DROP INDEX IF EXISTS idx_git_addon_folder",
            "DROP INDEX IF EXISTS idx_addon_dir_dir",
            "DROP INDEX IF EXISTS idx_addon_dependency_dep_dir",
            "DROP INDEX IF EXISTS idx_addon_author",
        ] {
            exec(&txn, sql).await?;
        }

        // Collapse repositories back to one row per URL and remap their addons.
        exec(
            &txn,
            r#"UPDATE git_addon
               SET git_repo_id = (
                   SELECT MIN(r2.id) FROM git_repo r2
                   WHERE r2.url =
                       (SELECT r1.url FROM git_repo r1 WHERE r1.id = git_addon.git_repo_id))"#,
        )
        .await?;
        exec(
            &txn,
            "DELETE FROM git_addon WHERE id NOT IN \
             (SELECT MIN(id) FROM git_addon GROUP BY git_repo_id, directory)",
        )
        .await?;
        exec(
            &txn,
            "DELETE FROM installed_git_addon \
             WHERE git_addon_id NOT IN (SELECT id FROM git_addon)",
        )
        .await?;

        // --- git_addon: drop the folder FK ---------------------------------
        exec(
            &txn,
            r#"CREATE TABLE git_addon_old (
                id INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
                git_repo_id INTEGER NOT NULL,
                directory VARCHAR NOT NULL,
                title VARCHAR NOT NULL,
                author VARCHAR,
                version VARCHAR,
                add_on_version INTEGER,
                description VARCHAR,
                remote_version VARCHAR,
                remote_add_on_version INTEGER,
                addon_folder_id INTEGER,
                CONSTRAINT FK_git_addon_repo FOREIGN KEY (git_repo_id)
                    REFERENCES git_repo (id) ON DELETE CASCADE ON UPDATE NO ACTION
            )"#,
        )
        .await?;
        exec(
            &txn,
            "INSERT INTO git_addon_old \
             SELECT id, git_repo_id, directory, title, author, version, add_on_version, \
                    description, remote_version, remote_add_on_version, addon_folder_id \
             FROM git_addon",
        )
        .await?;
        exec(&txn, "DROP TABLE git_addon").await?;
        exec(&txn, "ALTER TABLE git_addon_old RENAME TO git_addon").await?;
        exec(
            &txn,
            "CREATE UNIQUE INDEX idx_git_addon_repo_dir ON git_addon (git_repo_id, directory)",
        )
        .await?;

        // --- git_repo: back to a global unique URL -------------------------
        exec(
            &txn,
            r#"CREATE TABLE git_repo_old (
                id INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
                url VARCHAR NOT NULL UNIQUE,
                branch VARCHAR NOT NULL DEFAULT 'main',
                path VARCHAR NOT NULL,
                last_updated VARCHAR,
                created_at VARCHAR NOT NULL DEFAULT CURRENT_TIMESTAMP
            )"#,
        )
        .await?;
        exec(
            &txn,
            "INSERT INTO git_repo_old (id, url, branch, path, last_updated, created_at) \
             SELECT id, url, branch, path, last_updated, created_at FROM git_repo \
             WHERE id IN (SELECT MIN(id) FROM git_repo GROUP BY url)",
        )
        .await?;
        exec(&txn, "DROP TABLE git_repo").await?;
        exec(&txn, "ALTER TABLE git_repo_old RENAME TO git_repo").await?;

        // --- local_addon: drop the folder FK --------------------------------
        exec(
            &txn,
            r#"CREATE TABLE local_addon_old (
                id INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
                directory VARCHAR NOT NULL,
                title VARCHAR NOT NULL,
                author VARCHAR,
                version VARCHAR,
                add_on_version INTEGER,
                description VARCHAR,
                addon_folder_id INTEGER
            )"#,
        )
        .await?;
        exec(
            &txn,
            "INSERT INTO local_addon_old \
             SELECT id, directory, title, author, version, add_on_version, description, \
                    addon_folder_id FROM local_addon",
        )
        .await?;
        exec(&txn, "DROP TABLE local_addon").await?;
        exec(&txn, "ALTER TABLE local_addon_old RENAME TO local_addon").await?;
        exec(
            &txn,
            "CREATE UNIQUE INDEX idx_local_addon_dir_folder \
             ON local_addon (directory, addon_folder_id)",
        )
        .await?;

        // --- installed_addon: drop the folder FK ---------------------------
        exec(
            &txn,
            r#"CREATE TABLE installed_addon_old (
                addon_id INTEGER NOT NULL,
                addon_folder_id INTEGER NOT NULL,
                version VARCHAR NOT NULL,
                date VARCHAR NOT NULL,
                PRIMARY KEY (addon_id, addon_folder_id),
                CONSTRAINT FK_installed_addon FOREIGN KEY (addon_id)
                    REFERENCES addon (id) ON DELETE NO ACTION ON UPDATE NO ACTION
            )"#,
        )
        .await?;
        exec(
            &txn,
            "INSERT INTO installed_addon_old \
             SELECT addon_id, addon_folder_id, version, date FROM installed_addon",
        )
        .await?;
        exec(&txn, "DROP TABLE installed_addon").await?;
        exec(
            &txn,
            "ALTER TABLE installed_addon_old RENAME TO installed_addon",
        )
        .await?;

        // --- manual_dependency: back to a global primary key ----------------
        exec(
            &txn,
            "DELETE FROM manual_dependency WHERE rowid NOT IN \
             (SELECT MIN(rowid) FROM manual_dependency GROUP BY addon_dir)",
        )
        .await?;
        exec(
            &txn,
            r#"CREATE TABLE manual_dependency_old (
                addon_dir VARCHAR NOT NULL PRIMARY KEY,
                satisfied_by INTEGER,
                ignore BOOLEAN,
                CONSTRAINT FK_manual_dependency_addon FOREIGN KEY (satisfied_by)
                    REFERENCES addon (id) ON DELETE NO ACTION ON UPDATE NO ACTION
            )"#,
        )
        .await?;
        exec(
            &txn,
            "INSERT INTO manual_dependency_old \
             SELECT addon_dir, satisfied_by, ignore FROM manual_dependency",
        )
        .await?;
        exec(&txn, "DROP TABLE manual_dependency").await?;
        exec(
            &txn,
            "ALTER TABLE manual_dependency_old RENAME TO manual_dependency",
        )
        .await?;

        assert_no_fk_violations(&txn).await?;
        txn.commit().await?;
        exec(db, "PRAGMA foreign_keys = ON").await?;
        Ok(())
    }
}
