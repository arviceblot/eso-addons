//! Split from `service/mod.rs`; shares the service internals.
use super::*;

impl AddonService {
    pub async fn install(&self, addon_id: i64, update: bool) -> Result<()> {
        if let Err(e) = self.p_install(addon_id, update).await {
            let action = if update { "updating" } else { "installing" };
            let label = self.addon_label(addon_id).await;
            self.record_error(format!("Error {action} {label}"), e);
        }
        Ok(())
    }

    /// Best-effort human-readable label for an addon, e.g. "NinjaWicca UI (#4551)".
    /// Falls back to "addon {id}" when the name can't be looked up.
    pub(super) async fn addon_label(&self, addon_id: i64) -> String {
        match DbAddon::Entity::find_by_id(addon_id).one(&self.db).await {
            Ok(Some(a)) => format!("{} (#{addon_id})", a.name),
            _ => format!("addon {addon_id}"),
        }
    }

    pub(super) async fn p_install(&self, addon_id: i64, update: bool) -> Result<()> {
        self.p_update_addon_details(addon_id).await?;
        let entry = DbAddon::Entity::find_by_id(addon_id)
            .one(&self.db)
            .await
            .context(error::DbGetSnafu)?;
        let entry = entry.context(error::AddonNotFoundSnafu { id: addon_id })?;
        let folder_id = self.active_folder_id_required().await?;
        let installed_entry = InstalledAddon::Entity::find()
            .filter(InstalledAddon::Column::AddonId.eq(addon_id))
            .filter(InstalledAddon::Column::AddonFolderId.eq(folder_id))
            .one(&self.db)
            .await
            .context(error::DbGetSnafu)?;

        if let Some(installed_entry) = installed_entry
            && installed_entry.version == entry.version
            && !update
        {
            info!("Addon {} is already installed and up to date", entry.name);
            return Ok(());
        }

        if update {
            info!("Updating addon: {addon_id}");
        } else {
            info!("Installing addon: {addon_id}");
        }

        let download = entry
            .download
            .clone()
            .context(error::AddonMissingDownloadUrlSnafu { id: addon_id })?;
        let installed = self.fs_download_addon(&download, entry.md5).await?;
        let installed_entry = InstalledAddon::ActiveModel {
            addon_id: ActiveValue::Set(addon_id),
            version: ActiveValue::Set(entry.version.to_string()),
            date: ActiveValue::Set(entry.date.to_string()),
            addon_folder_id: ActiveValue::Set(folder_id),
        };

        let result = InstalledAddon::Entity::insert(installed_entry)
            .on_conflict(
                OnConflict::columns([
                    InstalledAddon::Column::AddonId,
                    InstalledAddon::Column::AddonFolderId,
                ])
                .update_columns([
                    InstalledAddon::Column::Date,
                    InstalledAddon::Column::Version,
                ])
                .to_owned(),
            )
            .exec(&self.db)
            .await;
        check_db_result(result)?;

        // get addon IDs from dependency dirs, there may be more than on for each directory
        if !installed.depends_on.is_empty() {
            let deps = installed.depends_on.iter().map(|x| AddonDep::ActiveModel {
                addon_id: ActiveValue::Set(addon_id),
                dependency_dir: ActiveValue::Set(x.to_owned()),
            });
            // insert all dependencies
            let result = AddonDep::Entity::insert_many(deps)
                .on_conflict(
                    OnConflict::columns([
                        AddonDep::Column::AddonId,
                        AddonDep::Column::DependencyDir,
                    ])
                    .do_nothing()
                    .to_owned(),
                )
                .exec(&self.db)
                .await;
            check_db_result(result)?;
        }

        // leave check for missing depenency options after install to client
        Ok(())
    }

