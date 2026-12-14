use reqwest::Response;
use serde::de::Error;
use serde::{Deserialize, Deserializer};
use snafu::ResultExt;

use chrono::prelude::*;
use tracing::info;

use crate::config::Config;
use crate::error::{self, Result};

/// https://api.mmoui.com/v3/globalconfig.json
const GLOBAL_CONFIG: &str = "globalconfig.json";
/// https://api.mmoui.com/v3/game/ESO/gameconfig.json
const GAME_ID: &str = "ESO";
/// Current configuration for v3 API
const ENDPOINT_URL: &str = "https://api.mmoui.com/v3";
/// User-Agent expected by the TamrielTradeCentre upload/version endpoints.
const TTC_USER_AGENT: &str = "TamrielTradeCentreClient/1.0.0";

#[derive(Debug, Clone)]
pub struct ApiClient {
    endpoint_url: String,
    pub client: reqwest::Client,
    game_config_url: String,
    pub file_list_url: String,
    pub file_details_url: String,
    pub list_files_url: String,
    pub category_list_url: String,
}

impl Default for ApiClient {
    fn default() -> Self {
        Self::new(ENDPOINT_URL)
    }
}

impl ApiClient {
    pub fn new(endpoint_url: &str) -> ApiClient {
        let client = reqwest::Client::builder()
            .use_rustls_tls()
            .gzip(true)
            .user_agent(concat!("ESO Addon Manager/", env!("CARGO_PKG_VERSION")))
            .build()
            .unwrap();
        ApiClient {
            endpoint_url: endpoint_url.to_string(),
            client,
            game_config_url: "".to_string(),
            file_list_url: "".to_string(),
            file_details_url: "".to_string(),
            list_files_url: "".to_string(),
            category_list_url: "".to_string(),
        }
    }

    pub async fn update_endpoints(&mut self) -> Result<()> {
        let req_url = format!("{}/{}", self.endpoint_url, GLOBAL_CONFIG);
        let res = self.req_url::<GlobalConfig>(&req_url).await?;
        for game in res.games {
            if game.game_id == GAME_ID {
                self.game_config_url = game.game_config;
                break;
            }
        }
        // update game endpoints
        self.get_game_config().await?;
        Ok(())
    }

    pub fn update_endpoints_from_config(&mut self, config: &Config) {
        config.file_list.clone_into(&mut self.file_list_url);
        config.file_details.clone_into(&mut self.file_details_url);
        config.list_files.clone_into(&mut self.list_files_url);
        config.category_list.clone_into(&mut self.category_list_url);
    }

    pub async fn get_file_list(&mut self) -> Result<Vec<FileListItem>> {
        // Download and parse addon list
        let res = self
            .req_url::<Vec<FileListItem>>(&self.file_list_url)
            .await?;
        Ok(res)
    }

    pub async fn get_file_details(&self, id: i64) -> Result<FileDetails> {
        let req_url = format!("{}{}.json", self.file_details_url, id);
        let res = self.req_url::<Vec<FileDetails>>(&req_url).await?;
        res.into_iter()
            .next()
            .ok_or_else(|| error::Error::ApiEmptyResponse { url: req_url })
    }

    pub async fn download_file(&self, url: &str) -> Result<Response> {
        info!("Downloading: {url}");
        let response = self
            .client
            .get(url)
            .send()
            .await
            .context(error::ApiGetUrlSnafu { url })?;
        Ok(response)
    }

    pub async fn get_categories(&self) -> Result<Vec<Category>> {
        self.req_url::<Vec<Category>>(&self.category_list_url).await
    }

    pub async fn get_hm_data(&self, data: String) -> Result<Response> {
        // The HarvestMap sync service only speaks plain HTTP on this port:
        // TLS on :8081 fails with "wrong version number", so this cannot be
        // upgraded to HTTPS without a server-side change.
        let url = "http://harvestmap.binaryvector.net:8081";
        self.client
            .post(url)
            .body(data)
            .send()
            .await
            .context(error::ApiGetUrlSnafu { url })
    }

    pub async fn get_ttc_pricetable_version(&self, domain: &str) -> Result<u64> {
        let url = format!("https://{domain}/api/GetTradeClientVersion");
        let resp: TradeClientVersion = self
            .client
            .get(&url)
            .header(reqwest::header::USER_AGENT, TTC_USER_AGENT)
            .send()
            .await
            .context(error::ApiGetUrlSnafu { url: url.as_str() })?
            .json()
            .await
            .context(error::ApiParseResponseSnafu { url: url.as_str() })?;
        Ok(resp.price_table_version)
    }

    async fn get_game_config(&mut self) -> Result<()> {
        let res = self.req_url::<EsoApiFeeds>(&self.game_config_url).await?;
        self.file_list_url = res.api_feeds.file_list;
        self.file_details_url = res.api_feeds.file_details;
        self.list_files_url = res.api_feeds.list_files;
        self.category_list_url = res.api_feeds.category_list;

        Ok(())
    }

