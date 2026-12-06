use crate::{
    assets,
    credentials::Principal,
    download,
    error::Error,
    ids::{AssetId, AudioClaimId, AudioRenditionId, CmsId},
    media::{self, Container, Failure, Status, StreamKind},
    processing,
    storage::Storage,
};
use anyhow::ensure;
use axum::{http::HeaderMap, response::Response};
use schemars::JsonSchema;
use serde::Serialize;
use sqlx::{FromRow, PgPool, Postgres, Transaction};
use std::{path::PathBuf, process::Stdio, time::Duration};

const MAX_SOURCE_BYTES: u64 = 512 * 1024 * 1024;
const MAX_OUTPUT_BYTES: u64 = 256 * 1024 * 1024;
const MAX_DURATION_SECONDS: u32 = 4 * 60 * 60;
const MAX_ATTEMPTS: i32 = 3;
const OUTPUT_NAME: &str = "playback.m4a";

#[derive(FromRow)]
struct Claim {
    workspace_id: CmsId,
    asset_id: AssetId,
    claim_id: AudioClaimId,
    attempts: i32,
    storage_location: String,
    size_bytes: i64,
}

struct Rendition {
    temporary: tempfile::TempDir,
    size_bytes: i64,
    duration_ms: i64,
    channels: i32,
}

pub struct AudioTranscoder {
    ffmpeg: PathBuf,
    ffprobe: PathBuf,
    timeout: Duration,
}

impl AudioTranscoder {
    pub fn new(ffmpeg: PathBuf, ffprobe: PathBuf, timeout: Duration) -> anyhow::Result<Self> {
        ensure!(
            !ffmpeg.as_os_str().is_empty() && !ffprobe.as_os_str().is_empty(),
            "ffmpeg and ffprobe executables are required"
        );
        ensure!(
            !timeout.is_zero() && timeout <= Duration::from_secs(3600),
            "audio transcode timeout must be greater than zero and at most one hour"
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
        let outcome = tokio::time::timeout(self.timeout, self.transcode(storage, &claim))
            .await
            .unwrap_or(Err(Failure::TimedOut));
        match outcome {
            Ok(Some(rendition)) => publish(pool, storage, &claim, rendition).await?,
            Ok(None) => finish_without_rendition(pool, &claim, None).await?,
            Err(failure) => finish_without_rendition(pool, &claim, Some(failure)).await?,
        }
        Ok(true)
    }

    async fn claim(&self, pool: &PgPool) -> Result<Option<Claim>, sqlx::Error> {
        sqlx::query_as(
            "WITH next AS (
                 SELECT r.workspace_id, r.asset_id, a.storage_location, a.size_bytes
                 FROM asset_audio r
                 JOIN assets a ON (a.workspace_id, a.id) = (r.workspace_id, r.asset_id)
                 WHERE r.status = 'pending' AND a.status = 'ready' AND a.trashed_at IS NULL AND r.available_at <= now()
                   AND (r.lease_until IS NULL OR r.lease_until <= now())
                 ORDER BY r.available_at, r.asset_id
                 LIMIT 1 FOR UPDATE OF r, a SKIP LOCKED
             )
             UPDATE asset_audio r
             SET claim_id = $1, lease_until = now() + $2::bigint * interval '1 second',
                 attempts = r.attempts + 1
             FROM next
             WHERE (r.workspace_id, r.asset_id) = (next.workspace_id, next.asset_id)
             RETURNING r.workspace_id, r.asset_id, r.claim_id, r.attempts,
                       next.storage_location, next.size_bytes",
        )
        .bind(AudioClaimId::generate())
        .bind(self.timeout.as_secs() as i64 + 30)
        .fetch_optional(pool)
        .await
    }

