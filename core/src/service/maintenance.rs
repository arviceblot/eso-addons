//! Split from `service/mod.rs`; shares the service internals.
use super::*;

impl AddonService {
    pub async fn update_ttc_pricetable(&self) -> Result<TtcConfigUpdate> {
        let service = self.clone();
        {
            info!("Updating TTC PriceTable");
            let mut update = TtcConfigUpdate::default();
            let config = service.config();
            let region = &config.ttc_region;

            let mut targets = vec![];
            if *region == TTCRegion::NA || *region == TTCRegion::ALL {
                targets.push((TTC_NA_DOMAIN, config.ttc_na_version));
            }
            if *region == TTCRegion::EU || *region == TTCRegion::ALL {
                targets.push((TTC_EU_DOMAIN, config.ttc_eu_version));
            }

            let mut downloaded = false;
            for (domain, local_version) in targets {
                // Conditional check: skip download when the server PriceTable
                // version matches what we last downloaded. Fall back to
                // downloading if the version can't be fetched.
                let server_version = match service.api.get_ttc_pricetable_version(domain).await {
                    Ok(v) => Some(v),
                    Err(e) => {
                        warn!("Could not fetch TTC version for {domain}: {e}; downloading anyway");
                        None
                    }
                };
                if let (Some(server), Some(local)) = (server_version, local_version)
                    && server == local
                {
                    info!("TTC PriceTable {domain} unchanged (v{server}), skipping download");
                    continue;
                }

                let url = format!("https://{domain}/download/PriceTable");
                match service
                    .base_fs_download_extract(&url, Some("TamrielTradeCentre"), None)
                    .await
                {
                    Ok(_) => {
                        downloaded = true;
                        if domain == TTC_NA_DOMAIN {
                            update.na_version = server_version;
                        } else {
                            update.eu_version = server_version;
                        }
                    }
                    Err(e) => {
                        warn!("TTC PriceTable {domain} download/extract failed: {e}");
                        service.record_error(
                            format!("Updating TTC PriceTable ({domain})"),
                            e.to_string(),
                        );
                        // Still advance the version tracking so a stale local copy
                        // doesn't cause a permanent retry loop on every launch.
                        if domain == TTC_NA_DOMAIN {
                            update.na_version = server_version;
                        } else {
                            update.eu_version = server_version;
                        }
                    }
                }
            }

            if downloaded {
                update.download_last = Some(chrono::Utc::now());
            }
            Ok(update)
        }
    }

    pub async fn update_hm_data(&self) -> Result<HmConfigUpdate> {
        let db = self.db.clone();
        let config = self.config();
        let api = self.api.clone();
        let service = self.clone();
        {
            info!("Updating HarvestMap data...");
            // ensure HarvestMap-Data installed (id: 3034)
            const HMD_ID: i64 = 3034;

            let active_addon_dir = service.get_active_addon_dir().await?;
            let folder_id = service.active_folder_id_required().await?;
            let hmd_addon = InstalledAddon::Entity::find()
                .filter(InstalledAddon::Column::AddonId.eq(HMD_ID))
                .filter(InstalledAddon::Column::AddonFolderId.eq(folder_id))
                .one(&db)
                .await
                .context(error::DbGetSnafu)?;
            ensure!(hmd_addon.is_some(), error::HarvestMapDataNotInstalledSnafu);

            let base_dir = active_addon_dir
                .parent()
                .unwrap_or(&active_addon_dir)
                .to_path_buf();
            let saved_var_dir = base_dir.join("SavedVariables");
            let addon_dir = active_addon_dir.join("HarvestMapData");
            let mut empty_file = addon_dir.join("Main");
            empty_file.push("emptyTable.lua");

            let empty_file_data =
                fs::read_to_string(&empty_file).context(error::IoSnafu { path: &empty_file })?;

            // Refresh a zone at least this often even when local data is
            // unchanged, so community data does not go stale.
            let max_age = chrono::Duration::days(1);
            let now = chrono::Utc::now();
            let mut update = HmConfigUpdate::default();

            // iterate over the different zones
            for zone in ["AD", "EP", "DC", "DLC", "NF"] {
                let file_name = format!("HarvestMap{zone}.lua");

                let sv_file = saved_var_dir.join(&file_name);
                let data = if sv_file.exists() {
                    fs::read_to_string(&sv_file).context(error::IoSnafu { path: &sv_file })?
                } else {
                    format!("Harvest{zone}_SavedVars{}", empty_file_data.as_str())
                };

                // Hash the local data so we can skip the merge when nothing has
                // changed since our last sync.
                let mut hasher = Md5::new();
                hasher.update(data.as_bytes());
                let mut hash = String::with_capacity(32);
                for x in hasher.finalize().iter() {
                    write!(hash, "{x:02x}").unwrap();
                }

                let mut out_file = addon_dir.join("Modules");
                out_file.push(format!("HarvestMap{zone}"));
                out_file.push(&file_name);

                let fresh = config
                    .hm_zone_synced
                    .get(zone)
                    .is_some_and(|t| now.signed_duration_since(*t) < max_age);
                if config.hm_zone_hashes.get(zone).map(String::as_str) == Some(hash.as_str())
                    && out_file.exists()
                    && fresh
                {
                    info!("HarvestMap {zone} unchanged and fresh, skipping");
                    continue;
                }

                info!("Syncing HarvestMap {zone}...");
                let response = api.get_hm_data(data).await?;

                let out_dir = out_file.parent().unwrap_or(Path::new("."));
                if !out_dir.exists() {
                    fs::create_dir_all(out_dir).context(error::IoSnafu { path: out_dir })?;
                }
                let mut tmp =
                    NamedTempFile::new_in(out_dir).context(error::AddonDownloadTmpFileSnafu)?;
                let mut stream = response.bytes_stream();
                while let Some(chunk) = stream.next().await {
                    let chunk =
                        chunk.context(error::ApiParseResponseSnafu { url: "harvestmap" })?;
                    tmp.write_all(&chunk)
                        .context(error::AddonDownloadTmpFileWriteSnafu)?;
                }
                tmp.persist(&out_file)
                    .map_err(|e| e.error)
                    .context(error::WriteResultSnafu { path: out_file })?;

                update.zone_hashes.insert(zone.to_string(), hash);
            }

            if !update.zone_hashes.is_empty() {
                update.synced_at = Some(now);
            }
            info!("Done HarvestMap data!");
            Ok(update)
        }
    }

    pub async fn clear_cache(&self) -> Result<()> {
        // clear download urls
        DbAddon::Entity::update_many()
            .col_expr(DbAddon::Column::Md5, Expr::value(Value::String(None)))
            .col_expr(DbAddon::Column::FileName, Expr::value(Value::String(None)))
            .col_expr(DbAddon::Column::Download, Expr::value(Value::String(None)))
            .exec(&self.db)
            .await
            .context(error::DbPutSnafu)?;
        // clear addon details
        AddonDetail::Entity::delete_many()
            .exec(&self.db)
            .await
            .context(error::DbDeleteSnafu)?;
        Ok(())
    }
}
