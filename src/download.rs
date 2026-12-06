use crate::{
    assets::{Asset, Status},
    error::Error,
    storage::Storage,
};
use axum::{
    body::Body,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use std::{io::SeekFrom, path::Path};
use tokio::{
    fs::File,
    io::{AsyncReadExt, AsyncSeekExt},
};
use tokio_util::io::ReaderStream;

const READ_BUFFER_BYTES: usize = 64 * 1024;

struct ByteRange {
    start: u64,
    end: u64,
}

impl ByteRange {
    fn len(&self) -> u64 {
        self.end - self.start + 1
    }
}

pub(crate) async fn serve(
    storage: &Storage,
    asset: Asset,
    headers: HeaderMap,
) -> Result<Response, Error> {
    if asset.status != Status::Ready {
        return Err(Error::Conflict("asset has not passed scanning"));
    }
    let size = asset.size_bytes as u64;
    let directory = storage.directory(&asset.storage_location)?;
    let path = Storage::file_path(directory, asset.id);
    let filename = utf8_percent_encode(&asset.filename, NON_ALPHANUMERIC);
    serve_file(
        &path,
        size,
        headers,
        "application/octet-stream",
        format!("attachment; filename*=UTF-8''{filename}"),
    )
    .await
}

pub(crate) async fn serve_file(
    path: &Path,
    size: u64,
    headers: HeaderMap,
    media_type: &'static str,
    disposition: String,
) -> Result<Response, Error> {
    let mut file = File::open(path).await?;
    if file.metadata().await?.len() != size {
        return Err(Error::StorageInconsistent);
    }

    let range = requested_range(&headers, size)?;
    let (status, length) = match &range {
        Some(range) => {
            file.seek(SeekFrom::Start(range.start)).await?;
            (StatusCode::PARTIAL_CONTENT, range.len())
        }
        None => (StatusCode::OK, size),
    };
    let stream = ReaderStream::with_capacity(file.take(length), READ_BUFFER_BYTES);
    let response = (
        status,
        [
            (header::CONTENT_TYPE, media_type.to_owned()),
            (header::CONTENT_DISPOSITION, disposition),
            (header::CONTENT_LENGTH, length.to_string()),
            (header::ACCEPT_RANGES, "bytes".to_owned()),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_owned()),
        ],
        Body::from_stream(stream),
    )
        .into_response();
    if let Some(range) = range {
        let value = format!("bytes {}-{}/{size}", range.start, range.end);
        return Ok(([(header::CONTENT_RANGE, value)], response).into_response());
    }
    Ok(response)
}

fn requested_range(headers: &HeaderMap, size: u64) -> Result<Option<ByteRange>, Error> {
    if headers.contains_key(header::IF_RANGE) {
        return Ok(None);
    }
    let Some(value) = headers
        .get(header::RANGE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("bytes="))
    else {
        return Ok(None);
    };
    if value.contains(',') {
        return Ok(None);
    }
    let invalid = || Error::RangeNotSatisfiable(size);
    let (first, last) = value.split_once('-').ok_or_else(invalid)?;
    let max = size.checked_sub(1).ok_or_else(invalid)?;
    if first.is_empty() {
        let suffix: u64 = last.parse().map_err(|_| invalid())?;
        if suffix == 0 {
            return Err(invalid());
        }
        return Ok(Some(ByteRange {
            start: size.saturating_sub(suffix),
            end: max,
        }));
    }
    let start = first.parse().map_err(|_| invalid())?;
    let end = if last.is_empty() {
        max
    } else {
        last.parse::<u64>().map_err(|_| invalid())?.min(max)
    };
    if start > end {
        return Err(invalid());
    }
    Ok(Some(ByteRange { start, end }))
}
