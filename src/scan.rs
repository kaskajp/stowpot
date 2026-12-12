use crate::{
    asset_revisions,
    assets::Status,
    audio, extraction,
    ids::{AssetId, CmsId, ScanClaimId},
    media::Container,
    ocr,
    processing::HEADER_BYTES,
    storage::Storage,
    thumbnails, video,
};
use anyhow::ensure;
use schemars::JsonSchema;
use serde::Serialize;
use sha2::{Digest, Sha256};
use sqlx::{FromRow, PgPool};
use std::time::Duration;
use tokio::{
    fs::File,
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{
        TcpStream,
        tcp::{OwnedReadHalf, OwnedWriteHalf},
    },
};

const MAX_CLAMD_FILE_BYTES: i64 = 2 * 1024 * 1024 * 1024 - 1;
const STREAM_CHUNK_BYTES: usize = 64 * 1024;
const MAX_REPLY_BYTES: u64 = 4096;
const MAX_ATTEMPTS: i32 = 5;
const LEASE_PADDING: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, JsonSchema, Serialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "stowpot_scan_failure", rename_all = "snake_case")]
pub(crate) enum ScanFailure {
    ScannerUnavailable,
    TimedOut,
    InvalidResponse,
    StorageReadFailed,
    SizeMismatch,
    ScanLimit,
}

impl ScanFailure {
    fn retryable(self) -> bool {
        matches!(
            self,
            Self::ScannerUnavailable
                | Self::TimedOut
                | Self::InvalidResponse
                | Self::StorageReadFailed
        )
    }
}

enum Verdict {
    Clean,
    Detected,
}

enum ScanOutcome {
    Clean(ScannedFile),
    Detected,
    Failed(ScanFailure),
}

struct ScannedFile {
    digest: [u8; 32],
    header: Vec<u8>,
}

#[derive(FromRow)]
struct Claim {
    id: AssetId,
    workspace_id: CmsId,
    storage_location: String,
    size_bytes: i64,
    scan_claim_id: ScanClaimId,
    scan_attempts: i32,
}

pub struct Scanner {
    endpoint: String,
    max_file_bytes: i64,
    timeout: Duration,
}

impl Scanner {
    pub fn new(endpoint: String, max_file_bytes: i64, timeout: Duration) -> anyhow::Result<Self> {
        ensure!(!endpoint.is_empty(), "clamd address is required");
        ensure!(
            (1..=MAX_CLAMD_FILE_BYTES).contains(&max_file_bytes),
            "clamd file limit must be between 1 and {MAX_CLAMD_FILE_BYTES} bytes"
        );
        ensure!(
            !timeout.is_zero() && timeout <= Duration::from_secs(3600),
            "clamd timeout must be greater than zero and at most one hour"
        );
        Ok(Self {
            endpoint,
            max_file_bytes,
            timeout,
        })
    }

    pub async fn scan_one(&self, pool: &PgPool, storage: &Storage) -> anyhow::Result<bool> {
        let Some(claim) = self.claim(pool).await? else {
            return Ok(false);
        };
        let outcome =
            match tokio::time::timeout(self.timeout, self.scan_file(storage, &claim)).await {
                Ok(Ok(outcome)) => outcome,
                Ok(Err(failure)) => ScanOutcome::Failed(failure),
                Err(_) => ScanOutcome::Failed(ScanFailure::TimedOut),
            };
        finish(pool, claim, outcome).await?;
        Ok(true)
    }