    async fn transcode(
        &self,
        storage: &Storage,
        claim: &Claim,
    ) -> Result<Option<Rendition>, Failure> {
        let directory = storage
            .directory(&claim.storage_location)
            .map_err(|_| Failure::StorageUnavailable)?;
        let path = std::path::absolute(Storage::file_path(directory, claim.asset_id))
            .map_err(|_| Failure::StorageUnavailable)?;
        let Some(container) = media::source_container(&path, claim.size_bytes as u64).await? else {
            return Ok(None);
        };
        if claim.size_bytes as u64 > MAX_SOURCE_BYTES {
            return Err(Failure::InputLimit);
        }

        let probe = media::probe(&self.ffprobe, container, &path).await?;
        if probe.streams.iter().any(|stream| {
            stream.codec_type == StreamKind::Video && stream.disposition.attached_pic == 0
        }) {
            return Ok(None);
        }
        let Some(stream) = probe
            .streams
            .iter()
            .find(|stream| stream.codec_type == StreamKind::Audio)
        else {
            return Ok(None);
        };
        if probe
            .format
            .duration()?
            .is_some_and(|duration| duration > f64::from(MAX_DURATION_SECONDS))
        {
            return Err(Failure::InputLimit);
        }
        let source_channels = stream
            .channels
            .filter(|channels| *channels > 0)
            .ok_or(Failure::InvalidMedia)?;
        let channels = source_channels.min(2);
        let bitrate = if channels == 1 { "96k" } else { "128k" };
        let directory = directory.to_owned();
        let temporary = tokio::task::spawn_blocking(move || {
            tempfile::Builder::new()
                .prefix(".audio-")
                .tempdir_in(directory)
        })
        .await
        .map_err(|_| Failure::StorageUnavailable)?
        .map_err(|_| Failure::StorageUnavailable)?;
        let output = std::path::absolute(temporary.path().join(OUTPUT_NAME))
            .map_err(|_| Failure::StorageUnavailable)?;
        let mut command = processing::command(&self.ffmpeg);
        command.args(["-nostdin", "-xerror", "-filter_threads", "1"]);
        container.configure_input(&mut command, &path);
        command
            .arg("-map")
            .arg(format!("0:{}", stream.index))
            .args([
                "-vn",
                "-sn",
                "-dn",
                "-map_metadata",
                "-1",
                "-map_metadata:s:a",
                "-1",
                "-map_chapters",
                "-1",
                "-c:a",
                "aac",
                "-profile:a",
                "aac_low",
                "-threads",
                "1",
                "-ar",
                "48000",
                "-ac",
                &channels.to_string(),
                "-b:a",
                bitrate,
                "-t",
                &(MAX_DURATION_SECONDS + 1).to_string(),
                "-fs",
                &(MAX_OUTPUT_BYTES + 1).to_string(),
                "-movflags",
                "+faststart",
                "-f",
                "mp4",
            ])
            .arg(&output)
            .stdout(Stdio::null());
        if !command
            .status()
            .await
            .map_err(|_| Failure::ProcessorUnavailable)?
            .success()
        {
            return Err(Failure::InvalidMedia);
        }
        let size = tokio::fs::metadata(&output)
            .await
            .map_err(|_| Failure::StorageUnavailable)?
            .len();
        if !(1..=MAX_OUTPUT_BYTES).contains(&size) {
            return Err(Failure::OutputLimit);
        }
        let output_probe = media::probe(&self.ffprobe, Container::Mp4, &output).await?;
        let [audio] = output_probe.streams.as_slice() else {
            return Err(Failure::InvalidMedia);
        };
        if audio.codec_type != StreamKind::Audio
            || audio.channels != Some(channels)
            || audio.codec_name.as_deref() != Some("aac")
            || audio.profile.as_deref() != Some("LC")
        {
            return Err(Failure::InvalidMedia);
        }
        let duration = output_probe
            .format
            .duration()?
            .ok_or(Failure::InvalidMedia)?;
        if duration > f64::from(MAX_DURATION_SECONDS) {
            return Err(Failure::OutputLimit);
        }
        Ok(Some(Rendition {
            temporary,
            size_bytes: size as i64,
            duration_ms: (duration * 1000.0).round().max(1.0) as i64,
            channels,
        }))
    }
}