    pub async fn update(&self) -> Result<()> {
        let mut service = self.clone();
        {
            // update categories
            service.update_categories().await?;

            // update addons
            let file_list = service.api.get_file_list().await?;

            let mut insert_addons = Vec::with_capacity(file_list.len());
            let mut insert_addon_dirs = vec![];
            let mut insert_compats = vec![];
            let mut insert_imgs = vec![];
            let mut addon_ids = Vec::with_capacity(file_list.len());
            for list_item in file_list.into_iter() {
                let addon_id: i64 = match list_item.id.parse() {
                    Ok(id) => id,
                    Err(e) => {
                        warn!("Skipping addon with non-integer id {:?}: {e}", list_item.id);
                        continue;
                    }
                };
                addon_ids.push(addon_id);
                let addon = DbAddon::ActiveModel {
                    id: ActiveValue::Set(addon_id),
                    category_id: ActiveValue::Set(list_item.category),
                    version: ActiveValue::Set(list_item.version),
                    date: ActiveValue::Set(list_item.date.to_string()),
                    name: ActiveValue::Set(list_item.name),
                    author_name: ActiveValue::Set(Some(list_item.author_name)),
                    file_info_url: ActiveValue::Set(Some(list_item.file_info_url)),
                    download_total: ActiveValue::Set(Some(list_item.download_total)),
                    download_monthly: ActiveValue::Set(Some(list_item.download_monthly)),
                    favorite_total: ActiveValue::Set(Some(list_item.favorite_total)),
                    ..Default::default()
                };

                for addon_dir in list_item.directories.into_iter() {
                    let addon_dir_model = AddonDir::ActiveModel {
                        addon_id: ActiveValue::Set(addon_id),
                        dir: ActiveValue::Set(addon_dir),
                    };
                    insert_addon_dirs.push(addon_dir_model);
                }

                // Game Compatibility
                if let Some(compats) = list_item.compatibility {
                    for (index, item) in compats.into_iter().enumerate() {
                        let Ok(idx) = index.try_into() else {
                            warn!(
                                "Skipping compat entry {index} for addon {addon_id} (index out of range)"
                            );
                            continue;
                        };
                        insert_compats.push(GameCompat::ActiveModel {
                            addon_id: ActiveValue::Set(addon_id),
                            id: ActiveValue::Set(idx),
                            version: ActiveValue::Set(item.version),
                            name: ActiveValue::Set(item.name),
                        });
                    }
                }

                // AddOn Images
                if let (Some(thumbs), Some(imgs)) = (list_item.image_thumbnails, list_item.images) {
                    let it = thumbs.into_iter().zip(imgs);
                    for (i, (thumb, img)) in it.enumerate() {
                        let Ok(idx) = i.try_into() else {
                            warn!("Skipping image {i} for addon {addon_id} (index out of range)");
                            continue;
                        };
                        insert_imgs.push(AddonImage::ActiveModel {
                            addon_id: ActiveValue::Set(addon_id),
                            index: ActiveValue::Set(idx),
                            thumbnail: ActiveValue::Set(thumb),
                            image: ActiveValue::Set(img),
                        })
                    }
                }

                insert_addons.push(addon);
            }
            let txn = service.db.begin().await.context(error::DbPutSnafu)?;

            let addon_on_conflict = OnConflict::column(DbAddon::Column::Id)
                .update_columns([
                    DbAddon::Column::CategoryId,
                    DbAddon::Column::Version,
                    DbAddon::Column::Date,
                    DbAddon::Column::Name,
                    DbAddon::Column::AuthorName,
                    DbAddon::Column::FileInfoUrl,
                    DbAddon::Column::DownloadTotal,
                    DbAddon::Column::DownloadMonthly,
                    DbAddon::Column::FavoriteTotal,
                ])
                .to_owned();
            // Chunk batch inserts to stay under SQLITE_MAX_VARS.
            for chunk in insert_addons.chunks(INSERT_CHUNK) {
                DbAddon::Entity::insert_many(chunk.to_vec())
                    .on_conflict(addon_on_conflict.clone())
                    .exec(&txn)
                    .await
                    .context(error::DbPutSnafu)?;
            }

            // delete + re-insert dirs/compat/images for the IDs we just touched.
            // Use a smaller chunk size for IN clauses to avoid expensive query plan compilation.
            for id_chunk in addon_ids.chunks(DELETE_CHUNK) {
                AddonDir::Entity::delete_many()
                    .filter(AddonDir::Column::AddonId.is_in(id_chunk.iter().copied()))
                    .exec(&txn)
                    .await
                    .context(error::DbDeleteSnafu)?;
                GameCompat::Entity::delete_many()
                    .filter(GameCompat::Column::AddonId.is_in(id_chunk.iter().copied()))
                    .exec(&txn)
                    .await
                    .context(error::DbDeleteSnafu)?;
                AddonImage::Entity::delete_many()
                    .filter(AddonImage::Column::AddonId.is_in(id_chunk.iter().copied()))
                    .exec(&txn)
                    .await
                    .context(error::DbDeleteSnafu)?;
            }

            for chunk in insert_addon_dirs.chunks(INSERT_CHUNK) {
                AddonDir::Entity::insert_many(chunk.to_vec())
                    .exec(&txn)
                    .await
                    .context(error::DbPutSnafu)?;
            }
            for chunk in insert_compats.chunks(INSERT_CHUNK) {
                GameCompat::Entity::insert_many(chunk.to_vec())
                    .exec(&txn)
                    .await
                    .context(error::DbPutSnafu)?;
            }
            for chunk in insert_imgs.chunks(INSERT_CHUNK) {
                AddonImage::Entity::insert_many(chunk.to_vec())
                    .exec(&txn)
                    .await
                    .context(error::DbPutSnafu)?;
            }

            txn.commit().await.context(error::DbPutSnafu)?;

            Ok(())
        }
    }