    pub async fn run(&self, pool: &PgPool, storage: &Storage) -> anyhow::Result<()> {
        loop {
            if !self.scan_one(pool, storage).await? {
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        }
    }

    async fn claim(&self, pool: &PgPool) -> Result<Option<Claim>, sqlx::Error> {
        let lease = (self.timeout + LEASE_PADDING).as_secs() as i64;
        sqlx::query_as(
            "WITH next AS (
                 SELECT workspace_id, id FROM assets
                 WHERE status = 'quarantined' AND trashed_at IS NULL AND scan_after <= now()
                   AND (scan_lease_until IS NULL OR scan_lease_until <= now())
                 ORDER BY scan_after, id
                 LIMIT 1 FOR UPDATE SKIP LOCKED
             )
             UPDATE assets a
             SET scan_claim_id = $1, scan_lease_until = now() + $2::bigint * interval '1 second',
                 scan_attempts = a.scan_attempts + 1
             FROM next
             WHERE (a.workspace_id, a.id) = (next.workspace_id, next.id)
             RETURNING a.id, a.workspace_id, a.storage_location, a.size_bytes,
                       a.scan_claim_id, a.scan_attempts",
        )
        .bind(ScanClaimId::generate())
        .bind(lease)
        .fetch_optional(pool)
        .await
    }

    async fn scan_file(
        &self,
        storage: &Storage,
        claim: &Claim,
    ) -> Result<ScanOutcome, ScanFailure> {
        if claim.size_bytes > self.max_file_bytes {
            return Err(ScanFailure::ScanLimit);
        }
        let directory = storage
            .directory(&claim.storage_location)
            .map_err(|_| ScanFailure::StorageReadFailed)?;
        let file = File::open(Storage::file_path(directory, claim.id))
            .await
            .map_err(|_| ScanFailure::StorageReadFailed)?;
        if file
            .metadata()
            .await
            .map_err(|_| ScanFailure::StorageReadFailed)?
            .len()
            != claim.size_bytes as u64
        {
            return Err(ScanFailure::SizeMismatch);
        }

        let socket = TcpStream::connect(&self.endpoint)
            .await
            .map_err(|_| ScanFailure::ScannerUnavailable)?;
        let (reader, writer) = socket.into_split();
        let sending = send_file(writer, file, claim.size_bytes as u64);
        let receiving = read_verdict(reader);
        tokio::pin!(sending, receiving);
        tokio::select! {
            verdict = &mut receiving => match verdict? {
                Verdict::Clean => Ok(ScanOutcome::Clean(sending.await?)),
                Verdict::Detected => Ok(ScanOutcome::Detected),
            },
            digest = &mut sending => {
                let scanned = digest?;
                Ok(match receiving.await? {
                    Verdict::Clean => ScanOutcome::Clean(scanned),
                    Verdict::Detected => ScanOutcome::Detected,
                })
            }
        }
    }
}

async fn send_file(
    mut writer: OwnedWriteHalf,
    mut file: File,
    expected: u64,
) -> Result<ScannedFile, ScanFailure> {
    writer
        .write_all(b"zINSTREAM\0")
        .await
        .map_err(|_| ScanFailure::ScannerUnavailable)?;
    let mut buffer = vec![0; STREAM_CHUNK_BYTES];
    let mut sent = 0;
    let mut hash = Sha256::new();
    let mut header = Vec::with_capacity(HEADER_BYTES);
    loop {
        let read = file
            .read(&mut buffer)
            .await
            .map_err(|_| ScanFailure::StorageReadFailed)?;
        if read == 0 {
            break;
        }
        sent += read as u64;
        if sent > expected {
            return Err(ScanFailure::SizeMismatch);
        }
        writer
            .write_u32(read as u32)
            .await
            .map_err(|_| ScanFailure::ScannerUnavailable)?;
        writer
            .write_all(&buffer[..read])
            .await
            .map_err(|_| ScanFailure::ScannerUnavailable)?;
        hash.update(&buffer[..read]);
        let prefix = read.min(HEADER_BYTES - header.len());
        header.extend_from_slice(&buffer[..prefix]);
    }
    if sent != expected {
        return Err(ScanFailure::SizeMismatch);
    }
    writer
        .write_u32(0)
        .await
        .map_err(|_| ScanFailure::ScannerUnavailable)?;
    Ok(ScannedFile {
        digest: hash.finalize().into(),
        header,
    })
}

