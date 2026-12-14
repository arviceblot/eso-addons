//! Split from `service/mod.rs`; shares the service internals.
use super::*;

impl AddonService {
    pub async fn get_addon_details(&self, addon_id: i64) -> Result<Option<AddonShowDetails>> {
        let service = self.clone();
        {
            // check if we need to grab it, grab if needed
            if let Err(e) = service.p_update_addon_details(addon_id).await {
                let label = service.addon_label(addon_id).await;
                service.record_error(format!("Error updating details for {label}"), e);
            }

            // get the details we need
            info!("Loading addon details for id: {addon_id}");
            let folder_id = service.active_folder_id_required().await?;
            let result = DbAddon::Entity::find_by_id(addon_id)
                .column_as(InstalledAddon::Column::AddonId.is_not_null(), "installed")
                .column_as(InstalledAddon::Column::Version, "installed_version")
                .column_as(Category::Column::Title, "category")
                .column_as(AddonDetail::Column::Description, "description")
                .column_as(AddonDetail::Column::ChangeLog, "change_log")
                .column_as(GameCompat::Column::Version, "game_compat_version")
                .column_as(GameCompat::Column::Name, "game_compat_name")
                .column_as(Category::Column::Icon, "category_icon")
                .inner_join(Category::Entity)
                .inner_join(AddonDetail::Entity)
                .join(JoinType::LeftJoin, installed_addon_join(folder_id))
                .left_join(GameCompat::Entity)
                .filter(
                    Condition::any()
                        .add(GameCompat::Column::Id.is_null())
                        .add(GameCompat::Column::Id.eq(0)),
                )
                .into_model::<AddonShowDetails>()
                .one(&service.db)
                .await
                .context(error::DbGetSnafu)?;
            if result.is_none() {
                warn!("No details found for addon: {addon_id}");
            }
            Ok(result)
        }
    }

    pub async fn get_categories(&self) -> Result<Vec<CategoryResult>> {
        let categories = Category::Entity::find()
            .order_by_asc(Category::Column::Id)
            .into_model::<CategoryResult>()
            .all(&self.db)
            .await
            .context(error::DbGetSnafu)?;
        Ok(categories)
    }

    pub async fn get_addons_by_category(&self, category_id: i64) -> Result<Vec<AddonShowDetails>> {
        let service = self.clone();
        {
            let folder_id = service.active_folder_id_required().await?;
            let addons = DbAddon::Entity::find()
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
                .join_rev(
                    JoinType::InnerJoin,
                    CategoryParent::Relation::Category1.def(),
                )
                .join(JoinType::LeftJoin, installed_addon_join(folder_id))
                .filter(
                    Condition::any()
                        .add(Category::Column::Id.eq(category_id))
                        .add(CategoryParent::Column::ParentId.eq(category_id)),
                )
                .group_by(DbAddon::Column::Id)
                .into_model::<AddonShowDetails>()
                .all(&service.db)
                .await
                .context(error::DbGetSnafu)?;
            Ok(addons)
        }
    }

    /// Get all installed addon directory names across all sources (ESOUI, Git, Local).
    /// Used for resolving manifest-based dependencies.
    pub async fn get_installed_addon_directories(&self) -> Result<HashSet<String>> {
        let service = self.clone();
        {
            #[derive(FromQueryResult)]
            struct DirRow {
                directory: String,
            }

            let folder_id = service.get_active_folder_id().await;
            let folder_param = folder_id.unwrap_or(-1);

            // ESOUI: from addon_dir joined with installed_addon
            let esoui_dirs = DirRow::find_by_statement(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                r#"SELECT d.dir as directory
                   FROM addon_dir d
                   INNER JOIN installed_addon i ON i.addon_id = d.addon_id
                   WHERE i.addon_folder_id = ?"#,
                [sea_orm::Value::BigInt(Some(folder_param))],
            ))
            .all(&service.db)
            .await
            .context(error::DbGetSnafu)?;

            // Local: from local_addon joined with installed_local_addon
            let local_dirs = DirRow::find_by_statement(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                r#"SELECT la.directory as directory
                   FROM local_addon la
                   INNER JOIN installed_local_addon il ON il.local_addon_id = la.id
                   WHERE la.addon_folder_id = ?"#,
                [sea_orm::Value::BigInt(Some(folder_param))],
            ))
            .all(&service.db)
            .await
            .context(error::DbGetSnafu)?;

            // Git: from git_addon joined with installed_git_addon
            let git_dirs = DirRow::find_by_statement(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                r#"SELECT ga.directory as directory
                   FROM git_addon ga
                   INNER JOIN installed_git_addon ig ON ig.git_addon_id = ga.id
                   WHERE ga.addon_folder_id = ?"#,
                [sea_orm::Value::BigInt(Some(folder_param))],
            ))
            .all(&service.db)
            .await
            .context(error::DbGetSnafu)?;

            let mut dirs = HashSet::new();
            for row in esoui_dirs {
                dirs.insert(row.directory);
            }
            for row in local_dirs {
                dirs.insert(row.directory);
            }
            for row in git_dirs {
                dirs.insert(row.directory);
            }
            Ok(dirs)
        }
    }

    pub async fn get_addons_by_author(&self, author: String) -> Result<Vec<AddonShowDetails>> {
        let service = self.clone();
        {
            info!("Getting addons by author: {author}");
            let folder_id = service.active_folder_id_required().await?;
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
                .join(JoinType::LeftJoin, installed_addon_join(folder_id))
                .filter(DbAddon::Column::AuthorName.eq(author))
                .into_model::<AddonShowDetails>()
                .all(&service.db)
                .await
                .context(error::DbGetSnafu)?;
            info!("Done getting addons!");
            Ok(results)
        }
    }

    pub async fn get_addon_images(&self, addon_id: i64) -> Result<Vec<AddonImageResult>> {
        let results = AddonImage::Entity::find()
            .filter(AddonImage::Column::AddonId.eq(addon_id))
            .order_by_asc(AddonImage::Column::Index)
            .into_model::<AddonImageResult>()
            .all(&self.db)
            .await
            .context(error::DbGetSnafu)?;
        Ok(results)
    }
}

/// Left-join condition for `installed_addon`, restricted to one addon folder
/// so multi-folder rows don't duplicate or shadow results.
pub(super) fn installed_addon_join(folder_id: i64) -> sea_orm::entity::RelationDef {
    DbAddon::Relation::InstalledAddon
        .def()
        .on_condition(move |_left, right| {
            Expr::col((right, InstalledAddon::Column::AddonFolderId))
                .eq(folder_id)
                .into_condition()
        })
}