    pub(super) async fn p_update_addon_details(&self, id: i64) -> Result<()> {
        // check addon_detail not present or out of date
        let addon = DbAddon::Entity::find_by_id(id)
            .one(&self.db)
            .await
            .context(error::DbGetSnafu)?;
        let addon_detail = AddonDetail::Entity::find_by_id(id)
            .one(&self.db)
            .await
            .context(error::DbGetSnafu)?;
        if let (Some(addon), Some(addon_detail)) = (&addon, &addon_detail)
            && addon.version == addon_detail.version.clone().unwrap_or_default()
            && addon.file_name.is_some()
            && addon.download.is_some()
        {
            return Ok(());
        }

        info!("Downloading addon details for addon: {id}");

        let file_details = self.api.get_file_details(id).await?;
        let record = AddonDetail::ActiveModel {
            id: ActiveValue::Set(id),
            description: ActiveValue::Set(Some(file_details.description)),
            change_log: ActiveValue::Set(Some(file_details.change_log)),
            version: ActiveValue::Set(Some(file_details.version)),
        };

        let Some(addon) = DbAddon::Entity::find_by_id(id)
            .one(&self.db)
            .await
            .context(error::DbGetSnafu)?
        else {
            warn!("No addon found with id {id} when updating details");
            return Ok(());
        };
        let mut active: DbAddon::ActiveModel = addon.into_active_model();
        active.md5 = Set(Some(file_details.md5.to_owned()));
        active.file_name = Set(Some(file_details.file_name.to_owned()));
        active.download = Set(Some(file_details.download_url.to_owned()));
        active.update(&self.db).await.context(error::DbPutSnafu)?;

        AddonDetail::Entity::insert(record)
            .on_conflict(
                OnConflict::column(AddonDetail::Column::Id)
                    .update_columns([
                        AddonDetail::Column::Description,
                        AddonDetail::Column::ChangeLog,
                        AddonDetail::Column::Version,
                    ])
                    .to_owned(),
            )
            .exec(&self.db)
            .await
            .context(error::DbPutSnafu)?;

        Ok(())
    }