async fn read_verdict(reader: OwnedReadHalf) -> Result<Verdict, ScanFailure> {
    let mut reply = Vec::new();
    BufReader::new(reader.take(MAX_REPLY_BYTES))
        .read_until(0, &mut reply)
        .await
        .map_err(|_| ScanFailure::ScannerUnavailable)?;
    let message = reply
        .strip_suffix(b"\0")
        .ok_or(ScanFailure::InvalidResponse)?;
    if message == b"stream: OK" {
        return Ok(Verdict::Clean);
    }
    if message.starts_with(b"INSTREAM size limit exceeded")
        || message.starts_with(b"stream: Heuristics.Limits.Exceeded")
    {
        return Err(ScanFailure::ScanLimit);
    }
    if message
        .strip_prefix(b"stream: ")
        .and_then(|value| value.strip_suffix(b" FOUND"))
        .is_some_and(|signature| !signature.is_empty())
    {
        return Ok(Verdict::Detected);
    }
    Err(ScanFailure::InvalidResponse)
}

async fn finish(pool: &PgPool, claim: Claim, outcome: ScanOutcome) -> Result<(), sqlx::Error> {
    let (status, scanned, failure) = match outcome {
        ScanOutcome::Clean(scanned) => (Status::Ready, Some(scanned), None),
        ScanOutcome::Detected => (Status::Rejected, None, None),
        ScanOutcome::Failed(failure) => {
            let status = if failure.retryable() && claim.scan_attempts < MAX_ATTEMPTS {
                Status::Quarantined
            } else {
                Status::ScanFailed
            };
            (status, None, Some(failure))
        }
    };

    let retry_seconds = 5 * 2_i64.pow(claim.scan_attempts.clamp(1, MAX_ATTEMPTS) as u32 - 1);
    let mut transaction = pool.begin().await?;
    asset_revisions::lock_series(&mut transaction, claim.workspace_id, claim.id).await?;
    let result = sqlx::query(
        "UPDATE assets
         SET status = $4, sha256 = $5, scan_failure = $6,
             scan_claim_id = NULL, scan_lease_until = NULL,
             scan_after = now() + $7::bigint * interval '1 second'
         WHERE (workspace_id, id, scan_claim_id) = ($1, $2, $3) AND status = 'quarantined'",
    )
    .bind(claim.workspace_id)
    .bind(claim.id)
    .bind(claim.scan_claim_id)
    .bind(status)
    .bind(scanned.as_ref().map(|file| file.digest.as_slice()))
    .bind(failure)
    .bind(retry_seconds)
    .execute(&mut *transaction)
    .await?;
    if result.rows_affected() == 1
        && let Some(file) = scanned
    {
        let container = Container::detect(&file.header);
        asset_revisions::promote(&mut transaction, claim.workspace_id, claim.id).await?;
        thumbnails::enqueue(&mut transaction, claim.workspace_id, claim.id).await?;
        extraction::enqueue(&mut transaction, claim.workspace_id, claim.id).await?;
        ocr::enqueue(
            &mut transaction,
            claim.workspace_id,
            claim.id,
            ocr::supports_header(&file.header),
        )
        .await?;
        audio::enqueue(
            &mut transaction,
            claim.workspace_id,
            claim.id,
            container.is_some(),
        )
        .await?;
        video::enqueue(
            &mut transaction,
            claim.workspace_id,
            claim.id,
            container.is_some_and(Container::supports_video),
        )
        .await?;
    }
    transaction.commit().await?;
    if result.rows_affected() == 1 {
        match status {
            Status::Ready => tracing::debug!(asset_id = %claim.id, "asset scan passed"),
            Status::Rejected => tracing::warn!(asset_id = %claim.id, "asset rejected by scanner"),
            Status::ScanFailed => {
                tracing::warn!(asset_id = %claim.id, ?failure, "asset scan failed")
            }
            _ => tracing::debug!(asset_id = %claim.id, ?failure, "asset scan queued for retry"),
        }
    }
    Ok(())
}