pub(crate) async fn enqueue(
    transaction: &mut Transaction<'_, Postgres>,
    cms_id: CmsId,
    asset_id: AssetId,
    supported: bool,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO asset_audio (workspace_id, asset_id, status)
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
    storage: &Storage,
    claim: &Claim,
    rendition: Rendition,
) -> Result<(), sqlx::Error> {
    let rendition_id = AudioRenditionId::generate();
    let Ok(directory) = storage.directory(&claim.storage_location) else {
        return finish_without_rendition(pool, claim, Some(Failure::StorageUnavailable)).await;
    };
    let path = Storage::audio_path(directory, rendition_id);
    if Storage::publish_file(
        &rendition.temporary.path().join(OUTPUT_NAME),
        &path,
        directory,
    )
    .await
    .is_err()
    {
        return finish_without_rendition(pool, claim, Some(Failure::StorageUnavailable)).await;
    }
    // Each attempt has its own file, so an expired claim cannot replace a live rendition.
    let updated = sqlx::query(
        "UPDATE asset_audio
         SET status = 'ready', rendition_id = $4, channels = $5, duration_ms = $6, size_bytes = $7,
             failure = NULL, claim_id = NULL, lease_until = NULL
         WHERE (workspace_id, asset_id, claim_id) = ($1, $2, $3) AND status = 'pending'
           AND lease_until > now()",
    )
    .bind(claim.workspace_id)
    .bind(claim.asset_id)
    .bind(claim.claim_id)
    .bind(rendition_id)
    .bind(rendition.channels)
    .bind(rendition.duration_ms)
    .bind(rendition.size_bytes)
    .execute(pool)
    .await?;
    if updated.rows_affected() == 1 {
        tracing::debug!(asset_id = %claim.asset_id, %rendition_id, duration_ms = rendition.duration_ms, "audio rendition ready");
    } else if let Err(error) = tokio::fs::remove_file(path).await {
        tracing::warn!(%rendition_id, kind = ?error.kind(), "could not remove an expired audio rendition");
    }
    Ok(())
}

async fn finish_without_rendition(
    pool: &PgPool,
    claim: &Claim,
    failure: Option<Failure>,
) -> Result<(), sqlx::Error> {
    let status = match failure {
        Some(failure) if failure.retryable() && claim.attempts < MAX_ATTEMPTS => Status::Pending,
        Some(_) => Status::Failed,
        None => Status::Unsupported,
    };
    let updated = sqlx::query(
        "UPDATE asset_audio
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
        tracing::warn!(asset_id = %claim.asset_id, ?failure, "audio transcode failed");
    }
    Ok(())
}

#[derive(FromRow, JsonSchema, Serialize)]
pub(crate) struct Audio {
    asset_id: AssetId,
    status: Status,
    #[serde(skip_serializing_if = "Option::is_none")]
    failure: Option<Failure>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rendition_id: Option<AudioRenditionId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    channels: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    duration_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    size_bytes: Option<i64>,
    #[sqlx(skip)]
    #[serde(skip_serializing_if = "Option::is_none")]
    href: Option<String>,
}

#[derive(FromRow)]
struct Visible {
    #[sqlx(flatten)]
    audio: Audio,
    storage_location: String,
}

async fn visible(pool: &PgPool, principal: Principal, asset: AssetId) -> Result<Visible, Error> {
    let record = sqlx::query_as(
        "SELECT r.asset_id, r.status, r.failure, r.rendition_id, r.channels, r.duration_ms,
                r.size_bytes, a.storage_location
         FROM asset_audio r JOIN assets a ON (a.workspace_id, a.id) = (r.workspace_id, r.asset_id)
         WHERE r.workspace_id = $1 AND r.asset_id = $2 AND a.status = 'ready' AND a.trashed_at IS NULL",
    )
    .bind(principal.workspace_id)
    .bind(asset)
    .fetch_optional(pool)
    .await?;
    if let Some(record) = record {
        return Ok(record);
    }
    assets::get(pool, principal, asset).await?;
    Err(Error::Conflict(
        "asset audio is not available before scan clearance",
    ))
}

pub(crate) async fn get(
    pool: &PgPool,
    principal: Principal,
    asset: AssetId,
) -> Result<Audio, Error> {
    let mut audio = visible(pool, principal, asset).await?.audio;
    if audio.status == Status::Ready {
        audio.href = Some(format!("/v1/assets/{asset}/audio/content"));
    }
    Ok(audio)
}

pub(crate) async fn read(
    pool: &PgPool,
    storage: &Storage,
    principal: Principal,
    asset: AssetId,
    headers: HeaderMap,
) -> Result<Response, Error> {
    let record = visible(pool, principal, asset).await?;
    if record.audio.status != Status::Ready {
        return Err(Error::Conflict("asset audio is not ready"));
    }
    let rendition_id = record
        .audio
        .rendition_id
        .ok_or(Error::StorageInconsistent)?;
    let size = record.audio.size_bytes.ok_or(Error::StorageInconsistent)? as u64;
    let directory = storage.directory(&record.storage_location)?;
    let path = Storage::audio_path(directory, rendition_id);
    download::serve_file(&path, size, headers, "audio/mp4", "inline".to_owned()).await
}
