use crate::CHUNK_BYTES;
use anyhow::{Context, ensure};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{BufReader, Read, Write},
    path::{Component, Path, PathBuf},
};
use stowpot::ids::{AssetId, ItemId};
use uuid::Uuid;

const SESSION_VERSION: u32 = 1;

pub(super) struct Session {
    manifest: Manifest,
    checkpoints: PathBuf,
    pub(super) resumed: bool,
    _lock: File,
}

#[derive(Deserialize, Serialize)]
struct Manifest {
    version: u32,
    id: ImportId,
    source: PathBuf,
    url: String,
    storage_location: String,
}

#[derive(Deserialize, Serialize)]
#[serde(transparent)]
pub(super) struct ImportId(Uuid);

impl std::fmt::Display for ImportId {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(formatter)
    }
}

#[derive(Deserialize, Serialize)]
pub(super) struct Checkpoint {
    relative_path: String,
    source: SourceStamp,
    pub(super) chunks: Vec<[u8; 32]>,
    pub(super) uploaded: Option<Uploaded>,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
pub(super) struct Uploaded {
    pub(super) item_id: ItemId,
    pub(super) asset_id: AssetId,
}

pub(super) struct MissingSource {
    pub(super) relative_path: String,
    pub(super) uploaded: Option<Uploaded>,
}

#[derive(Deserialize, Eq, PartialEq, Serialize)]
struct SourceStamp {
    bytes: u64,
    modified: DateTime<Utc>,
}

impl Session {
    pub(super) fn open(
        directory: &Path,
        source: PathBuf,
        url: &str,
        storage_location: &str,
    ) -> anyhow::Result<Self> {
        let absolute = std::path::absolute(directory)?;
        // Check the existing ancestor before creating anything under the source tree.
        let ancestor = absolute
            .ancestors()
            .find(|path| path.exists())
            .context("could not locate the parent of the session directory")?;
        let mut projected = ancestor.canonicalize()?;
        for component in absolute.strip_prefix(ancestor)?.components() {
            match component {
                Component::ParentDir => {
                    projected.pop();
                }
                Component::Normal(name) => projected.push(name),
                _ => {}
            }
        }
        ensure!(
            !projected.starts_with(&source),
            "session directory must be outside the source directory"
        );
        private_directory(&projected)?;
        let directory = projected.canonicalize()?;
        ensure!(
            !directory.starts_with(&source),
            "session directory must be outside the source directory"
        );
        let lock = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(directory.join("lock"))?;
        lock.try_lock()
            .context("could not lock the import session")?;

        let manifest_path = directory.join("session.json");
        let checkpoints = directory.join("files");
        let previous = read_json::<Manifest>(&manifest_path)?;
        let resumed = previous.is_some();
        let manifest = match previous {
            Some(manifest) => {
                ensure!(
                    manifest.version == SESSION_VERSION,
                    "unsupported import session version"
                );
                ensure!(
                    manifest.source == source
                        && manifest.url == url
                        && manifest.storage_location == storage_location,
                    "this session belongs to a different source folder, API URL, or storage location"
                );
                ensure!(
                    checkpoints.is_dir(),
                    "import session checkpoint directory is missing"
                );
                manifest
            }
            None => {
                for entry in directory.read_dir()? {
                    let entry = entry?;
                    ensure!(
                        entry.file_name() == "lock"
                            || entry
                                .file_name()
                                .to_string_lossy()
                                .starts_with(".stowpot-checkpoint-")
                            || (entry.file_name() == "files"
                                && entry.path().is_dir()
                                && entry.path().read_dir()?.next().is_none()),
                        "choose an empty directory for a new import session"
                    );
                }
                private_directory(&checkpoints)?;
                let manifest = Manifest {
                    version: SESSION_VERSION,
                    id: ImportId(Uuid::now_v7()),
                    source,
                    url: url.to_owned(),
                    storage_location: storage_location.to_owned(),
                };
                write_json(&manifest_path, &manifest)?;
                manifest
            }
        };
        Ok(Self {
            manifest,
            checkpoints,
            resumed,
            _lock: lock,
        })
    }

    pub(super) fn id(&self) -> &ImportId {
        &self.manifest.id
    }

    pub(super) fn source(&self) -> &Path {
        &self.manifest.source
    }

    pub(super) fn key(&self, relative_path: &str) -> String {
        let path_hash = hex::encode(Sha256::digest(relative_path.as_bytes()));
        format!("folder-import:{}:{path_hash}", self.manifest.id.0)
    }

    pub(super) fn checkpoint_path(&self, relative_path: &str) -> PathBuf {
        let path_hash = hex::encode(Sha256::digest(relative_path.as_bytes()));
        self.checkpoints.join(format!("{path_hash}.json"))
    }

