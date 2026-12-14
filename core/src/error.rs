use snafu::{Backtrace, Snafu};
use std::{io, path::PathBuf, process::ExitStatus};

#[derive(Debug, Snafu)]
#[snafu(visibility(pub(crate)))]
pub enum Error {
    #[snafu(display("Unable to read configuration from {}: {}", path.display(), source))]
    ReadConfiguration { source: io::Error, path: PathBuf },

    #[snafu(display("Unable to write result to {}: {}", path.display(), source))]
    WriteResult { source: io::Error, path: PathBuf },

    #[snafu(display("Unable to load config at {}: {}", path.display(), source))]
    ConfigLoad { source: io::Error, path: PathBuf },

    #[snafu(display("Unable to parse config at {}: {}", path.display(), source))]
    ConfigParse {
        source: serde_json::Error,
        path: PathBuf,
    },

    #[snafu(display("Unable to serialize config at {}: {}", path.display(), source))]
    ConfigWriteFormat {
        source: serde_json::Error,
        path: PathBuf,
    },

    #[snafu(display("Unable to write config at {}: {}", path.display(), source))]
    ConfigWrite { source: io::Error, path: PathBuf },

    #[snafu(display("DbGet error: {}", source))]
    DbGet { source: sea_orm::DbErr },

    #[snafu(display("DbPut error: {}", source))]
    DbPutError {
        source: sea_orm::DbErr,
        backtrace: Backtrace,
    },

    #[snafu(display("DbPut error but not NonRecordNotInserted"))]
    NonRecordNotInserted {
        // backtrace: Backtrace
    },

    #[snafu(display("DbDelete error: {}", source))]
    DbDelete { source: sea_orm::DbErr },

    #[snafu(display("Error '{}' getting url {}: {}", get_status_code(source), url, source))]
    ApiGetUrl { source: reqwest::Error, url: String },

    #[snafu(display("Error parsing response from url {}: {}", url, source))]
    ApiParseResponse { source: reqwest::Error, url: String },

    #[snafu(display("Empty response from url {}", url))]
    ApiEmptyResponse { url: String },

    #[snafu(display("Error deserializing response from url {}: {}", url, source))]
    ApiDeserialize {
        source: serde_json::Error,
        url: String,
    },

    #[snafu(display("AddOn site returned error '{}' for url {}", message, url))]
    ApiUpstream { url: String, message: String },

    #[snafu(display("Error with addon directory metadata {}: {}", dir.display(), source))]
    AddonDirMetadata { source: io::Error, dir: PathBuf },

    #[snafu(display("Error reading addon directory {}: {}", dir.display(), source))]
    AddonDirRead { source: io::Error, dir: PathBuf },

    #[snafu(display("Error with addon metadata file {}: {}", path.display(), source))]
    AddonMetadataFile { source: io::Error, path: PathBuf },

    #[snafu(display("Missing metadata file for addon: {}", addon))]
    AddonMetadataFileMissing { addon: String },

    #[snafu(display("Error deleting addon directory {}: {}", dir.display(), source))]
    AddonDelete { source: io::Error, dir: PathBuf },

    #[snafu(display("Error creating temp file: {}", source))]
    AddonDownloadTmpFile { source: io::Error },

    #[snafu(display("Error reading temp file: {}", source))]
    AddonDownloadTmpFileRead { source: io::Error },

    #[snafu(display("Error writing temp file: {}", source))]
    AddonDownloadTmpFileWrite { source: io::Error },

    #[snafu(display("Error getting zip file: {}", source))]
    AddonDownloadZipCreate { source: zip::result::ZipError },

    #[snafu(display("Error reading zip file at {}: {}", file, source))]
    AddonDownloadZipRead {
        source: zip::result::ZipError,
        file: usize,
    },

    #[snafu(display("Error extracting from zip file at {}: {}", path.display(), source))]
    AddonDownloadZipExtract { source: io::Error, path: PathBuf },

    #[snafu(display(
        "Error with file hash for: {} -> Expected: {} Actual: {}",
        file_name,
        expected_hash,
        actual_hash
    ))]
    AddonDownloadHash {
        file_name: String,
        expected_hash: String,
        actual_hash: String,
    },

    #[snafu(display("HarvestMap-Data needs to be installed before updating pin data"))]
    HarvestMapDataNotInstalled,

    #[snafu(display("Addon {} not found", id))]
    AddonNotFound { id: i64 },

    #[snafu(display("Addon {} has no download URL", id))]
    AddonMissingDownloadUrl { id: i64 },

    #[snafu(display("Unable to run git {} in {}: {}", command, path.display(), source))]
    GitCommandStart {
        source: io::Error,
        command: String,
        path: PathBuf,
    },

    #[snafu(display("git {} failed in {} ({}): {}", command, path.display(), status, stderr))]
    GitCommandFailed {
        command: String,
        path: PathBuf,
        status: ExitStatus,
        stderr: String,
    },

    #[snafu(display("Staged changes in {}; repository was not updated", path.display()))]
    GitStagedChanges { path: PathBuf },

    #[snafu(display("Local commits in {} are not present in upstream; repository was not updated", path.display()))]
    GitLocalCommits { path: PathBuf },

    #[snafu(display("Error reading file at {}: {}", path.display(), source))]
    Io { source: io::Error, path: PathBuf },

    #[snafu(display("Error opening Minion backup zip at {}: {}", path.display(), source))]
    MinionZipArchive {
        source: zip::result::ZipError,
        path: PathBuf,
    },

    #[snafu(display("File '{}' not found in Minion backup zip at {}", name, path.display()))]
    MinionZipFileNotFound { name: String, path: PathBuf },

    #[snafu(display("Error reading '{}' from Minion backup zip at {}: {}", name, path.display(), source))]
    MinionZipFileRead {
        source: zip::result::ZipError,
        name: String,
        path: PathBuf,
    },

    #[snafu(display("Cannot remove default addon folder '{}'", label))]
    AddonFolderIsDefault { label: String },

    #[snafu(display(
        "Cannot remove addon folder '{}': it still has {} associated addon(s)",
        label,
        count
    ))]
    AddonFolderHasAddons { label: String, count: u64 },

    #[snafu(display("Addon folder with ID {} not found", id))]
    AddonFolderNotFound { id: i64 },

    #[snafu(display("No addon folder is configured"))]
    AddonFolderNotConfigured,

    #[snafu(display("Addon folder with path '{}' already exists", path))]
    AddonFolderAlreadyExists { path: String },

    #[snafu(display("Addon folder path '{}' does not exist or is not a directory", path))]
    AddonFolderPathInvalid { path: String },
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

// From: https://github.com/awslabs/tough/blob/develop/tuftool/src/error.rs
// Extracts the status code from a reqwest::Error and converts it to a string to be displayed
fn get_status_code(source: &reqwest::Error) -> String {
    source
        .status()
        .as_ref()
        .map_or("Unknown", reqwest::StatusCode::as_str)
        .to_string()
}
