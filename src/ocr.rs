use crate::{
    extraction::Status,
    ids::{AssetId, CmsId, OcrClaimId},
    media::HEADER_BYTES,
    processing::{self, Failure, decode_text, read_output},
    storage::Storage,
};
use anyhow::ensure;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, PgPool, Postgres, Transaction};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{fs::File, io::AsyncReadExt};

const MAX_SOURCE_BYTES: u64 = 128 * 1024 * 1024;
const MAX_SOURCE_PIXELS: usize = 32_000_000;
const MAX_IMAGE_SIDE: usize = 12_000;
const MAX_PDF_PAGES: usize = 20;
const MAX_PDF_PROBE_BYTES: usize = 1024 * 1024;
const PDF_RENDER_SIDE: usize = 2400;
const MAX_TEXT_BYTES: usize = 256 * 1024;
const MAX_ATTEMPTS: i32 = 3;

pub struct OcrConfig {
    pub tesseract: PathBuf,
    pub pdftotext: PathBuf,
    pub pdftoppm: PathBuf,
    pub languages: String,
    pub tessdata: Option<PathBuf>,
    pub timeout: Duration,
}

pub struct OcrWorker(OcrConfig);

#[derive(FromRow)]
struct Claim {
    workspace_id: CmsId,
    asset_id: AssetId,
    claim_id: OcrClaimId,
    attempts: i32,
    storage_location: String,
    size_bytes: i64,
}

#[derive(Default)]
struct Recognition {
    text: String,
    pages_processed: i32,
    truncated: bool,
}

#[derive(Deserialize, JsonSchema, Serialize)]
pub(crate) struct Ocr {
    status: Status,
    #[serde(skip_serializing_if = "Option::is_none")]
    failure: Option<Failure>,
    pages_processed: i32,
    truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
}

impl OcrWorker {
    pub fn new(config: OcrConfig) -> anyhow::Result<Self> {
        ensure!(
            [&config.tesseract, &config.pdftotext, &config.pdftoppm]
                .into_iter()
                .all(|path| !path.as_os_str().is_empty()),
            "tesseract, pdftotext, and pdftoppm executables are required"
        );
        ensure!(
            !config.timeout.is_zero() && config.timeout <= Duration::from_secs(600),
            "OCR timeout must be greater than zero and at most ten minutes"
        );
        ensure!(
            config.languages.len() <= 128
                && config.languages.split('+').all(|language| {
                    !language.is_empty()
                        && language
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
                }),
            "OCR languages must contain model names separated by +"
        );
        Ok(Self(config))
    }

    pub async fn check_models(&self) -> anyhow::Result<()> {
        let mut command = self.tesseract_command();
        command.arg("--list-langs");
        let output = tokio::time::timeout(self.0.timeout, read_output(command, 64 * 1024, None))
            .await?
            .map_err(|failure| anyhow::anyhow!("could not list Tesseract models ({failure:?})"))?;
        ensure!(!output.truncated, "Tesseract model list exceeds 64 KiB");
        let models = std::str::from_utf8(&output.bytes)?;
        for language in self.0.languages.split('+') {
            ensure!(
                models.lines().any(|model| model.trim() == language),
                "Tesseract model {language} is missing"
            );
        }
        Ok(())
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
        let outcome = tokio::time::timeout(self.0.timeout, self.recognize(storage, &claim))
            .await
            .unwrap_or(Err(Failure::TimedOut));
        finish(pool, &claim, outcome).await?;
        Ok(true)
    }