    pub(super) fn missing_sources(
        &self,
    ) -> anyhow::Result<impl Iterator<Item = anyhow::Result<MissingSource>> + '_> {
        Ok(self
            .checkpoints
            .read_dir()?
            .filter_map(|entry| self.missing_source(entry).transpose()))
    }

    fn missing_source(
        &self,
        entry: std::io::Result<fs::DirEntry>,
    ) -> anyhow::Result<Option<MissingSource>> {
        let path = entry?.path();
        if path.extension().and_then(|extension| extension.to_str()) != Some("json") {
            return Ok(None);
        }
        let Some(checkpoint) = read_json::<Checkpoint>(&path)? else {
            return Ok(None);
        };
        let relative = Path::new(&checkpoint.relative_path);
        ensure!(
            !checkpoint.relative_path.is_empty()
                && relative
                    .components()
                    .all(|part| matches!(part, Component::Normal(_)))
                && self.checkpoint_path(&checkpoint.relative_path) == path,
            "invalid source path in import checkpoint"
        );
        let source = self.source().join(relative);
        if source.is_file()
            && source
                .canonicalize()
                .is_ok_and(|resolved| resolved == source)
        {
            return Ok(None);
        }
        Ok(Some(MissingSource {
            relative_path: checkpoint.relative_path,
            uploaded: checkpoint.uploaded,
        }))
    }
}

impl Checkpoint {
    pub(super) fn prepare(
        path: &Path,
        source: &Path,
        relative_path: &str,
        checkpoint_path: &Path,
    ) -> anyhow::Result<(File, Self)> {
        ensure!(
            path.canonicalize()? == path && path.starts_with(source),
            "source path changed during discovery"
        );
        let mut file = File::open(path)?;
        let stamp = SourceStamp::read(&file)?;
        let checkpoint = match read_json::<Self>(checkpoint_path)? {
            Some(checkpoint) => {
                ensure!(
                    checkpoint.relative_path == relative_path,
                    "checkpoint is for a different file"
                );
                ensure!(
                    checkpoint.source == stamp,
                    "source file changed since this session first saw it"
                );
                ensure!(
                    checkpoint.chunks.len() as u64
                        == stamp.bytes.div_ceil(CHUNK_BYTES as u64).max(1),
                    "invalid checkpoint chunk count"
                );
                checkpoint
            }
            None => {
                let mut chunks = Vec::new();
                let mut remaining = stamp.bytes;
                let mut buffer = vec![0; remaining.min(CHUNK_BYTES as u64) as usize];
                loop {
                    let length = remaining.min(CHUNK_BYTES as u64) as usize;
                    file.read_exact(&mut buffer[..length])?;
                    chunks.push(Sha256::digest(&buffer[..length]).into());
                    remaining -= length as u64;
                    if remaining == 0 {
                        break;
                    }
                }
                ensure!(
                    SourceStamp::read(&file)? == stamp,
                    "source file changed while recording its upload snapshot"
                );
                let checkpoint = Self {
                    relative_path: relative_path.to_owned(),
                    source: stamp,
                    chunks,
                    uploaded: None,
                };
                checkpoint.save(checkpoint_path)?;
                checkpoint
            }
        };
        Ok((file, checkpoint))
    }

    pub(super) fn size(&self) -> u64 {
        self.source.bytes
    }

    pub(super) fn save(&self, path: &Path) -> anyhow::Result<()> {
        write_json(path, self)
    }
}

impl SourceStamp {
    fn read(file: &File) -> anyhow::Result<Self> {
        let metadata = file.metadata()?;
        ensure!(metadata.is_file(), "source is no longer a regular file");
        i64::try_from(metadata.len()).context("file exceeds the API's size range")?;
        Ok(Self {
            bytes: metadata.len(),
            modified: metadata.modified()?.into(),
        })
    }
}

fn private_directory(path: &Path) -> std::io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)
}

fn read_json<T: DeserializeOwned>(path: &Path) -> anyhow::Result<Option<T>> {
    match File::open(path) {
        Ok(file) => Ok(Some(serde_json::from_reader(BufReader::new(file))?)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn write_json(path: &Path, contents: &impl Serialize) -> anyhow::Result<()> {
    let directory = path
        .parent()
        .context("checkpoint has no parent directory")?;
    let mut temp = tempfile::Builder::new()
        .prefix(".stowpot-checkpoint-")
        .tempfile_in(directory)?;
    serde_json::to_writer(&mut temp, contents)?;
    temp.flush()?;
    temp.as_file().sync_all()?;
    temp.persist(path)?;
    #[cfg(unix)]
    File::open(directory)?.sync_all()?;
    Ok(())
}