    pub(super) async fn update_categories(&self) -> Result<()> {
        info!("Updating categories");
        let categories = self.api.get_categories().await?;
        let insert_categories = Vec::with_capacity(categories.len());
        let mut insert_categories = insert_categories;
        let mut category_parents = vec![];
        for category in categories.into_iter() {
            let Ok(cat_id) = category.id.parse() else {
                warn!("Skipping category with non-integer id {:?}", category.id);
                continue;
            };
            let file_count = category.file_count.parse().ok();
            let db_category = Category::ActiveModel {
                id: ActiveValue::Set(cat_id),
                title: ActiveValue::Set(category.title),
                icon: ActiveValue::Set(Some(category.icon)),
                file_count: ActiveValue::Set(file_count),
            };
            insert_categories.push(db_category);

            for parent_id in category.parent_ids.into_iter() {
                let Ok(parent) = parent_id.parse() else {
                    warn!("Skipping non-integer parent id {parent_id:?} for category {cat_id}");
                    continue;
                };
                let db_parent = CategoryParent::ActiveModel {
                    id: ActiveValue::Set(cat_id),
                    parent_id: ActiveValue::Set(parent),
                };
                category_parents.push(db_parent);
            }
        }
        let txn = self.db.begin().await.context(error::DbPutSnafu)?;

        let category_on_conflict = OnConflict::column(Category::Column::Id)
            .update_columns([
                Category::Column::Title,
                Category::Column::Icon,
                Category::Column::FileCount,
            ])
            .to_owned();
        for category in insert_categories {
            let result = Category::Entity::insert(category)
                .on_conflict(category_on_conflict.clone())
                .exec(&txn)
                .await;
            check_db_result(result)?;
        }

        let parent_on_conflict =
            OnConflict::columns([CategoryParent::Column::Id, CategoryParent::Column::ParentId])
                .do_nothing()
                .to_owned();
        for parent in category_parents {
            let result = CategoryParent::Entity::insert(parent)
                .on_conflict(parent_on_conflict.clone())
                .exec(&txn)
                .await;
            check_db_result(result)?;
        }

        txn.commit().await.context(error::DbPutSnafu)?;
        Ok(())
    }

    pub async fn remove(&self, addon_id: i64) -> Result<()> {
        let service = self.clone();
        {
            info!("Removing addon with id: {addon_id}");
            let Some(addon) = DbAddon::Entity::find_by_id(addon_id)
                .one(&service.db)
                .await
                .context(error::DbGetSnafu)?
            else {
                warn!("Not a valid addon ID!");
                return Ok(());
            };
            let folder_id = service.active_folder_id_required().await?;
            let Some(installed_addon) = InstalledAddon::Entity::find()
                .filter(InstalledAddon::Column::AddonId.eq(addon_id))
                .filter(InstalledAddon::Column::AddonFolderId.eq(folder_id))
                .one(&service.db)
                .await
                .context(error::DbGetSnafu)?
            else {
                warn!("Addon not installed!");
                return Ok(());
            };
            // get installed dirs
            let installed_dirs = addon
                .find_related(AddonDir::Entity)
                .filter(AddonDir::Column::Dir.ne("")) // don't delete main AddOns dir
                .all(&service.db)
                .await
                .context(error::DbGetSnafu)?;
            installed_addon
                .delete(&service.db)
                .await
                .context(error::DbDeleteSnafu)?;
            // delete any manual dependency entities for this addon
            ManualDependency::Entity::delete_many()
                .filter(ManualDependency::Column::SatisfiedBy.eq(addon_id))
                .filter(ManualDependency::Column::AddonFolderId.eq(folder_id))
                .exec(&service.db)
                .await
                .context(error::DbDeleteSnafu)?;
            // resolve the active addon folder path
            let addon_dir = match service.get_active_addon_dir().await {
                Ok(d) => d,
                Err(e) => {
                    warn!("Failed to get active addon dir: {e}");
                    return Ok(());
                }
            };
            // delete installed addon directories
            match fs_delete_addon(&addon_dir, &installed_dirs) {
                Ok(_) => {
                    info!("Removed addon {}", addon.name);
                }
                Err(err) => {
                    warn!("{err}");
                }
            }

            Ok(())
        }
    }

    pub async fn clear_installed(&self) -> Result<()> {
        InstalledAddon::Entity::delete_many()
            .exec(&self.db)
            .await
            .context(error::DbDeleteSnafu)?;
        Ok(())
    }

