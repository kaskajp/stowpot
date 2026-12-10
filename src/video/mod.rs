mod geometry;
mod hls;
mod scratch;

pub(crate) use scratch::remove_asset_scratch;

use crate::{
    assets,
    credentials::Principal,
    download,
    error::Error,
    ids::{AssetId, CmsId, VideoClaimId, VideoVariantId},
    media::{self, Container, Failure, Status, StreamKind},
    processing,
    storage::Storage,
};
use anyhow::ensure;
use axum::{
    http::{HeaderMap, header},
    response::{IntoResponse, Response},
};
use geometry::{Plan, Tier};
use hls::{INIT, MAX_DURATION_SECONDS, Manifest, PLAYLIST, Part, SEGMENT_PATTERN, SEGMENT_SECONDS};
use schemars::JsonSchema;
use serde::Serialize;
use sqlx::{FromRow, PgPool, Postgres, Transaction};
use std::{
    fmt::Write,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

const MAX_SOURCE_BYTES: u64 = 512 * 1024 * 1024;
const MAX_ATTEMPTS: i32 = 3;

#[derive(FromRow)]
struct Claim {
    workspace_id: CmsId,
    asset_id: AssetId,
    claim_id: VideoClaimId,
    attempts: i32,
    storage_location: String,
    size_bytes: i64,
}

struct Source {
    path: PathBuf,
    container: Container,
    video_index: u32,
    audio_index: Option<u32>,
    plans: Vec<Plan>,
}

#[derive(thiserror::Error, Debug)]
enum JobError {
    #[error(transparent)]
    Database(#[from] sqlx::Error),
    #[error("video processing failed: {0:?}")]
    Media(Failure),
}

impl From<Failure> for JobError {
    fn from(failure: Failure) -> Self {
        Self::Media(failure)
    }
}

pub struct VideoTranscoder {
    ffmpeg: PathBuf,
    ffprobe: PathBuf,
    timeout: Duration,
}

impl VideoTranscoder {
    pub fn new(ffmpeg: PathBuf, ffprobe: PathBuf, timeout: Duration) -> anyhow::Result<Self> {
        ensure!(
            !ffmpeg.as_os_str().is_empty() && !ffprobe.as_os_str().is_empty(),
            "ffmpeg and ffprobe executables are required"
        );
        ensure!(
            !timeout.is_zero() && timeout <= Duration::from_secs(6 * 3600),
            "video transcode timeout must be greater than zero and at most six hours"
        );
        Ok(Self {
            ffmpeg,
            ffprobe,
            timeout,
        })
    }

    pub async fn run(&self, pool: &PgPool, storage: &Storage) -> anyhow::Result<()> {
        loop {
            if !self.run_one(pool, storage).await? {
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        }
    }

    pub async fn run_one(&self, pool: &PgPool, storage: &Storage) -> anyhow::Result<bool> {
        let Some(claim) = self.claim(pool).await? else {
            return Ok(false);
        };
        let outcome = tokio::time::timeout(self.timeout, self.transcode(pool, storage, &claim))
            .await
            .unwrap_or(Err(JobError::Media(Failure::TimedOut)));
        let (status, failure) = match outcome {
            Ok(Some(status)) => (status, None),
            Ok(None) => return Ok(true),
            Err(JobError::Database(error)) => return Err(error.into()),
            Err(JobError::Media(failure)) => {
                let status = if failure.retryable() && claim.attempts < MAX_ATTEMPTS {
                    Status::Pending
                } else {
                    Status::Failed
                };
                (status, Some(failure))
            }
        };
        finish(pool, &claim, status, failure).await?;
        Ok(true)
    }

    async fn claim(&self, pool: &PgPool) -> Result<Option<Claim>, sqlx::Error> {
        sqlx::query_as(
            "WITH next AS (
                 SELECT r.workspace_id, r.asset_id, a.storage_location, a.size_bytes
                 FROM asset_video r
                 JOIN assets a ON (a.workspace_id, a.id) = (r.workspace_id, r.asset_id)
                 WHERE r.status = 'pending' AND a.status = 'ready' AND a.trashed_at IS NULL AND r.available_at <= now()
                   AND (r.lease_until IS NULL OR r.lease_until <= now())
                 ORDER BY r.available_at, r.asset_id
                 LIMIT 1 FOR UPDATE OF r, a SKIP LOCKED
             )
             UPDATE asset_video r
             SET claim_id = $1, lease_until = now() + $2::bigint * interval '1 second',
                 attempts = r.attempts + 1
             FROM next
             WHERE (r.workspace_id, r.asset_id) = (next.workspace_id, next.asset_id)
             RETURNING r.workspace_id, r.asset_id, r.claim_id, r.attempts,
                       next.storage_location, next.size_bytes",
        )
        .bind(VideoClaimId::generate())
        .bind(self.timeout.as_secs() as i64 + 30)
        .fetch_optional(pool)
        .await
    }

    async fn transcode(
        &self,
        pool: &PgPool,
        storage: &Storage,
        claim: &Claim,
    ) -> Result<Option<Status>, JobError> {
        let directory = storage
            .directory(&claim.storage_location)
            .map_err(|_| Failure::StorageUnavailable)?;
        let Some(workspace) = claim_scratch(pool, directory, claim).await? else {
            return Ok(None);
        };
        if claim.attempts > 1 {
            scratch::reclaim(workspace.path(), claim.attempts)
                .await
                .map_err(|_| Failure::StorageUnavailable)?;
        }
        let Some(source) = self.source(directory, claim).await? else {
            return Ok(Some(Status::Unsupported));
        };
        let published: Vec<Tier> = sqlx::query_scalar(
            "SELECT tier FROM asset_video_variants WHERE (workspace_id, asset_id) = ($1, $2)",
        )
        .bind(claim.workspace_id)
        .bind(claim.asset_id)
        .fetch_all(pool)
        .await?;
        for plan in source
            .plans
            .iter()
            .filter(|plan| !published.contains(&plan.tier))
        {
            let workspace_path = workspace.path().to_owned();
            let temporary =
                tokio::task::spawn_blocking(move || tempfile::tempdir_in(workspace_path))
                    .await
                    .map_err(|_| Failure::StorageUnavailable)?
                    .map_err(|_| Failure::StorageUnavailable)?;
            self.render(&source, plan, temporary.path()).await?;
            let manifest = Manifest::validate(temporary.path()).await?;
            if !publish(pool, claim, directory, temporary.path(), plan, manifest).await? {
                return Ok(None);
            }
        }
        Ok(Some(Status::Ready))
    }

    async fn source(&self, directory: &Path, claim: &Claim) -> Result<Option<Source>, Failure> {
        let path = std::path::absolute(Storage::file_path(directory, claim.asset_id))
            .map_err(|_| Failure::StorageUnavailable)?;
        let Some(container) = media::source_container(&path, claim.size_bytes as u64)
            .await?
            .filter(|container| container.supports_video())
        else {
            return Ok(None);
        };
        if claim.size_bytes as u64 > MAX_SOURCE_BYTES {
            return Err(Failure::InputLimit);
        }
        let probe = media::probe(&self.ffprobe, container, &path).await?;
        let Some(video) = probe.streams.iter().find(|stream| {
            stream.codec_type == StreamKind::Video && stream.disposition.attached_pic == 0
        }) else {
            return Ok(None);
        };
        if probe
            .format
            .duration()?
            .is_some_and(|duration| duration > f64::from(MAX_DURATION_SECONDS))
        {
            return Err(Failure::InputLimit);
        }
        let audio_index = probe
            .streams
            .iter()
            .find(|stream| stream.codec_type == StreamKind::Audio)
            .map(|stream| stream.index);
        Ok(Some(Source {
            path,
            container,
            video_index: video.index,
            audio_index,
            plans: Plan::for_stream(video)?,
        }))
    }

    async fn render(&self, source: &Source, plan: &Plan, directory: &Path) -> Result<(), Failure> {
        let mut command = processing::command(&self.ffmpeg);
        command
            .current_dir(directory)
            .args(["-nostdin", "-xerror", "-filter_threads", "1"]);
        source.container.configure_input(&mut command, &source.path);
        command.arg("-map").arg(format!("0:{}", source.video_index));
        if let Some(index) = source.audio_index {
            command.arg("-map").arg(format!("0:{index}"));
            command.args([
                "-c:a",
                "aac",
                "-profile:a",
                "aac_low",
                "-ac",
                "2",
                "-ar",
                "48000",
                "-b:a",
                "128k",
            ]);
        }
        let scale = format!(
            "scale={}:{}:flags=lanczos,setsar=1",
            plan.size.width, plan.size.height
        );
        let max_rate = format!("{}k", plan.kbps);
        let buffer = format!("{}k", plan.kbps * 2);
        let keyframes = format!("expr:gte(t,n_forced*{SEGMENT_SECONDS})");
        command
            .args([
                "-sn",
                "-dn",
                "-map_metadata",
                "-1",
                "-map_metadata:s",
                "-1",
                "-map_chapters",
                "-1",
                "-c:v",
                "libx264",
                "-threads",
                "2",
                "-preset",
                "veryfast",
                "-profile:v",
                "high",
                "-pix_fmt",
                "yuv420p",
                "-vf",
                &scale,
                "-fpsmax",
                "30",
                "-crf",
                "22",
                "-maxrate",
                &max_rate,
                "-bufsize",
                &buffer,
                "-sc_threshold",
                "0",
                "-force_key_frames",
                &keyframes,
                "-t",
                &(MAX_DURATION_SECONDS + 1).to_string(),
                "-f",
                "hls",
                "-hls_time",
                &SEGMENT_SECONDS.to_string(),
                "-hls_playlist_type",
                "vod",
                "-hls_flags",
                "independent_segments+temp_file",
                "-hls_segment_type",
                "fmp4",
                "-start_number",
                "0",
                "-hls_fmp4_init_filename",
                INIT,
                "-hls_segment_filename",
                SEGMENT_PATTERN,
                PLAYLIST,
            ])
            .stdout(Stdio::null());
        if !command
            .status()
            .await
            .map_err(|_| Failure::ProcessorUnavailable)?
            .success()
        {
            return Err(Failure::InvalidMedia);
        }
        Ok(())
    }
}

async fn claim_scratch(
    pool: &PgPool,
    directory: &Path,
    claim: &Claim,
) -> Result<Option<tempfile::TempDir>, JobError> {
    let mut transaction = pool.begin().await?;
    let active = sqlx::query_scalar::<_, bool>(
        "SELECT true FROM asset_video v
         JOIN assets a ON (a.workspace_id, a.id) = (v.workspace_id, v.asset_id)
         WHERE (v.workspace_id, v.asset_id, v.claim_id) = ($1, $2, $3)
           AND v.status = 'pending' AND v.lease_until > now() AND a.trashed_at IS NULL
         FOR UPDATE OF v, a",
    )
    .bind(claim.workspace_id)
    .bind(claim.asset_id)
    .bind(claim.claim_id)
    .fetch_optional(&mut *transaction)
    .await?;
    if active.is_none() {
        return Ok(None);
    }

    let parent = scratch::asset_root(directory, claim.asset_id);
    let name = format!("{}-{}", claim.attempts, claim.claim_id);
    // Keep the claim locked even if the caller times out during directory creation.
    let (transaction, workspace) = tokio::task::spawn_blocking(move || {
        let workspace = scratch::create(&parent, &name)?;
        Ok::<_, std::io::Error>((transaction, workspace))
    })
    .await
    .map_err(|_| Failure::StorageUnavailable)?
    .map_err(|_| Failure::StorageUnavailable)?;
    transaction.commit().await?;
    Ok(Some(workspace))
}

pub(crate) async fn enqueue(
    transaction: &mut Transaction<'_, Postgres>,
    cms_id: CmsId,
    asset_id: AssetId,
    supported: bool,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO asset_video (workspace_id, asset_id, status)
         VALUES ($1, $2, $3::stowpot_media_status) ON CONFLICT DO NOTHING",
    )
    .bind(cms_id)
    .bind(asset_id)
    .bind(if supported { "pending" } else { "unsupported" })
    .execute(&mut **transaction)
    .await?;
    Ok(())
}

async fn publish(
    pool: &PgPool,
    claim: &Claim,
    directory: &Path,
    temporary: &Path,
    plan: &Plan,
    manifest: Manifest,
) -> Result<bool, JobError> {
    let id = VideoVariantId::generate();
    let path = Storage::video_path(directory, id);
    tokio::fs::rename(temporary, &path)
        .await
        .map_err(|_| Failure::StorageUnavailable)?;
    if Storage::sync_directory(directory).await.is_err() {
        remove_unpublished(id, &path).await;
        return Err(Failure::StorageUnavailable.into());
    }
    let inserted = sqlx::query(
        "INSERT INTO asset_video_variants
            (workspace_id, asset_id, id, tier, width, height, bandwidth_bps, segment_count)
         SELECT workspace_id, asset_id, $4, $5, $6, $7, $8, $9
         FROM asset_video
         WHERE (workspace_id, asset_id, claim_id) = ($1, $2, $3) AND status = 'pending'
           AND lease_until > now()
         FOR UPDATE",
    )
    .bind(claim.workspace_id)
    .bind(claim.asset_id)
    .bind(claim.claim_id)
    .bind(id)
    .bind(plan.tier)
    .bind(plan.size.width as i32)
    .bind(plan.size.height as i32)
    .bind(manifest.bandwidth_bps)
    .bind(manifest.segment_count)
    .execute(pool)
    .await?;
    if inserted.rows_affected() == 0 {
        remove_unpublished(id, &path).await;
        return Ok(false);
    }
    tracing::debug!(asset_id = %claim.asset_id, variant_id = %id, width = plan.size.width, height = plan.size.height, "video variant ready");
    Ok(true)
}

async fn remove_unpublished(id: VideoVariantId, path: &Path) {
    if let Err(error) = tokio::fs::remove_dir_all(path).await {
        tracing::warn!(variant_id = %id, kind = ?error.kind(), "could not remove an unpublished video variant");
    }
}

async fn finish(
    pool: &PgPool,
    claim: &Claim,
    status: Status,
    failure: Option<Failure>,
) -> Result<(), sqlx::Error> {
    let updated = sqlx::query(
        "UPDATE asset_video
         SET status = $4, failure = $5, claim_id = NULL, lease_until = NULL,
             available_at = now() + interval '15 seconds'
         WHERE (workspace_id, asset_id, claim_id) = ($1, $2, $3) AND status = 'pending'",
    )
    .bind(claim.workspace_id)
    .bind(claim.asset_id)
    .bind(claim.claim_id)
    .bind(status)
    .bind(failure)
    .execute(pool)
    .await?;
    if updated.rows_affected() == 1 && status == Status::Failed {
        tracing::warn!(asset_id = %claim.asset_id, ?failure, "video transcode failed");
    }
    Ok(())
}

#[derive(FromRow, JsonSchema, Serialize)]
pub(crate) struct Video {
    asset_id: AssetId,
    status: Status,
    #[serde(skip_serializing_if = "Option::is_none")]
    failure: Option<Failure>,
    #[sqlx(skip)]
    #[serde(skip_serializing_if = "Option::is_none")]
    href: Option<String>,
    #[sqlx(skip)]
    variants: Vec<Variant>,
}

#[derive(FromRow, JsonSchema, Serialize)]
struct Variant {
    id: VideoVariantId,
    tier: Tier,
    width: i32,
    height: i32,
    bandwidth_bps: i64,
}

pub(crate) async fn get(
    pool: &PgPool,
    principal: Principal,
    asset: AssetId,
) -> Result<Video, Error> {
    let video = sqlx::query_as(
        "SELECT v.asset_id, v.status, v.failure
         FROM asset_video v JOIN assets a ON (a.workspace_id, a.id) = (v.workspace_id, v.asset_id)
         WHERE v.workspace_id = $1 AND v.asset_id = $2 AND a.status = 'ready' AND a.trashed_at IS NULL",
    )
    .bind(principal.workspace_id)
    .bind(asset)
    .fetch_optional(pool)
    .await?;
    let Some(mut video): Option<Video> = video else {
        assets::get(pool, principal, asset).await?;
        return Err(Error::Conflict(
            "asset video is not available before scan clearance",
        ));
    };
    video.variants = sqlx::query_as(
        "SELECT id, tier, width, height, bandwidth_bps
         FROM asset_video_variants WHERE workspace_id = $1 AND asset_id = $2 ORDER BY tier",
    )
    .bind(principal.workspace_id)
    .bind(asset)
    .fetch_all(pool)
    .await?;
    if !video.variants.is_empty() {
        video.href = Some(format!("/v1/assets/{asset}/video/master.m3u8"));
    }
    Ok(video)
}

pub(crate) async fn master(
    pool: &PgPool,
    principal: Principal,
    asset: AssetId,
) -> Result<Response, Error> {
    let video = get(pool, principal, asset).await?;
    if video.variants.is_empty() {
        return Err(Error::Conflict("no video renditions are ready"));
    }
    let mut playlist = String::from("#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-INDEPENDENT-SEGMENTS\n");
    for variant in video.variants {
        writeln!(
            playlist,
            "#EXT-X-STREAM-INF:BANDWIDTH={},RESOLUTION={}x{}\n{}/{PLAYLIST}",
            variant.bandwidth_bps, variant.width, variant.height, variant.id,
        )
        .expect("writing to a String succeeds");
    }
    Ok((
        [
            (header::CONTENT_TYPE, Part::Playlist.media_type()),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        playlist,
    )
        .into_response())
}

pub(crate) async fn read(
    pool: &PgPool,
    storage: &Storage,
    principal: Principal,
    asset: AssetId,
    variant: VideoVariantId,
    name: &str,
    headers: HeaderMap,
) -> Result<Response, Error> {
    let part: Part = name.parse()?;
    let (location, count): (String, i32) = sqlx::query_as(
        "SELECT a.storage_location, v.segment_count
         FROM asset_video_variants v JOIN assets a ON (a.workspace_id, a.id) = (v.workspace_id, v.asset_id)
         WHERE v.workspace_id = $1 AND v.asset_id = $2 AND v.id = $3 AND a.status = 'ready' AND a.trashed_at IS NULL",
    )
    .bind(principal.workspace_id)
    .bind(asset)
    .bind(variant)
    .fetch_optional(pool)
    .await?
    .ok_or(Error::AssetNotFound)?;
    if !part.available(count) {
        return Err(Error::AssetNotFound);
    }
    let path = Storage::video_path(storage.directory(&location)?, variant).join(part.filename());
    let size = tokio::fs::metadata(&path).await?.len();
    download::serve_file(&path, size, headers, part.media_type(), "inline".to_owned()).await
}