    async fn req_url<T: serde::de::DeserializeOwned>(&self, url: &str) -> Result<T> {
        info!("Requesting: {url}");
        let bytes = self
            .client
            .get(url)
            .send()
            .await
            .context(error::ApiGetUrlSnafu { url })?
            .bytes()
            .await
            .context(error::ApiParseResponseSnafu { url })?;

        if let Ok(err) = serde_json::from_slice::<EsoApiError>(&bytes) {
            return error::ApiUpstreamSnafu {
                url,
                message: err.error,
            }
            .fail();
        }

        serde_json::from_slice(&bytes).context(error::ApiDeserializeSnafu { url })
    }
}

#[derive(Deserialize)]
struct TradeClientVersion {
    #[serde(rename = "PriceTableVersion")]
    price_table_version: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EsoApiError {
    #[serde(rename = "ERROR")]
    error: String,
}

#[derive(Deserialize)]
pub struct Category {
    #[serde(rename = "UICATID")]
    pub id: String,
    #[serde(rename = "UICATTitle")]
    pub title: String,
    #[serde(rename = "UICATICON")]
    /// Icon file download URL, usually jpg
    pub icon: String,
    #[serde(rename = "UICATFileCount")]
    pub file_count: String,
    #[serde(rename = "UICATParentIDs")]
    pub parent_ids: Vec<String>,
}

#[derive(Deserialize, Clone)]
pub struct FileDetails {
    #[serde(rename = "UID")]
    pub id: String,
    #[serde(rename = "UICATID")]
    pub category: String,
    #[serde(rename = "UIVersion")]
    pub version: String,
    #[serde(rename = "UIDate", deserialize_with = "convert_date")]
    pub date: DateTime<Utc>,
    #[serde(rename = "UIMD5")]
    pub md5: String,
    #[serde(rename = "UIFileName")]
    pub file_name: String,
    #[serde(rename = "UIDownload")]
    pub download_url: String,
    #[serde(rename = "UIPending")]
    pub pending: String,
    #[serde(rename = "UIName")]
    pub name: String,
    #[serde(rename = "UIAuthorName")]
    pub author_name: String,
    #[serde(rename = "UIDescription")]
    pub description: String,
    #[serde(rename = "UIChangeLog")]
    pub change_log: String,
    #[serde(rename = "UIHitCount")]
    pub hit_count: String,
    #[serde(rename = "UIHitCountMonthly")]
    pub hit_count_monthly: String,
    #[serde(rename = "UIFavoriteTotal")]
    pub favorite_total: String,
}

#[derive(Deserialize)]
pub struct Compatibility {
    pub version: String,
    pub name: String,
}

#[derive(Deserialize)]
pub struct FileListItem {
    #[serde(rename = "UID")]
    pub id: String,
    #[serde(rename = "UICATID")]
    pub category: String,
    #[serde(rename = "UIVersion")]
    pub version: String,
    #[serde(rename = "UIDate", deserialize_with = "convert_date")]
    pub date: DateTime<Utc>,
    #[serde(rename = "UIName")]
    pub name: String,
    #[serde(rename = "UIAuthorName")]
    pub author_name: String,
    #[serde(rename = "UIFileInfoURL")]
    pub file_info_url: String,
    #[serde(rename = "UIDownloadTotal")]
    pub download_total: String,
    #[serde(rename = "UIDownloadMonthly")]
    pub download_monthly: String,
    #[serde(rename = "UIFavoriteTotal")]
    pub favorite_total: String,
    /// Game version compatibility.
    /// In the form:
    /// ```json
    /// "UICompatibility": [
    ///   {
    ///     "version": "9.2.5",
    ///     "name": "Endless Archive"
    ///   }
    /// ],
    /// ```
    #[serde(rename = "UICompatibility")]
    pub compatibility: Option<Vec<Compatibility>>,
    #[serde(rename = "UIDir")]
    pub directories: Vec<String>,
    // Screenshot thumbnail URLs
    #[serde(rename = "UIIMG_Thumbs")]
    pub image_thumbnails: Option<Vec<String>>,
    // Screenshot URLs
    #[serde(rename = "UIIMGs")]
    pub images: Option<Vec<String>>,
}

fn convert_date<'de, D>(deserializer: D) -> Result<DateTime<Utc>, D::Error>
where
    D: Deserializer<'de>,
{
    let s: u64 = Deserialize::deserialize(deserializer)?;
    let millis: i64 = s
        .try_into()
        .map_err(|_| D::Error::custom("timestamp out of range"))?;
    DateTime::from_timestamp_millis(millis).ok_or_else(|| D::Error::custom("invalid timestamp"))
}

#[derive(Deserialize)]
pub struct EsoGameConfig {
    #[serde(rename = "FileList")]
    pub file_list: String,
    #[serde(rename = "FileDetails")]
    pub file_details: String,
    #[serde(rename = "ListFiles")]
    pub list_files: String,
    #[serde(rename = "CategoryList")]
    pub category_list: String,
}

#[derive(Deserialize)]
pub struct EsoApiFeeds {
    #[serde(rename = "APIFeeds")]
    pub api_feeds: EsoGameConfig,
}

#[derive(Deserialize)]
pub struct GameConfig {
    #[serde(rename = "GameID")]
    pub game_id: String,
    #[serde(rename = "GameConfig")]
    pub game_config: String,
}

#[derive(Deserialize)]
pub struct GlobalConfig {
    #[serde(rename = "GAMES")]
    pub games: Vec<GameConfig>,
}
