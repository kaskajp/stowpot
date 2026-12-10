mod encrypted_docx;

use crate::{
    assets,
    credentials::Principal,
    error::Error,
    ids::{AssetId, CmsId, ExtractionClaimId},
    ocr::Ocr,
    processing::{self, Failure, Output, decode_text, read_output},
    storage::Storage,
};
use anyhow::ensure;
use chrono::NaiveDate;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sqlx::{FromRow, PgPool, Postgres, Transaction, types::Json};
use std::{
    io::Read,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{fs::File, io::AsyncReadExt};

const TEXT_BYTES: usize = 256 * 1024;
const METADATA_BYTES: usize = 64 * 1024;
const INPUT_BYTES: u64 = 128 * 1024 * 1024;
const DOCX_XML_BYTES: u64 = 8 * 1024 * 1024;
const MAX_ATTEMPTS: i32 = 3;

#[derive(Clone, Copy, Deserialize, Eq, JsonSchema, PartialEq, Serialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "stowpot_extraction_status", rename_all = "snake_case")]
pub(crate) enum Status {
    Pending,
    Ready,
    Unsupported,
    Failed,
}

#[derive(Clone, Copy, JsonSchema, Serialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "stowpot_extraction_format", rename_all = "snake_case")]
enum Format {
    Image,
    Text,
    Pdf,
    Docx,
}

#[derive(FromRow)]
struct Claim {
    workspace_id: CmsId,
    asset_id: AssetId,
    claim_id: ExtractionClaimId,
    attempts: i32,
    storage_location: String,
    filename: String,
    size_bytes: i64,
}

struct Extracted {
    format: Format,
    metadata: Map<String, Value>,
    text: String,
    truncated: bool,
}

pub struct Extractor {
    exiftool: PathBuf,
    pdftotext: PathBuf,
    timeout: Duration,
}

impl Extractor {
    pub fn new(exiftool: PathBuf, pdftotext: PathBuf, timeout: Duration) -> anyhow::Result<Self> {
        ensure!(
            !exiftool.as_os_str().is_empty() && !pdftotext.as_os_str().is_empty(),
            "exiftool and pdftotext executables are required"
        );
        ensure!(
            !timeout.is_zero() && timeout <= Duration::from_secs(600),
            "extraction timeout must be greater than zero and at most ten minutes"
        );
        Ok(Self {
            exiftool,
            pdftotext,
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
        let outcome = tokio::time::timeout(self.timeout, self.extract(storage, &claim))
            .await
            .unwrap_or(Err(Failure::TimedOut));
        match outcome {
            Ok(Some(extracted)) => save(pool, &claim, extracted).await?,
            Ok(None) => finish_without_extraction(pool, &claim, None).await?,
            Err(failure) => finish_without_extraction(pool, &claim, Some(failure)).await?,
        }
        Ok(true)
    }

    async fn claim(&self, pool: &PgPool) -> Result<Option<Claim>, sqlx::Error> {
        let lease = self.timeout.as_secs() as i64 + 30;
        sqlx::query_as(
            "WITH next AS (
                 SELECT e.workspace_id, e.asset_id, a.storage_location, a.filename, a.size_bytes
                 FROM asset_extractions e
                 JOIN assets a ON (a.workspace_id, a.id) = (e.workspace_id, e.asset_id)
                 WHERE e.status = 'pending' AND a.status = 'ready' AND a.trashed_at IS NULL AND e.available_at <= now()
                   AND (e.lease_until IS NULL OR e.lease_until <= now())
                 ORDER BY e.available_at, e.asset_id
                 LIMIT 1 FOR UPDATE OF e, a SKIP LOCKED
             )
             UPDATE asset_extractions e
             SET claim_id = $1, lease_until = now() + $2::bigint * interval '1 second',
                 attempts = e.attempts + 1
             FROM next
             WHERE (e.workspace_id, e.asset_id) = (next.workspace_id, next.asset_id)
             RETURNING e.workspace_id, e.asset_id, e.claim_id, e.attempts,
                       next.storage_location, next.filename, next.size_bytes",
        )
        .bind(ExtractionClaimId::generate())
        .bind(lease)
        .fetch_optional(pool)
        .await
    }

    async fn extract(
        &self,
        storage: &Storage,
        claim: &Claim,
    ) -> Result<Option<Extracted>, Failure> {
        let directory = storage
            .directory(&claim.storage_location)
            .map_err(|_| Failure::StorageUnavailable)?;
        let path = tokio::fs::canonicalize(Storage::file_path(directory, claim.asset_id))
            .await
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
        file.take(16)
            .read_to_end(&mut header)
            .await
            .map_err(|_| Failure::StorageUnavailable)?;
        let Some(format) = detect_format(&header, &claim.filename) else {
            return Ok(None);
        };
        if claim.size_bytes as u64 > INPUT_BYTES && !matches!(format, Format::Text) {
            return Err(Failure::InputLimit);
        }
        if matches!(format, Format::Docx) && header.starts_with(encrypted_docx::COMPOUND_SIGNATURE)
        {
            let protected =
                tokio::task::spawn_blocking(move || encrypted_docx::password_required(&path))
                    .await
                    .map_err(|_| Failure::InvalidDocument)??;
            return if protected {
                Err(Failure::PasswordRequired)
            } else {
                Ok(None)
            };
        }

        let mut metadata = Map::new();
        let (text, truncated) = match format {
            Format::Image => {
                metadata = self.metadata(&path).await?;
                (String::new(), false)
            }
            Format::Pdf => {
                let mut command = processing::command(&self.pdftotext);
                command.args(["-enc", "UTF-8"]).arg(&path).arg("-");
                decode_text(processing::read_pdf_output(command, TEXT_BYTES).await?)?
            }
            Format::Docx => tokio::task::spawn_blocking(move || read_docx(&path))
                .await
                .map_err(|_| Failure::InvalidDocument)??,
            Format::Text => {
                let file = File::open(&path)
                    .await
                    .map_err(|_| Failure::StorageUnavailable)?;
                let mut bytes = Vec::new();
                file.take(TEXT_BYTES as u64 + 1)
                    .read_to_end(&mut bytes)
                    .await
                    .map_err(|_| Failure::StorageUnavailable)?;
                let truncated = bytes.len() > TEXT_BYTES;
                bytes.truncate(TEXT_BYTES);
                decode_text(Output { bytes, truncated })?
            }
        };
        Ok(Some(Extracted {
            format,
            metadata,
            text,
            truncated,
        }))
    }

    async fn metadata(&self, path: &Path) -> Result<Map<String, Value>, Failure> {
        let mut command = processing::command(&self.exiftool);
        command
            .args([
                "-config",
                "",
                "-json",
                "-G0:1",
                "-n",
                "-EXIF:all",
                "-IPTC:all",
                "-XMP:all",
            ])
            .arg(path);
        let output = read_output(command, METADATA_BYTES, None).await?;
        if output.truncated {
            return Err(Failure::OutputLimit);
        }
        let mut entries: Vec<Map<String, Value>> =
            serde_json::from_slice(&output.bytes).map_err(|_| Failure::InvalidDocument)?;
        if entries.len() != 1 {
            return Err(Failure::InvalidDocument);
        }
        let mut metadata = entries.remove(0);
        metadata.retain(|key, _| {
            key.starts_with("EXIF:") || key.starts_with("IPTC:") || key.starts_with("XMP:")
        });
        metadata.values_mut().for_each(remove_nul);
        Ok(metadata)
    }
}

fn detect_format(header: &[u8], filename: &str) -> Option<Format> {
    if imagesize::image_type(header).is_ok() {
        return Some(Format::Image);
    }
    if header.starts_with(b"%PDF-") {
        return Some(Format::Pdf);
    }
    let extension = Path::new(filename).extension()?.to_str()?;
    match extension.to_ascii_lowercase().as_str() {
        "docx"
            if header.starts_with(b"PK\x03\x04")
                || header.starts_with(encrypted_docx::COMPOUND_SIGNATURE) =>
        {
            Some(Format::Docx)
        }
        "txt" | "md" | "markdown" => Some(Format::Text),
        _ => None,
    }
}

fn read_docx(path: &Path) -> Result<(String, bool), Failure> {
    let file = std::fs::File::open(path).map_err(|_| Failure::StorageUnavailable)?;
    let mut archive = zip::ZipArchive::new(file).map_err(|_| Failure::InvalidDocument)?;
    let document = archive
        .by_name("word/document.xml")
        .map_err(|_| Failure::InvalidDocument)?;
    if document.size() > DOCX_XML_BYTES {
        return Err(Failure::InputLimit);
    }
    let mut xml = String::new();
    document
        .take(DOCX_XML_BYTES + 1)
        .read_to_string(&mut xml)
        .map_err(|_| Failure::InvalidDocument)?;
    if xml.len() as u64 > DOCX_XML_BYTES {
        return Err(Failure::InputLimit);
    }

    let options = roxmltree::ParsingOptions {
        allow_dtd: false,
        nodes_limit: 200_000,
        ..Default::default()
    };
    let document = roxmltree::Document::parse_with_options(&xml, options)
        .map_err(|_| Failure::InvalidDocument)?;
    let mut text = String::new();
    let mut truncated = false;
    for node in document.descendants().filter(roxmltree::Node::is_element) {
        let tag = node.tag_name();
        if !matches!(
            tag.namespace(),
            Some(
                "http://schemas.openxmlformats.org/wordprocessingml/2006/main"
                    | "http://purl.oclc.org/ooxml/wordprocessingml/main"
            )
        ) {
            continue;
        }
        let fragment = match tag.name() {
            "p" | "br" => "\n",
            "tab" => "\t",
            "t" => node.text().unwrap_or_default(),
            _ => continue,
        };
        let remaining = TEXT_BYTES - text.len();
        if fragment.len() > remaining {
            text.push_str(&fragment[..fragment.floor_char_boundary(remaining)]);
            truncated = true;
            break;
        }
        text.push_str(fragment);
    }
    Ok((text, truncated))
}

fn remove_nul(value: &mut Value) {
    match value {
        Value::String(text) => text.retain(|character| character != '\0'),
        Value::Array(values) => values.iter_mut().for_each(remove_nul),
        Value::Object(object) => object.values_mut().for_each(remove_nul),
        _ => {}
    }
}

pub(crate) async fn enqueue(
    transaction: &mut Transaction<'_, Postgres>,
    cms_id: CmsId,
    asset_id: AssetId,
) -> Result<(), sqlx::Error> {
    sqlx::query("INSERT INTO asset_extractions (workspace_id, asset_id) VALUES ($1, $2) ON CONFLICT DO NOTHING")
        .bind(cms_id)
        .bind(asset_id)
        .execute(&mut **transaction)
        .await?;
    Ok(())
}

async fn save(pool: &PgPool, claim: &Claim, extracted: Extracted) -> Result<(), sqlx::Error> {
    let completed = sqlx::query(
        "UPDATE asset_extractions
         SET status = 'ready', format = $4, metadata = $5, extracted_text = $6, truncated = $7,
             search_document = jsonb_to_tsvector('simple', $5::jsonb, '[\"string\",\"numeric\",\"boolean\"]'::jsonb) ||
                 to_tsvector('simple', $6),
             failure = NULL, claim_id = NULL, lease_until = NULL
         WHERE (workspace_id, asset_id, claim_id) = ($1, $2, $3) AND status = 'pending'",
    )
    .bind(claim.workspace_id)
    .bind(claim.asset_id)
    .bind(claim.claim_id)
    .bind(extracted.format)
    .bind(Json(extracted.metadata))
    .bind(extracted.text)
    .bind(extracted.truncated)
    .execute(pool)
    .await?;
    if completed.rows_affected() == 1 {
        tracing::debug!(asset_id = %claim.asset_id, truncated = extracted.truncated, "asset extraction indexed");
    }
    Ok(())
}

async fn finish_without_extraction(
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
        "UPDATE asset_extractions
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
        tracing::warn!(asset_id = %claim.asset_id, ?failure, "asset extraction failed");
    }
    Ok(())
}

#[derive(FromRow, JsonSchema, Serialize)]
pub(crate) struct Extraction {
    asset_id: AssetId,
    status: Status,
    #[serde(skip_serializing_if = "Option::is_none")]
    format: Option<Format>,
    #[serde(skip_serializing_if = "Option::is_none")]
    failure: Option<Failure>,
    #[sqlx(json)]
    metadata: Map<String, Value>,
    #[sqlx(skip)]
    #[serde(skip_serializing_if = "Option::is_none")]
    normalized_metadata: Option<NormalizedMetadata>,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
    truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[sqlx(json(nullable))]
    ocr: Option<Ocr>,
}

#[derive(JsonSchema, Serialize)]
struct NormalizedMetadata {
    #[serde(skip_serializing_if = "Option::is_none")]
    author: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    capture_date: Option<NaiveDate>,
    #[serde(skip_serializing_if = "Option::is_none")]
    camera_make: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    camera_model: Option<String>,
}

impl NormalizedMetadata {
    fn from_raw(metadata: &Map<String, Value>) -> Option<Self> {
        let author = first_metadata_text(
            metadata,
            &["XMP:XMP-dc:Creator", "IPTC:By-line", "EXIF:IFD0:Artist"],
        );
        let capture_date = [
            "EXIF:ExifIFD:DateTimeOriginal",
            "XMP:XMP-exif:DateTimeOriginal",
            "XMP:XMP-photoshop:DateCreated",
            "IPTC:DateCreated",
        ]
        .iter()
        .filter_map(|key| metadata.get(*key).and_then(metadata_text))
        .find_map(normalize_capture_date);
        let camera_make = first_metadata_text(metadata, &["EXIF:IFD0:Make", "XMP:XMP-tiff:Make"]);
        let camera_model =
            first_metadata_text(metadata, &["EXIF:IFD0:Model", "XMP:XMP-tiff:Model"]);
        if author.is_none()
            && capture_date.is_none()
            && camera_make.is_none()
            && camera_model.is_none()
        {
            return None;
        }
        Some(Self {
            author: author.map(str::to_owned),
            capture_date,
            camera_make: camera_make.map(str::to_owned),
            camera_model: camera_model.map(str::to_owned),
        })
    }
}

fn first_metadata_text<'a>(metadata: &'a Map<String, Value>, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|key| metadata.get(*key).and_then(metadata_text))
}

