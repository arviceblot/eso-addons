//! Split from `service/mod.rs`; shares the service internals.
use super::*;

impl AddonService {
    pub async fn get_missing_dependency_options(&self) -> Result<Vec<AddonDepOption>> {
        let service = self.clone();
        {
            let addon_dir = service.get_active_addon_dir().await?;
            info!("Checking for missing dependencies");

            // 1. ESOUI dependencies (existing SQL query)
            let folder_id = service.get_active_folder_id().await;
            let folder_param = folder_id.unwrap_or(-1);
            let mut results = AddonDepOption::find_by_statement(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                r#"select
            dependency_dir missing_dir,
            required_by,
            a.id option_id,
            a.name option_name
        from (
        select
            adp.dependency_dir,
            group_concat(a.name, ', ') required_by
        from installed_addon i
            inner join addon_dependency adp on i.addon_id = adp.addon_id
            inner join addon a on i.addon_id = a.id
        where
            i.addon_folder_id = ?
            and adp.dependency_dir not in (
                SELECT
                    DISTINCT ad.dir
                FROM
                    installed_addon i2
                    inner join addon_dir ad on i2.addon_id = ad.addon_id
                where i2.addon_folder_id = ?
            )
        group by
            adp.dependency_dir
        )
        left outer join addon_dir ad on dependency_dir = ad.dir
        left outer join addon a on ad.addon_id = a.id
        left outer join (
            select addon_id, count(*) as dir_count
            from addon_dir
            group by addon_id
        ) dc on dc.addon_id = a.id
        where
            dependency_dir not in (
                select addon_dir from manual_dependency where addon_folder_id = ?
            )
        order by
            missing_dir,
            (a.name = dependency_dir) desc,
            coalesce(dc.dir_count, 999) asc,
            cast(coalesce(nullif(a.download_monthly, ''), '0') as integer) desc,
            cast(coalesce(nullif(a.date, ''), '0') as integer) desc"#,
                [
                    sea_orm::Value::BigInt(Some(folder_param)),
                    sea_orm::Value::BigInt(Some(folder_param)),
                    sea_orm::Value::BigInt(Some(folder_param)),
                ],
            ))
            .all(&service.db)
            .await
            .context(error::DbGetSnafu)?;

            // 2. Non-ESOUI addon dependencies (git + local)
            //    Parse manifests and check against ALL installed directories.
            let all_dirs: HashSet<String> = get_all_installed_dirs(&addon_dir);
            let mut seen: HashSet<String> = results.iter().map(|r| r.missing_dir.clone()).collect();

            // Check git addon dependencies
            let git_addons = GitAddon::Entity::find()
                .filter(GitAddon::Column::AddonFolderId.eq(folder_id))
                .all(&service.db)
                .await
                .context(error::DbGetSnafu)?;
            check_non_esoui_deps(
                &service.db,
                &addon_dir,
                &git_addons,
                |ga| (&ga.directory, &ga.directory),
                &all_dirs,
                &mut seen,
                &mut results,
            )
            .await;

            // Check local addon dependencies
            let local_addons = LocalAddon::Entity::find()
                .filter(LocalAddon::Column::AddonFolderId.eq(folder_id))
                .all(&service.db)
                .await
                .context(error::DbGetSnafu)?;
            check_non_esoui_deps(
                &service.db,
                &addon_dir,
                &local_addons,
                |la| (&la.directory, &la.title),
                &all_dirs,
                &mut seen,
                &mut results,
            )
            .await;

            Ok(results)
        }
    }

    pub async fn get_addon_dependency_view(&self, addon_id: i64) -> Result<AddonDependencyView> {
        let service = self.clone();
        {
            let db = service.db.clone();
            let folder_param = service.get_active_folder_id().await.unwrap_or(-1);
            #[derive(FromQueryResult)]
            struct DirOwner {
                dir: String,
                id: i64,
                name: String,
            }
            #[derive(FromQueryResult)]
            struct SuggestionRow {
                dir: String,
                id: i64,
                name: String,
            }

            let dep_rows = AddonDep::Entity::find()
                .filter(AddonDep::Column::AddonId.eq(addon_id))
                .all(&db)
                .await
                .context(error::DbGetSnafu)?;
            let dep_dirs: Vec<String> = dep_rows.into_iter().map(|r| r.dependency_dir).collect();

            let dependents = AddonRef::find_by_statement(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                r#"select distinct a.id as id, a.name as name
                from addon_dir my_dir
                inner join addon_dependency adp on adp.dependency_dir = my_dir.dir
                inner join installed_addon i on i.addon_id = adp.addon_id
                inner join addon a on a.id = adp.addon_id
                where my_dir.addon_id = ? and adp.addon_id <> ?
                  and i.addon_folder_id = ?
                order by a.name"#,
                [addon_id.into(), addon_id.into(), folder_param.into()],
            ))
            .all(&db)
            .await
            .context(error::DbGetSnafu)?;

            let installed_addons = AddonRef::find_by_statement(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                r#"select a.id as id, a.name as name
                from installed_addon i
                inner join addon a on a.id = i.addon_id
                where i.addon_folder_id = ?
                order by a.name"#,
                [folder_param.into()],
            ))
            .all(&db)
            .await
            .context(error::DbGetSnafu)?;

            if dep_dirs.is_empty() {
                return Ok(AddonDependencyView {
                    forward: vec![],
                    dependents,
                    installed_addons,
                });
            }

            let manual_rows = ManualDependency::Entity::find()
                .filter(ManualDependency::Column::AddonDir.is_in(dep_dirs.clone()))
                .filter(ManualDependency::Column::AddonFolderId.eq(folder_param))
                .all(&db)
                .await
                .context(error::DbGetSnafu)?;
            let satisfied_ids: Vec<i64> =
                manual_rows.iter().filter_map(|m| m.satisfied_by).collect();
            let satisfied_addons = if satisfied_ids.is_empty() {
                vec![]
            } else {
                DbAddon::Entity::find()
                    .filter(DbAddon::Column::Id.is_in(satisfied_ids))
                    .all(&db)
                    .await
                    .context(error::DbGetSnafu)?
            };
            let satisfied_name_map: HashMap<i64, String> = satisfied_addons
                .into_iter()
                .map(|a| (a.id, a.name))
                .collect();

            let placeholders = vec!["?"; dep_dirs.len()].join(",");
            let owner_sql = format!(
                r#"select ad.dir as dir, a.id as id, a.name as name
                from addon_dir ad
                inner join installed_addon i on i.addon_id = ad.addon_id
                inner join addon a on a.id = ad.addon_id
                where ad.dir in ({placeholders})
                  and i.addon_folder_id = ?"#
            );
            let mut owner_values: Vec<sea_orm::Value> =
                dep_dirs.iter().map(|d| d.clone().into()).collect();
            owner_values.push(folder_param.into());
            let owner_rows = DirOwner::find_by_statement(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                owner_sql,
                owner_values,
            ))
            .all(&db)
            .await
            .context(error::DbGetSnafu)?;
            let installed_owner_map: HashMap<String, AddonRef> = owner_rows
                .into_iter()
                .map(|r| {
                    (
                        r.dir,
                        AddonRef {
                            id: r.id,
                            name: r.name,
                        },
                    )
                })
                .collect();

            let suggestion_sql = format!(
                r#"select ad.dir as dir, a.id as id, a.name as name
                from addon_dir ad
                inner join addon a on a.id = ad.addon_id
                left outer join (
                    select addon_id, count(*) as dir_count
                    from addon_dir
                    group by addon_id
                ) dc on dc.addon_id = a.id
                where ad.dir in ({placeholders})
                order by ad.dir,
                    (a.name = ad.dir) desc,
                    coalesce(dc.dir_count, 999) asc,
                    cast(coalesce(nullif(a.download_monthly, ''), '0') as integer) desc,
                    cast(coalesce(nullif(a.date, ''), '0') as integer) desc"#
            );
            let suggestion_values: Vec<sea_orm::Value> =
                dep_dirs.iter().map(|d| d.clone().into()).collect();
            let suggestion_rows = SuggestionRow::find_by_statement(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                suggestion_sql,
                suggestion_values,
            ))
            .all(&db)
            .await
            .context(error::DbGetSnafu)?;
            let mut suggestion_map: HashMap<String, Vec<AddonRef>> =
                HashMap::with_capacity(suggestion_rows.len());
            for row in suggestion_rows {
                suggestion_map.entry(row.dir).or_default().push(AddonRef {
                    id: row.id,
                    name: row.name,
                });
            }

            let forward: Vec<DepStatus> = dep_dirs
                .iter()
                .map(|dir| {
                    let resolution = if let Some(owner) = installed_owner_map.get(dir) {
                        Resolution::Installed(owner.clone())
                    } else if let Some(manual) = manual_rows.iter().find(|m| m.addon_dir == *dir) {
                        if manual.ignore.unwrap_or(false) {
                            Resolution::Ignored
                        } else if let Some(sb_id) = manual.satisfied_by {
                            Resolution::SatisfiedBy(AddonRef {
                                id: sb_id,
                                name: satisfied_name_map.get(&sb_id).cloned().unwrap_or_default(),
                            })
                        } else {
                            Resolution::Unresolved {
                                suggestions: suggestion_map.remove(dir).unwrap_or_default(),
                            }
                        }
                    } else {
                        Resolution::Unresolved {
                            suggestions: suggestion_map.remove(dir).unwrap_or_default(),
                        }
                    };
                    DepStatus {
                        dep_dir: dir.clone(),
                        resolution,
                    }
                })
                .collect();

            Ok(AddonDependencyView {
                forward,
                dependents,
                installed_addons,
            })
        }
    }

    pub async fn set_dep_ignored(&self, dep_dir: String) -> Result<()> {
        let service = self.clone();
        {
            let folder_id = service.active_folder_id_required().await?;
            ManualDependency::Entity::insert(ManualDependency::ActiveModel {
                addon_dir: ActiveValue::Set(dep_dir),
                addon_folder_id: ActiveValue::Set(folder_id),
                ignore: ActiveValue::Set(Some(true)),
                satisfied_by: ActiveValue::Set(None),
            })
            .on_conflict(
                OnConflict::columns([
                    ManualDependency::Column::AddonDir,
                    ManualDependency::Column::AddonFolderId,
                ])
                .update_columns([
                    ManualDependency::Column::Ignore,
                    ManualDependency::Column::SatisfiedBy,
                ])
                .to_owned(),
            )
            .exec(&service.db)
            .await
            .context(error::DbPutSnafu)?;
            Ok(())
        }
    }

    pub async fn set_dep_satisfied_by(&self, dep_dir: String, addon_id: i64) -> Result<()> {
        let service = self.clone();
        {
            let folder_id = service.active_folder_id_required().await?;
            ManualDependency::Entity::insert(ManualDependency::ActiveModel {
                addon_dir: ActiveValue::Set(dep_dir),
                addon_folder_id: ActiveValue::Set(folder_id),
                ignore: ActiveValue::Set(Some(false)),
                satisfied_by: ActiveValue::Set(Some(addon_id)),
            })
            .on_conflict(
                OnConflict::columns([
                    ManualDependency::Column::AddonDir,
                    ManualDependency::Column::AddonFolderId,
                ])
                .update_columns([
                    ManualDependency::Column::Ignore,
                    ManualDependency::Column::SatisfiedBy,
                ])
                .to_owned(),
            )
            .exec(&service.db)
            .await
            .context(error::DbPutSnafu)?;
            Ok(())
        }
    }

    pub async fn revoke_dep_override(&self, dep_dir: String) -> Result<()> {
        let service = self.clone();
        {
            let folder_id = service.active_folder_id_required().await?;
            ManualDependency::Entity::delete_many()
                .filter(ManualDependency::Column::AddonDir.eq(dep_dir))
                .filter(ManualDependency::Column::AddonFolderId.eq(folder_id))
                .exec(&service.db)
                .await
                .context(error::DbDeleteSnafu)?;
            Ok(())
        }
    }

    pub async fn install_dep_suggestions(&self, items: Vec<(String, i64)>) -> Result<()> {
        let service = self.clone();
        {
            let folder_id = service.active_folder_id_required().await?;
            for (dep_dir, addon_id) in items {
                service.p_install(addon_id, false).await?;
                ManualDependency::Entity::insert(ManualDependency::ActiveModel {
                    addon_dir: ActiveValue::Set(dep_dir),
                    addon_folder_id: ActiveValue::Set(folder_id),
                    ignore: ActiveValue::Set(Some(false)),
                    satisfied_by: ActiveValue::Set(Some(addon_id)),
                })
                .on_conflict(
                    OnConflict::columns([
                        ManualDependency::Column::AddonDir,
                        ManualDependency::Column::AddonFolderId,
                    ])
                    .update_columns([
                        ManualDependency::Column::Ignore,
                        ManualDependency::Column::SatisfiedBy,
                    ])
                    .to_owned(),
                )
                .exec(&service.db)
                .await
                .context(error::DbPutSnafu)?;
            }
            Ok(())
        }
    }

    pub async fn install_missing_dependencies(
        &self,
        dep_results: Vec<MissingDepView>,
    ) -> Result<()> {
        let service = self.clone();
        {
            let folder_id = service.active_folder_id_required().await?;
            let mut dep_inserts = Vec::with_capacity(dep_results.len());
            // install selected IDs if not installed
            for dep_opt in dep_results {
                let mut dep_insert = ManualDependency::ActiveModel {
                    addon_dir: ActiveValue::Set(dep_opt.missing_dir),
                    addon_folder_id: ActiveValue::Set(folder_id),
                    ignore: ActiveValue::Set(None),
                    satisfied_by: ActiveValue::Set(None),
                };
                if let Some(satisfied_by) = dep_opt.satisfied_by {
                    // if it's in the options, it means not installed
                    if dep_opt.options.contains_key(&satisfied_by) {
                        // install addon
                        if let Err(e) = service.p_install(satisfied_by, false).await {
                            let label = service.addon_label(satisfied_by).await;
                            service.record_error(format!("Error installing {label}"), e);
                        }
                    }
                    dep_insert.satisfied_by = ActiveValue::Set(Some(satisfied_by));
                }
                dep_insert.ignore = ActiveValue::Set(Some(dep_opt.ignore));
                dep_inserts.push(dep_insert);
            }
            // insert dep options
            ManualDependency::Entity::insert_many(dep_inserts)
                .on_conflict(
                    OnConflict::columns([
                        ManualDependency::Column::AddonDir,
                        ManualDependency::Column::AddonFolderId,
                    ])
                    .update_columns([
                        ManualDependency::Column::Ignore,
                        ManualDependency::Column::SatisfiedBy,
                    ])
                    .to_owned(),
                )
                .exec(&service.db)
                .await
                .context(error::DbPutSnafu)?;
            Ok(())
        }
    }
}
/// Collect all installed addon directory names from the AddOns folder.
pub(super) fn get_all_installed_dirs(addon_dir: &Path) -> HashSet<String> {
    let mut dirs = HashSet::new();

    if let Ok(entries) = std::fs::read_dir(addon_dir) {
        for entry in entries.flatten() {
            if entry.file_type().map(|ft| ft.is_dir()).unwrap_or(false)
                && let Some(name) = entry.file_name().to_str()
            {
                dirs.insert(name.to_string());
            }
        }
    }

    dirs
}