    pub(super) async fn base_fs_download_extract(
        &self,
        url: &str,
        path_addr: Option<&str>,
        md5: Option<String>,
    ) -> Result<ZipArchive<File>> {
        let addon_dir = self.get_active_addon_dir().await?;
        let response = self
            .api
            .download_file(url)
            .await?
            .bytes()
            .await
            .context(error::ApiParseResponseSnafu { url })?;

        let mut tmpfile = NamedTempFile::new().context(error::AddonDownloadTmpFileSnafu)?;
        let mut r_tmpfile = tmpfile
            .reopen()
            .context(error::AddonDownloadTmpFileReadSnafu)?;
        tmpfile
            .write_all(response.as_ref())
            .context(error::AddonDownloadTmpFileWriteSnafu)?;
        r_tmpfile
            .rewind()
            .context(error::AddonDownloadTmpFileReadSnafu)?;

        // check hash if present
        if let Some(md5) = md5
            && !md5.trim().is_empty()
        {
            let mut hasher = Md5::new();
            let mut reader = BufReader::new(&r_tmpfile);
            let mut buffer = [0; 8192];
            loop {
                let bytes_read = reader
                    .read(&mut buffer)
                    .context(error::AddonDownloadTmpFileReadSnafu)?;
                if bytes_read == 0 {
                    break;
                }
                hasher.update(&buffer[..bytes_read]);
            }
            let hash = hasher.finalize();
            let mut hash_string = String::with_capacity(32);
            for x in hash.iter() {
                write!(hash_string, "{x:02x}").unwrap();
            }
            if md5 != hash_string {
                // A mismatch means a corrupted or tampered download; refuse
                // to extract it.
                return Err(error::Error::AddonDownloadHash {
                    file_name: url.to_string(),
                    expected_hash: md5,
                    actual_hash: hash_string,
                });
            }
            r_tmpfile
                .rewind()
                .context(error::AddonDownloadTmpFileReadSnafu)?;
        }

        let mut archive =
            zip::ZipArchive::new(r_tmpfile).context(error::AddonDownloadZipCreateSnafu)?;

        for i in 0..archive.len() {
            let mut file = archive
                .by_index(i)
                .context(error::AddonDownloadZipReadSnafu { file: i })?;
            let outpath = match file.enclosed_name() {
                Some(path) => {
                    let mut p = addon_dir.clone();
                    if let Some(x) = path_addr {
                        // append additional path if defined
                        p.push(x);
                    }
                    p.push(path);
                    p
                }

                None => continue,
            };

            if file.is_dir() {
                fs::create_dir_all(&outpath)
                    .context(error::AddonDownloadZipExtractSnafu { path: outpath })?;
            } else {
                if let Some(p) = outpath.parent()
                    && !p.exists()
                {
                    fs::create_dir_all(p)
                        .context(error::AddonDownloadZipExtractSnafu { path: p })?;
                }
                let mut outfile =
                    fs::File::create(&outpath).context(error::AddonDownloadZipExtractSnafu {
                        path: outpath.to_owned(),
                    })?;
                io::copy(&mut file, &mut outfile)
                    .context(error::AddonDownloadZipExtractSnafu { path: outpath })?;
            }
        }

        Ok(archive)
    }

    pub(super) async fn fs_download_addon(&self, url: &str, md5: Option<String>) -> Result<Addon> {
        let mut archive = self.base_fs_download_extract(url, None, md5).await?;
        let mut addon_path = self.get_active_addon_dir().await?;
        let addon_name = archive
            .by_index(0)
            .context(error::AddonDownloadZipReadSnafu { file: 0_usize })?
            .mangled_name()
            .context(error::AddonDownloadZipReadSnafu { file: 0_usize })?;
        let addon_name = get_root_dir(&addon_name);
        addon_path.push(addon_name);

        fs_read_addon(&addon_path)
    }

    pub async fn pull_git_repositories(&self) -> Result<()> {
        info!("Pulling Git repositories");
        // Gather all addon folder paths before entering blocking context
        let folder_paths = self.get_all_folder_paths().await;
        let service = self.clone();
        tokio::task::spawn_blocking(move || service.p_pull_git_repositories(&folder_paths))
            .await
            .map_err(|error| error::Error::TaskJoin {
                message: error.to_string(),
            })?;
        Ok(())
    }

