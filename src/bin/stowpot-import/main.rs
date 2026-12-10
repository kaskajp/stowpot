mod api;
mod session;

use anyhow::{Context, ensure};
use api::{Api, Asset, Status};
use clap::Parser;
use futures_util::{StreamExt, stream};
use reqwest::Url;
use serde::Serialize;
use session::{Checkpoint, ImportId, Session, Uploaded};
use sha2::{Digest, Sha256};
use std::{
    io::Write,
    path::{Path, PathBuf},
};
use stowpot::ids::{AssetId, ItemId};
use tokio::{
    fs::File,
    io::{AsyncReadExt, AsyncSeekExt},
    sync::mpsc,
};
use walkdir::{DirEntry, WalkDir};

const CHUNK_BYTES: usize = 8 * 1024 * 1024;

#[derive(Parser)]
#[command(version, about = "Import a local folder through the Stowpot REST API")]
struct Args {
    directory: PathBuf,
    #[arg(long)]
    session: PathBuf,
    #[arg(long, default_value = "http://127.0.0.1:8080")]
    url: Url,
    #[arg(long, default_value = "default")]
    storage_location: String,
    #[arg(long, default_value_t = 4, value_parser = clap::value_parser!(u16).range(1..=8))]
    jobs: u16,
}

#[derive(Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
enum Event<'a> {
    File {
        path: &'a str,
        item_id: ItemId,
        asset_id: AssetId,
        status: Status,
        uploaded_bytes: u64,
        resumed_from: u64,
    },
    Progress {
        path: &'a str,
        uploaded_bytes: u64,
        size_bytes: u64,
    },
    Failed {
        path: &'a str,
        error: String,
    },
    Skipped {
        path: &'a str,
    },
    Summary {
        session_id: &'a ImportId,
        #[serde(flatten)]
        counts: Summary,
    },
}

#[derive(Default, Serialize)]
struct Summary {
    ready_files: u64,
    processing_files: u64,
    failed_files: u64,
    skipped_entries: u64,
    uploaded_bytes: u128,
}

enum EntryOutcome {
    Skipped(PathBuf),
    Failed(PathBuf, anyhow::Error),
    Uploaded {
        relative_path: String,
        asset: Asset,
        resumed_from: u64,
    },
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    let source = args
        .directory
        .canonicalize()
        .context("open the source directory")?;
    ensure!(source.is_dir(), "the source must be a directory");
    let token =
        std::env::var("STOWPOT_TOKEN").context("set STOWPOT_TOKEN to an authorized token")?;
    let api = Api::new(args.url, token)?;
    api.check_location(&args.storage_location).await?;
    let session = Session::open(
        &args.session,
        source,
        api.base().as_str(),
        &args.storage_location,
    )?;
    api.open_import(session.id()).await?;

    let (send, receive) = mpsc::channel(usize::from(args.jobs) * 2);
    let root = session.source().to_owned();
    let walker = tokio::task::spawn_blocking(move || {
        for entry in WalkDir::new(root).min_depth(1).follow_links(false) {
            if matches!(&entry, Ok(entry) if entry.file_type().is_dir()) {
                continue;
            }
            if send.blocking_send(entry).is_err() {
                break;
            }
        }
    });

    let entries = stream::unfold(receive, |mut receive| async {
        receive.recv().await.map(|entry| (entry, receive))
    });
    let outcomes = entries
        .map(|entry| process_entry(entry, &api, &session, &args.storage_location))
        .buffer_unordered(usize::from(args.jobs));
    tokio::pin!(outcomes);
    let mut counts = Summary::default();
    while let Some(outcome) = outcomes.next().await {
        match outcome {
            EntryOutcome::Skipped(path) => {
                counts.skipped_entries += 1;
                emit(Event::Skipped {
                    path: &path.to_string_lossy(),
                })?;
            }
            EntryOutcome::Failed(path, error) => {
                counts.failed_files += 1;
                emit(Event::Failed {
                    path: &path.to_string_lossy(),
                    error: format!("{error:#}"),
                })?;
            }
            EntryOutcome::Uploaded {
                relative_path,
                asset,
                resumed_from,
            } => {
                match asset.status {
                    Status::Ready => counts.ready_files += 1,
                    Status::Quarantined => counts.processing_files += 1,
                    Status::Rejected | Status::ScanFailed | Status::Uploading => {
                        counts.failed_files += 1
                    }
                }
                counts.uploaded_bytes += u128::from(asset.uploaded_bytes);
                emit(Event::File {
                    path: &relative_path,
                    item_id: asset.item_id,
                    asset_id: asset.id,
                    status: asset.status,
                    uploaded_bytes: asset.uploaded_bytes,
                    resumed_from,
                })?;
            }
        }
    }
    walker.await?;
    if session.resumed {
        for source in session.missing_sources()? {
            let source = source?;
            if let Some(uploaded) = source.uploaded {
                if let Some(asset) = api.find_uploaded(uploaded).await? {
                    api.register_import_file(session.id(), &source.relative_path, asset.id)
                        .await?;
                }
                continue;
            }
            counts.failed_files += 1;
            emit(Event::Failed {
                path: &source.relative_path,
                error: "unfinished upload source is missing or is no longer a regular file"
                    .to_owned(),
            })?;
        }
    }
    let failed = counts.failed_files;
    emit(Event::Summary {
        session_id: session.id(),
        counts,
    })?;
    ensure!(failed == 0, "import has {failed} failed entries");
    Ok(())
}