/// Parse the manifest for a non-ESOUI addon and return its hard dependencies
/// as (dependency_dir, required_by_addon_name) pairs.
pub(super) fn parse_manifest_deps(
    addon_dir: &Path,
    addon_directory: &str,
    addon_name: &str,
) -> Vec<(String, String)> {
    let addon_path = addon_dir.join(addon_directory);
    let manifest_path = addon_path.join(format!("{addon_directory}.txt"));
    let manifest_lower = addon_path.join(format!("{}.txt", addon_directory.to_lowercase()));

    let mut result = Vec::new();

    if let Some(m) =
        parse_manifest_file(&manifest_path).or_else(|| parse_manifest_file(&manifest_lower))
    {
        for dep in &m.depends_on {
            let dir_name = dep.title.clone();
            result.push((dir_name, format!("{} ({})", addon_name, addon_directory)));
        }
    }

    result
}

/// Find ESOUI addons that match a given dependency name (for suggestions).
pub(super) async fn find_esoui_suggestions(
    db: &DatabaseConnection,
    dep_name: &str,
) -> Vec<(i64, String)> {
    let like_pattern = format!("%{}%", dep_name);
    let suggestions = DbAddon::Entity::find()
        .filter(DbAddon::Column::Name.like(&like_pattern))
        .limit(5)
        .all(db)
        .await;

    match suggestions {
        Ok(rows) => rows.into_iter().map(|a| (a.id, a.name)).collect(),
        Err(e) => {
            warn!(
                "Failed to query ESOUI suggestions for '{}': {}",
                dep_name, e
            );
            Vec::new()
        }
    }
}