    /// Retrieve all registered addon folder paths for blocking-thread use.
    pub(super) async fn get_all_folder_paths(&self) -> Vec<PathBuf> {
        AddonFolders::Entity::find()
            .all(&self.db)
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|f| PathBuf::from(f.path))
            .collect()
    }

    pub(super) fn p_find_git_repositories(&self, addon_dir: &Path) -> Vec<PathBuf> {
        let mut repositories = Vec::new();
        let mut walker = WalkDir::new(addon_dir).into_iter();
        while let Some(entry) = walker.next() {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    self.record_error(
                        format!(
                            "Scanning Git repositories at {}",
                            error.path().unwrap_or(addon_dir).display()
                        ),
                        error,
                    );
                    continue;
                }
            };
            let path = entry.path();

            if (entry.depth() == 0 || entry.file_type().is_dir()) && path.join(".jj").exists() {
                info!("Skipping Jujutsu workspace {}", path.display());
                walker.skip_current_dir();
                continue;
            }

            if !entry.file_type().is_dir() {
                continue;
            }

            if path.join(".git").exists() {
                repositories.push(path.to_owned());
                walker.skip_current_dir();
                continue;
            }

            match fs_has_addon_manifest(path) {
                Ok(true) => walker.skip_current_dir(),
                Ok(false) => {}
                Err(error) => {
                    self.record_error(
                        format!("Scanning Git repositories at {}", path.display()),
                        error,
                    );
                    walker.skip_current_dir();
                }
            }
        }

        repositories
    }

    pub(super) fn p_pull_git_repositories(&self, folder_paths: &[PathBuf]) {
        for folder_path in folder_paths {
            let repositories = self.p_find_git_repositories(folder_path);
            for path in repositories {
                if let Err(error) = git::pull_repository(&path) {
                    self.record_error(format!("Pulling Git repository {}", path.display()), error);
                }
            }
        }
        info!("Done pulling Git repositories!");
    }

    /// Uninstall a locally installed addon by removing its directory and DB records.
    pub async fn uninstall_local_addon(&self, local_addon_id: i64) -> Result<()> {
        let service = self.clone();
        {
            // Get the addon directory name and the folder it belongs to
            let addon = LocalAddon::Entity::find_by_id(local_addon_id)
                .one(&service.db)
                .await
                .context(error::DbGetSnafu)?
                .context(error::AddonNotFoundSnafu { id: local_addon_id })?;
            let addon_dir = service.folder_path_or_active(addon.addon_folder_id).await?;

            // Delete from filesystem
            let full_path = addon_dir.join(&addon.directory);
            if full_path.exists() {
                fs::remove_dir_all(&full_path).context(error::AddonDeleteSnafu {
                    dir: full_path.clone(),
                })?;
            }

            // DB records are cascade-deleted when we delete the local_addon row
            LocalAddon::Entity::find_by_id(local_addon_id)
                .one(&service.db)
                .await
                .context(error::DbGetSnafu)?
                .context(error::AddonNotFoundSnafu { id: local_addon_id })?
                .into_active_model()
                .delete(&service.db)
                .await
                .context(error::DbDeleteSnafu)?;

            info!(
                "Uninstalled local addon '{}' ({})",
                addon.title, addon.directory
            );
            Ok(())
        }
    }

    /// Uninstall a git-tracked addon by removing its directory and DB records.
    pub async fn uninstall_git_addon(&self, git_addon_id: i64) -> Result<()> {
        let service = self.clone();
        {
            // Get the addon directory name and the folder it belongs to
            let addon = GitAddon::Entity::find_by_id(git_addon_id)
                .one(&service.db)
                .await
                .context(error::DbGetSnafu)?
                .context(error::AddonNotFoundSnafu { id: git_addon_id })?;
            let addon_dir = service.folder_path_or_active(addon.addon_folder_id).await?;

            // Delete from filesystem
            let full_path = addon_dir.join(&addon.directory);
            if full_path.exists() {
                fs::remove_dir_all(&full_path).context(error::AddonDeleteSnafu {
                    dir: full_path.clone(),
                })?;
            }

            // DB records are cascade-deleted when we delete the git_addon row
            GitAddon::Entity::find_by_id(git_addon_id)
                .one(&service.db)
                .await
                .context(error::DbGetSnafu)?
                .context(error::AddonNotFoundSnafu { id: git_addon_id })?
                .into_active_model()
                .delete(&service.db)
                .await
                .context(error::DbDeleteSnafu)?;

            info!(
                "Uninstalled git addon '{}' ({})",
                addon.title, addon.directory
            );
            Ok(())
        }
    }

    /// Promote a local addon to a managed ESOUI addon by linking its directory to
    /// an existing ESOUI addon entry. This creates an `installed_addon` record and
    /// removes the local addon records. The directory itself is NOT moved or renamed.
    pub async fn promote_local_to_esoui(
        &self,
        local_addon_id: i64,
        esoui_addon_id: i64,
    ) -> Result<()> {
        let db = self.db.clone();
        let service = self.clone();
        {
            // The local addon's folder wins over the active one.
            let local_addon = LocalAddon::Entity::find_by_id(local_addon_id)
                .one(&db)
                .await
                .context(error::DbGetSnafu)?
                .context(error::AddonNotFoundSnafu { id: local_addon_id })?;
            let folder_id = match local_addon.addon_folder_id {
                Some(id) => id,
                None => service.active_folder_id_required().await?,
            };

            // Verify the ESOUI addon exists and fetch its details
            let esoui_addon = DbAddon::Entity::find_by_id(esoui_addon_id)
                .one(&db)
                .await
                .context(error::DbGetSnafu)?
                .context(error::AddonNotFoundSnafu { id: esoui_addon_id })?;

            // Create the installed_addon record (upsert on conflict)
            InstalledAddon::Entity::insert(InstalledAddon::ActiveModel {
                addon_id: ActiveValue::Set(esoui_addon_id),
                version: ActiveValue::Set(esoui_addon.version.clone()),
                date: ActiveValue::Set(esoui_addon.date.clone()),
                addon_folder_id: ActiveValue::Set(folder_id),
            })
            .on_conflict(
                OnConflict::columns([
                    InstalledAddon::Column::AddonId,
                    InstalledAddon::Column::AddonFolderId,
                ])
                .update_columns([
                    InstalledAddon::Column::Date,
                    InstalledAddon::Column::Version,
                ])
                .to_owned(),
            )
            .exec(&db)
            .await
            .context(error::DbPutSnafu)?;

            // Delete installed_local_addon record (if any)
            InstalledLocalAddon::Entity::delete_many()
                .filter(InstalledLocalAddon::Column::LocalAddonId.eq(local_addon_id))
                .exec(&db)
                .await
                .context(error::DbDeleteSnafu)?;

            // Delete the local_addon record (cascade handles children)
            let local_title = local_addon.title.clone();
            let local_directory = local_addon.directory.clone();

            local_addon
                .into_active_model()
                .delete(&db)
                .await
                .context(error::DbDeleteSnafu)?;

            info!(
                "Promoted local addon '{}' ({}) to ESOUI addon {} (#{})",
                local_title, local_directory, esoui_addon.name, esoui_addon_id
            );
            Ok(())
        }
    }

    /// Pull a specific git repository and update metadata.
    pub async fn pull_git_repo(&self, repo_id: i64) -> Result<()> {
        let service = self.clone();
        {
            let repo = GitRepo::Entity::find_by_id(repo_id)
                .one(&service.db)
                .await
                .context(error::DbGetSnafu)?
                .context(error::AddonNotFoundSnafu { id: repo_id })?;

            // The repository path is relative to the folder it belongs to,
            // which is not necessarily the currently active folder.
            let base_dir = match AddonFolders::Entity::find_by_id(repo.addon_folder_id)
                .one(&service.db)
                .await
                .context(error::DbGetSnafu)?
            {
                Some(folder) => PathBuf::from(folder.path),
                None => service.get_active_addon_dir().await?,
            };
            let repo_path = base_dir.join(&repo.path);
            if !repo_path.exists() {
                Err(error::Error::AddonNotFound { id: repo_id })?;
            }

            // Pull the repository off the async runtime.
            let pull_path = repo_path.clone();
            tokio::task::spawn_blocking(move || git::pull_repository(&pull_path))
                .await
                .map_err(|error| error::Error::TaskJoin {
                    message: error.to_string(),
                })??;

            // Update last_updated timestamp
            let now = chrono::Utc::now().to_rfc3339();
            let repo_url = repo.url.clone();
            let mut active: GitRepo::ActiveModel = repo.into_active_model();
            active.last_updated = ActiveValue::Set(Some(now));
            active
                .update(&service.db)
                .await
                .context(error::DbPutSnafu)?;

            info!("Pulled Git repository '{}' (id={})", repo_url, repo_id);
            Ok(())
        }
    }
}