fn metadata_text(value: &Value) -> Option<&str> {
    fn nonblank(value: &Value) -> Option<&str> {
        value
            .as_str()
            .map(str::trim)
            .filter(|text| !text.is_empty())
    }
    match value {
        Value::Array(values) => values.iter().find_map(nonblank),
        _ => nonblank(value),
    }
}

fn normalize_capture_date(text: &str) -> Option<NaiveDate> {
    let date = text.get(..10)?;
    if !matches!(text.as_bytes().get(10), None | Some(b' ' | b'T')) {
        return None;
    }
    NaiveDate::parse_from_str(date, "%Y:%m:%d")
        .or_else(|_| NaiveDate::parse_from_str(date, "%Y-%m-%d"))
        .ok()
}

pub(crate) async fn get(
    pool: &PgPool,
    principal: Principal,
    asset: AssetId,
    include_text: bool,
) -> Result<Extraction, Error> {
    let extraction: Option<Extraction> = sqlx::query_as(
        "SELECT e.asset_id, e.status, e.format, e.failure, e.metadata, e.truncated,
                CASE WHEN $3 AND e.status = 'ready' THEN e.extracted_text END AS text,
                CASE WHEN o.asset_id IS NOT NULL THEN jsonb_build_object(
                    'status', o.status, 'failure', o.failure, 'pages_processed', o.pages_processed,
                    'truncated', o.truncated,
                    'text', CASE WHEN $3 AND o.status = 'ready' THEN o.recognized_text END
                ) END AS ocr
         FROM asset_extractions e JOIN assets a ON (a.workspace_id, a.id) = (e.workspace_id, e.asset_id)
         LEFT JOIN asset_ocr o ON (o.workspace_id, o.asset_id) = (e.workspace_id, e.asset_id)
         WHERE e.workspace_id = $1 AND e.asset_id = $2 AND a.status = 'ready' AND a.trashed_at IS NULL",
    )
    .bind(principal.workspace_id)
    .bind(asset)
    .bind(include_text)
    .fetch_optional(pool)
    .await?;
    if let Some(mut extraction) = extraction {
        extraction.normalized_metadata = NormalizedMetadata::from_raw(&extraction.metadata);
        return Ok(extraction);
    }
    assets::get(pool, principal, asset).await?;
    Err(Error::Conflict(
        "asset extraction is not available before scan clearance",
    ))
}
