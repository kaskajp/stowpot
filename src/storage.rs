use crate::{
    error::Error,
    ids::{AssetId, AudioRenditionId, VideoVariantId},
};
use anyhow::{Context, ensure};
use schemars::JsonSchema;
use serde::Serialize;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::sync::Semaphore;

const DEFAULT_LOCATION: &str = "default";
const DEFAULT_MAX_FILE_BYTES: i64 = 64 * 1024 * 1024 * 1024;
const MAX_ACTIVE_CHUNKS: usize = 8;
pub(crate) const MAX_CHUNK_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Clone)]
pub struct Storage {
    inner: Arc<StorageConfig>,
}

struct StorageConfig {
    locations: BTreeMap<String, PathBuf>,
    max_file_bytes: i64,
    slots: Arc<Semaphore>,
}

#[derive(JsonSchema, Serialize)]
pub(crate) struct Location {
    name: String,
    default: bool,
}

#[derive(JsonSchema, Serialize)]
pub(crate) struct Locations {
    locations: Vec<Location>,
}

impl Storage {
    pub fn from_env() -> anyhow::Result<Self> {
        let locations = match std::env::var("STOWPOT_STORAGE_LOCATIONS") {
            Ok(config) => serde_json::from_str(&config)
                .context("STOWPOT_STORAGE_LOCATIONS must map names to directory paths")?,
            Err(std::env::VarError::NotPresent) => {
                let path = PathBuf::from("data");
                let mut builder = std::fs::DirBuilder::new();
                builder.recursive(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::DirBuilderExt;
                    builder.mode(0o700);
                }
                builder
                    .create(&path)
                    .context("could not create the default data directory")?;
                BTreeMap::from([(DEFAULT_LOCATION.to_owned(), path)])
            }
            Err(error) => return Err(error.into()),
        };
        let max_file_bytes = match std::env::var("STOWPOT_MAX_FILE_BYTES") {
            Ok(limit) => limit
                .parse()
                .context("STOWPOT_MAX_FILE_BYTES must be an integer")?,
            Err(std::env::VarError::NotPresent) => DEFAULT_MAX_FILE_BYTES,
            Err(error) => return Err(error.into()),
        };
        Self::new(locations, max_file_bytes)
    }

    pub fn new(locations: BTreeMap<String, PathBuf>, max_file_bytes: i64) -> anyhow::Result<Self> {
        ensure!(
            locations.contains_key(DEFAULT_LOCATION),
            "storage configuration requires a default location"
        );
        ensure!(max_file_bytes > 0, "maximum file size must be positive");
        ensure!(
            locations.keys().all(|name| !name.is_empty()
                && name.len() <= 32
                && name.bytes().all(|byte| byte.is_ascii_lowercase()
                    || byte.is_ascii_digit()
                    || matches!(byte, b'-' | b'_'))),
            "storage location names must be 1 to 32 lowercase letters, digits, hyphens, or underscores"
        );
        ensure!(
            locations
                .values()
                .all(|directory| !directory.as_os_str().is_empty()),
            "storage paths must not be empty"
        );
        Ok(Self {
            inner: Arc::new(StorageConfig {
                locations,
                max_file_bytes,
                slots: Arc::new(Semaphore::new(MAX_ACTIVE_CHUNKS)),
            }),
        })
    }

    pub(crate) fn list(&self) -> Locations {
        Locations {
            locations: self
                .inner
                .locations
                .keys()
                .map(|name| Location {
                    name: name.clone(),
                    default: name == DEFAULT_LOCATION,
                })
                .collect(),
        }
    }

    pub(crate) fn select(&self, requested: Option<&str>, size: i64) -> Result<&str, Error> {
        if size < 0 {
            return Err(Error::Invalid("size_bytes must be nonnegative"));
        }
        if size > self.inner.max_file_bytes {
            return Err(Error::TooLarge);
        }
        let name = requested.unwrap_or(DEFAULT_LOCATION);
        self.inner
            .locations
            .get_key_value(name)
            .map(|(name, _)| name.as_str())
            .ok_or(Error::Invalid("unknown storage location"))
    }

    pub(crate) fn directory(&self, name: &str) -> Result<&Path, Error> {
        self.inner
            .locations
            .get(name)
            .map(PathBuf::as_path)
            .ok_or(Error::StorageUnavailable)
    }

    pub(crate) fn configured_locations(&self) -> impl Iterator<Item = (&str, &Path)> {
        self.inner
            .locations
            .iter()
            .map(|(name, path)| (name.as_str(), path.as_path()))
    }

    pub(crate) fn permit(&self) -> Result<tokio::sync::OwnedSemaphorePermit, Error> {
        self.inner
            .slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| Error::UploadBusy)
    }

    pub(crate) fn file_path(directory: &Path, id: AssetId) -> PathBuf {
        directory.join(format!("{id}.staged"))
    }

    pub(crate) fn thumbnail_path(directory: &Path, id: AssetId) -> PathBuf {
        directory.join(format!("{id}.thumbnail.jpg"))
    }

    pub(crate) fn audio_path(directory: &Path, id: AudioRenditionId) -> PathBuf {
        directory.join(format!("{id}.audio.m4a"))
    }

    pub(crate) fn video_path(directory: &Path, id: VideoVariantId) -> PathBuf {
        directory.join(format!("{id}.hls"))
    }

    pub(crate) async fn publish_file(
        temporary: &Path,
        path: &Path,
        directory: &Path,
    ) -> std::io::Result<()> {
        let file = tokio::fs::File::options()
            .write(true)
            .open(temporary)
            .await?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(std::fs::Permissions::from_mode(0o600))
                .await?;
        }
        file.sync_all().await?;
        drop(file);
        tokio::fs::rename(temporary, path).await?;
        Self::sync_directory(directory).await
    }

    pub(crate) async fn sync_directory(directory: &Path) -> std::io::Result<()> {
        #[cfg(unix)]
        tokio::fs::File::open(directory).await?.sync_all().await?;
        #[cfg(not(unix))]
        let _ = directory;
        Ok(())
    }
}