/// Check dependencies for a collection of non-ESOUI addons (git or local).
/// Uses a closure to extract the directory and display name from each addon.
pub(super) async fn check_non_esoui_deps<T, F>(
    db: &DatabaseConnection,
    addon_dir: &Path,
    addons: &[T],
    mut dir_name: F,
    all_dirs: &HashSet<String>,
    seen: &mut HashSet<String>,
    results: &mut Vec<AddonDepOption>,
) where
    F: FnMut(&T) -> (&str, &str),
{
    for addon in addons {
        let (dir, display_name) = dir_name(addon);
        let deps = parse_manifest_deps(addon_dir, dir, display_name);
        for (dep_name, req_by) in deps {
            if seen.contains(&dep_name) || all_dirs.contains(&dep_name) {
                continue;
            }
            seen.insert(dep_name.clone());
            let suggestions = find_esoui_suggestions(db, &dep_name).await;
            results.push(AddonDepOption {
                missing_dir: dep_name.clone(),
                required_by: req_by.clone(),
                option_id: None,
                option_name: None,
            });
            for (sid, sname) in suggestions {
                results.push(AddonDepOption {
                    missing_dir: dep_name.clone(),
                    required_by: req_by.clone(),
                    option_id: Some(sid),
                    option_name: Some(sname),
                });
            }
        }
    }
}