    async fn claim(&self, pool: &PgPool) -> Result<Option<Claim>, sqlx::Error> {
        let lease = self.0.timeout.as_secs() as i64 + 30;
        sqlx::query_as(
            "WITH next AS (
                 SELECT o.workspace_id, o.asset_id, a.storage_location, a.size_bytes
                 FROM asset_ocr o
                 JOIN assets a ON (a.workspace_id, a.id) = (o.workspace_id, o.asset_id)
                 WHERE o.status = 'pending' AND a.status = 'ready' AND a.trashed_at IS NULL AND o.available_at <= now()
                   AND (o.lease_until IS NULL OR o.lease_until <= now())
                 ORDER BY o.available_at, o.asset_id
                 LIMIT 1 FOR UPDATE OF o, a SKIP LOCKED
             )
             UPDATE asset_ocr o
             SET claim_id = $1, lease_until = now() + $2::bigint * interval '1 second',
                 attempts = o.attempts + 1
             FROM next
             WHERE (o.workspace_id, o.asset_id) = (next.workspace_id, next.asset_id)
             RETURNING o.workspace_id, o.asset_id, o.claim_id, o.attempts,
                       next.storage_location, next.size_bytes",
        )
        .bind(OcrClaimId::generate())
        .bind(lease)
        .fetch_optional(pool)
        .await
    }

    async fn recognize(
        &self,
        storage: &Storage,
        claim: &Claim,
    ) -> Result<Option<Recognition>, Failure> {
        let directory = storage
            .directory(&claim.storage_location)
            .map_err(|_| Failure::StorageUnavailable)?;
        let path = std::path::absolute(Storage::file_path(directory, claim.asset_id))
            .map_err(|_| Failure::StorageUnavailable)?;
        let file = File::open(&path)
            .await
            .map_err(|_| Failure::StorageUnavailable)?;
        if file
            .metadata()
            .await
            .map_err(|_| Failure::StorageUnavailable)?
            .len()
            != claim.size_bytes as u64
        {
            return Err(Failure::StorageUnavailable);
        }
        let mut header = Vec::new();
        file.take(HEADER_BYTES as u64)
            .read_to_end(&mut header)
            .await
            .map_err(|_| Failure::StorageUnavailable)?;
        let is_pdf = header.starts_with(b"%PDF-");
        if !supports_header(&header) {
            return Ok(None);
        }
        if claim.size_bytes as u64 > MAX_SOURCE_BYTES {
            return Err(Failure::InputLimit);
        }
        if is_pdf {
            return self.recognize_pdf(&path).await.map(Some);
        }

        let probe_path = path.clone();
        let size = tokio::task::spawn_blocking(move || imagesize::size(probe_path))
            .await
            .map_err(|_| Failure::InvalidDocument)?
            .map_err(|_| Failure::InvalidDocument)?;
        if !(1..=MAX_IMAGE_SIDE).contains(&size.width)
            || !(1..=MAX_IMAGE_SIDE).contains(&size.height)
            || size.width.saturating_mul(size.height) > MAX_SOURCE_PIXELS
        {
            return Err(Failure::InputLimit);
        }
        let (text, truncated) = self.tesseract(&path, None, MAX_TEXT_BYTES).await?;
        Ok(Some(Recognition {
            text,
            truncated,
            pages_processed: 1,
        }))
    }

    async fn recognize_pdf(&self, path: &Path) -> Result<Recognition, Failure> {
        let mut probe = processing::command(&self.0.pdftotext);
        probe
            .args(["-l", &(MAX_PDF_PAGES + 1).to_string(), "-enc", "UTF-8"])
            .arg(path)
            .arg("-");
        let (embedded, probe_truncated) =
            decode_text(processing::read_pdf_output(probe, MAX_PDF_PROBE_BYTES).await?)?;
        // A truncated probe can end inside a page. Only inspect complete page records.
        let Some((complete, trailing)) = embedded.rsplit_once('\x0c') else {
            return if probe_truncated {
                Ok(Recognition {
                    truncated: true,
                    ..Recognition::default()
                })
            } else {
                Err(Failure::InvalidDocument)
            };
        };
        if !probe_truncated && !trailing.trim().is_empty() {
            return Err(Failure::InvalidDocument);
        }
        let pages = complete.split('\x0c');
        let mut result = Recognition {
            truncated: probe_truncated || pages.clone().nth(MAX_PDF_PAGES).is_some(),
            ..Recognition::default()
        };
        for (index, embedded_page) in pages.take(MAX_PDF_PAGES).enumerate() {
            if embedded_page.chars().any(char::is_alphanumeric) {
                continue;
            }
            if MAX_TEXT_BYTES.saturating_sub(result.text.len()) < 2 {
                result.truncated = true;
                break;
            }
            let page = (index + 1).to_string();
            let mut render = processing::command(&self.0.pdftoppm);
            render
                .args([
                    "-f",
                    &page,
                    "-l",
                    &page,
                    "-singlefile",
                    "-scale-to",
                    &PDF_RENDER_SIDE.to_string(),
                    "-gray",
                ])
                .arg(path);
            let raster =
                processing::read_pdf_output(render, PDF_RENDER_SIDE * PDF_RENDER_SIDE + 1024)
                    .await?;
            if raster.truncated {
                return Err(Failure::OutputLimit);
            }
            let remaining = MAX_TEXT_BYTES - result.text.len() - 1;
            let (page_text, truncated) = self
                .tesseract(Path::new("stdin"), Some(&raster.bytes), remaining)
                .await?;
            if !result.text.is_empty() {
                result.text.push('\n');
            }
            result.text.push_str(page_text.trim());
            result.pages_processed += 1;
            result.truncated |= truncated;
            if truncated {
                break;
            }
        }
        Ok(result)
    }

    async fn tesseract(
        &self,
        source: &Path,
        image: Option<&[u8]>,
        limit: usize,
    ) -> Result<(String, bool), Failure> {
        let mut command = self.tesseract_command();
        command
            .arg(source)
            .args(["stdout", "-l", &self.0.languages]);
        decode_text(read_output(command, limit, image).await?)
    }

    fn tesseract_command(&self) -> tokio::process::Command {
        let mut command = processing::command(&self.0.tesseract);
        command.env("OMP_THREAD_LIMIT", "1");
        if let Some(tessdata) = &self.0.tessdata {
            command.arg("--tessdata-dir").arg(tessdata);
        }
        command
    }
}