async fn process_entry(
    entry: Result<DirEntry, walkdir::Error>,
    api: &Api,
    session: &Session,
    storage_location: &str,
) -> EntryOutcome {
    let entry = match entry {
        Ok(entry) => entry,
        Err(error) => {
            let path = error
                .path()
                .and_then(|path| path.strip_prefix(session.source()).ok())
                .unwrap_or_else(|| Path::new("."))
                .to_owned();
            return EntryOutcome::Failed(path, error.into());
        }
    };
    let is_file = entry.file_type().is_file();
    let path = entry.into_path();
    let relative_path = path.strip_prefix(session.source()).unwrap_or(&path);
    if !is_file {
        return EntryOutcome::Skipped(relative_path.to_owned());
    }
    match relative_name(relative_path) {
        Ok(relative_name) => {
            match import_file(api, session, storage_location, &path, &relative_name).await {
                Ok((asset, resumed_from)) => EntryOutcome::Uploaded {
                    relative_path: relative_name,
                    asset,
                    resumed_from,
                },
                Err(error) => EntryOutcome::Failed(relative_path.to_owned(), error),
            }
        }
        Err(error) => EntryOutcome::Failed(relative_path.to_owned(), error),
    }
}

fn relative_name(path: &Path) -> anyhow::Result<String> {
    let path = path
        .components()
        .map(|component| {
            component
                .as_os_str()
                .to_str()
                .context("source path must be UTF-8")
        })
        .collect::<Result<Vec<_>, _>>()?
        .join("/");
    ensure!(
        !path.is_empty() && !path.chars().any(char::is_control),
        "source path contains invalid characters"
    );
    Ok(path)
}

async fn import_file(
    api: &Api,
    session: &Session,
    storage_location: &str,
    path: &Path,
    relative_path: &str,
) -> anyhow::Result<(Asset, u64)> {
    let filename = relative_path.rsplit('/').next().unwrap_or_default().trim();
    ensure!(
        !filename.is_empty() && filename.chars().count() <= 255 && !filename.contains('\\'),
        "filename does not satisfy the upload API"
    );
    let checkpoint_path = session.checkpoint_path(relative_path);
    let (file, mut checkpoint) = tokio::task::spawn_blocking({
        let path = path.to_owned();
        let source = session.source().to_owned();
        let relative_path = relative_path.to_owned();
        let checkpoint_path = checkpoint_path.clone();
        move || Checkpoint::prepare(&path, &source, &relative_path, &checkpoint_path)
    })
    .await??;
    let size = checkpoint.size();
    let mut asset = match checkpoint.uploaded {
        Some(uploaded) => api.get_uploaded(uploaded).await?,
        None => {
            api.begin(
                filename,
                relative_path,
                size,
                storage_location,
                &session.key(relative_path),
            )
            .await?
        }
    };
    ensure!(
        asset.size_bytes == size && asset.uploaded_bytes <= size,
        "the server returned a different upload size"
    );
    api.register_import_file(session.id(), relative_path, asset.id)
        .await?;
    let resumed_from = asset.uploaded_bytes;
    if asset.status == Status::Uploading {
        ensure!(
            resumed_from.is_multiple_of(CHUNK_BYTES as u64) && (size == 0 || resumed_from < size),
            "server upload offset falls outside the saved chunk boundaries"
        );
        let mut file = File::from_std(file);
        file.seek(std::io::SeekFrom::Start(resumed_from)).await?;
        let first = usize::try_from(resumed_from / CHUNK_BYTES as u64)?;
        for &sha256 in &checkpoint.chunks[first..] {
            let length = (size - asset.uploaded_bytes).min(CHUNK_BYTES as u64) as usize;
            let mut chunk = vec![0; length];
            file.read_exact(&mut chunk)
                .await
                .context("read source chunk")?;
            let actual: [u8; 32] = Sha256::digest(&chunk).into();
            ensure!(
                actual == sha256,
                "source bytes changed since the upload snapshot"
            );
            asset = api.chunk(&asset, chunk, sha256).await?;
            if asset.status == Status::Uploading {
                emit(Event::Progress {
                    path: relative_path,
                    uploaded_bytes: asset.uploaded_bytes,
                    size_bytes: size,
                })?;
            }
        }
    }
    ensure!(
        asset.status != Status::Uploading && asset.uploaded_bytes == size,
        "the upload is incomplete"
    );
    if checkpoint.uploaded.is_none() {
        checkpoint.uploaded = Some(Uploaded {
            item_id: asset.item_id,
            asset_id: asset.id,
        });
        tokio::task::spawn_blocking(move || checkpoint.save(&checkpoint_path)).await??;
    }
    Ok((asset, resumed_from))
}

fn emit(event: Event<'_>) -> anyhow::Result<()> {
    let mut stdout = std::io::stdout().lock();
    serde_json::to_writer(&mut stdout, &event)?;
    stdout.write_all(b"\n")?;
    Ok(())
}
