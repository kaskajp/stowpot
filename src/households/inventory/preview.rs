use crate::{error::Error, processing};
use serde::Deserialize;
use std::{path::Path, time::Duration};
use tokio::{sync::Semaphore, time::timeout};

static RENDERS: Semaphore = Semaphore::const_new(2);

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Size {
    Thumbnail,
    Detail,
}

fn raster(data: &[u8]) -> bool {
    data.starts_with(b"\xff\xd8\xff")
        || data.starts_with(b"\x89PNG\r\n\x1a\n")
        || data.starts_with(b"GIF87a")
        || data.starts_with(b"GIF89a")
        || (data.starts_with(b"RIFF") && data.get(8..12) == Some(b"WEBP"))
        || matches!(
            data.get(4..12),
            Some(b"ftypavif" | b"ftypavis" | b"ftypheic" | b"ftypheix" | b"ftypmif1")
        )
}

pub(super) async fn render(data: &[u8], size: Size) -> Result<Vec<u8>, Error> {
    if !raster(data) {
        return Err(Error::UnsupportedMediaType("a photo"));
    }
    let side = match size {
        Size::Thumbnail => 160,
        Size::Detail => 1280,
    };
    let _permit = timeout(Duration::from_secs(5), RENDERS.acquire())
        .await
        .map_err(|_| Error::UploadBusy)?
        .map_err(|_| Error::StorageUnavailable)?;
    #[cfg(target_os = "linux")]
    let mut command = {
        let mut limit = processing::command(Path::new("prlimit"));
        limit.args(["--as=805306368", "--", "vipsthumbnail"]);
        limit
    };
    #[cfg(not(target_os = "linux"))]
    let mut command = processing::command(Path::new("vipsthumbnail"));
    command.args([
        "stdin",
        "--size",
        &format!("{side}x{side}>"),
        "--vips-concurrency=1",
        "-o",
        ".jpg[Q=82,strip]",
    ]);
    let output = timeout(
        Duration::from_secs(8),
        processing::read_output(command, 2 * 1024 * 1024, Some(data)),
    )
    .await
    .map_err(|_| Error::StorageUnavailable)?
    .map_err(|failure| match failure {
        processing::Failure::ProcessorUnavailable => Error::StorageUnavailable,
        _ => Error::Invalid("cannot preview photo"),
    })?;
    if output.truncated || !output.bytes.starts_with(b"\xff\xd8\xff") {
        return Err(Error::Invalid("cannot preview photo"));
    }
    Ok(output.bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn documents_are_never_sent_to_the_photo_renderer() {
        assert!(matches!(
            render(b"%PDF-1.6", Size::Thumbnail).await,
            Err(Error::UnsupportedMediaType(_))
        ));
    }

    #[tokio::test]
    #[ignore = "requires libvips"]
    async fn previews_fit_each_requested_size_without_upscaling() -> anyhow::Result<()> {
        let photo = tokio::process::Command::new("vips")
            .args(["black", ".png", "300", "600", "--bands=3"])
            .output()
            .await?;
        assert!(photo.status.success());
        for (size, width) in [(Size::Thumbnail, 80), (Size::Detail, 300)] {
            let bytes = render(&photo.stdout, size).await?;
            let dimensions = imagesize::blob_size(&bytes)?;
            assert_eq!((dimensions.width, dimensions.height), (width, width * 2));
        }
        Ok(())
    }
}