pub(crate) fn supports_header(header: &[u8]) -> bool {
    header.starts_with(b"%PDF-") || imagesize::image_type(header).is_ok()
}

pub(crate) async fn enqueue(
    transaction: &mut Transaction<'_, Postgres>,
    cms_id: CmsId,
    asset_id: AssetId,
    supported: bool,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO asset_ocr (workspace_id, asset_id, status)
         VALUES ($1, $2, $3::stowpot_extraction_status) ON CONFLICT DO NOTHING",
    )
    .bind(cms_id)
    .bind(asset_id)
    .bind(if supported { "pending" } else { "unsupported" })
    .execute(&mut **transaction)
    .await?;
    Ok(())
}

async fn finish(
    pool: &PgPool,
    claim: &Claim,
    outcome: Result<Option<Recognition>, Failure>,
) -> Result<(), sqlx::Error> {
    let (status, failure, recognition) = match outcome {
        Ok(Some(recognition)) => (Status::Ready, None, recognition),
        Ok(None) => (Status::Unsupported, None, Recognition::default()),
        Err(failure) => {
            let status = if failure.retryable() && claim.attempts < MAX_ATTEMPTS {
                Status::Pending
            } else {
                Status::Failed
            };
            (status, Some(failure), Recognition::default())
        }
    };
    let updated = sqlx::query(
        "UPDATE asset_ocr
         SET status = $4, failure = $5, recognized_text = $6, pages_processed = $7, truncated = $8,
             search_document = CASE WHEN $4 = 'ready' THEN to_tsvector('simple', $6) END,
             claim_id = NULL, lease_until = NULL, available_at = now() + interval '15 seconds'
         WHERE (workspace_id, asset_id, claim_id) = ($1, $2, $3) AND status = 'pending'",
    )
    .bind(claim.workspace_id)
    .bind(claim.asset_id)
    .bind(claim.claim_id)
    .bind(status)
    .bind(failure)
    .bind(recognition.text)
    .bind(recognition.pages_processed)
    .bind(recognition.truncated)
    .execute(pool)
    .await?;
    if updated.rows_affected() == 1 {
        match status {
            Status::Ready => {
                tracing::debug!(asset_id = %claim.asset_id, pages = recognition.pages_processed, truncated = recognition.truncated, "asset OCR indexed")
            }
            Status::Failed => {
                tracing::warn!(asset_id = %claim.asset_id, ?failure, "asset OCR failed")
            }
            _ => {}
        }
    }
    Ok(())
}
