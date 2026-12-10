use crate::{error::Error, media::Failure, storage::Storage};
use std::{fmt::Write, path::Path, str::FromStr};
use tokio::{
    fs::File,
    io::{AsyncReadExt, AsyncWriteExt},
};

pub(super) const PLAYLIST: &str = "index.m3u8";
pub(super) const INIT: &str = "init.mp4";
pub(super) const SEGMENT_PATTERN: &str = "seg-%05d.m4s";
pub(super) const SEGMENT_SECONDS: u32 = 4;
pub(super) const MAX_DURATION_SECONDS: u32 = 1800;
pub(super) const MAX_SEGMENTS: i32 = 460;
const MAX_PLAYLIST_BYTES: u64 = 256 * 1024;
pub(super) const MAX_VARIANT_BYTES: u64 = 4 * 1024 * 1024 * 1024;

pub(super) enum Part {
    Playlist,
    Init,
    Segment(i32),
}

impl FromStr for Part {
    type Err = Error;

    fn from_str(name: &str) -> Result<Self, Error> {
        match name {
            PLAYLIST => Ok(Self::Playlist),
            INIT => Ok(Self::Init),
            _ => {
                let number = name
                    .strip_prefix("seg-")
                    .and_then(|name| name.strip_suffix(".m4s"))
                    .filter(|number| {
                        number.len() == 5 && number.bytes().all(|byte| byte.is_ascii_digit())
                    })
                    .and_then(|number| number.parse().ok())
                    .ok_or(Error::AssetNotFound)?;
                Ok(Self::Segment(number))
            }
        }
    }
}

impl Part {
    pub(super) fn filename(&self) -> String {
        match self {
            Self::Playlist => PLAYLIST.to_owned(),
            Self::Init => INIT.to_owned(),
            Self::Segment(number) => format!("seg-{number:05}.m4s"),
        }
    }

    pub(super) fn media_type(&self) -> &'static str {
        match self {
            Self::Playlist => "application/vnd.apple.mpegurl",
            Self::Init | Self::Segment(_) => "video/mp4",
        }
    }

    pub(super) fn available(&self, count: i32) -> bool {
        !matches!(self, Self::Segment(number) if *number >= count)
    }
}

pub(super) struct Manifest {
    pub(super) segment_count: i32,
    pub(super) bandwidth_bps: i64,
}

impl Manifest {
    pub(super) async fn validate(directory: &Path) -> Result<Self, Failure> {
        let mut bytes = Vec::new();
        let playlist = File::open(directory.join(PLAYLIST))
            .await
            .map_err(|_| Failure::StorageUnavailable)?;
        playlist
            .take(MAX_PLAYLIST_BYTES + 1)
            .read_to_end(&mut bytes)
            .await
            .map_err(|_| Failure::StorageUnavailable)?;
        if bytes.len() as u64 > MAX_PLAYLIST_BYTES {
            return Err(Failure::OutputLimit);
        }
        let playlist = std::str::from_utf8(&bytes).map_err(|_| Failure::InvalidMedia)?;
        let mut lines = playlist.lines();
        if lines.next() != Some("#EXTM3U") || playlist.lines().last() != Some("#EXT-X-ENDLIST") {
            return Err(Failure::InvalidMedia);
        }
        let mut total_bytes = sync_part(directory, &Part::Init).await? + bytes.len() as u64;
        let mut segment_count = 0;
        let mut bandwidth_bps = 0;
        let mut duration = 0.0;
        let mut target_duration = 1;
        let mut entries = String::new();
        let mut pending = None;
        let mut has_map = false;
        for line in lines {
            if line == "#EXT-X-MAP:URI=\"init.mp4\"" {
                has_map = true;
            } else if let Some(value) = line.strip_prefix("#EXTINF:") {
                let seconds = value
                    .split(',')
                    .next()
                    .and_then(|value| value.parse::<f64>().ok())
                    .filter(|seconds| seconds.is_finite() && *seconds > 0.0)
                    .ok_or(Failure::InvalidMedia)?;
                if pending.replace(seconds).is_some() {
                    return Err(Failure::InvalidMedia);
                }
            } else if !line.is_empty() && !line.starts_with('#') {
                let seconds = pending.take().ok_or(Failure::InvalidMedia)?;
                let part = Part::Segment(segment_count);
                if line != part.filename() {
                    return Err(Failure::InvalidMedia);
                }
                let size = sync_part(directory, &part).await?;
                segment_count += 1;
                duration += seconds;
                target_duration = target_duration.max(seconds.ceil() as u32);
                writeln!(entries, "#EXTINF:{seconds:.6},\n{line}")
                    .expect("writing to a String succeeds");
                total_bytes += size;
                if segment_count > MAX_SEGMENTS
                    || duration > f64::from(MAX_DURATION_SECONDS) + 0.01
                    || total_bytes > MAX_VARIANT_BYTES
                {
                    return Err(Failure::OutputLimit);
                }
                bandwidth_bps = bandwidth_bps.max((size as f64 * 8.0 / seconds).ceil() as i64);
            }
        }
        if !has_map || segment_count == 0 || pending.is_some() {
            return Err(Failure::InvalidMedia);
        }
        let playlist = format!(
            "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:{target_duration}\n\
             #EXT-X-MEDIA-SEQUENCE:0\n#EXT-X-PLAYLIST-TYPE:VOD\n#EXT-X-INDEPENDENT-SEGMENTS\n\
             #EXT-X-MAP:URI=\"init.mp4\"\n{entries}#EXT-X-ENDLIST\n"
        );
        let mut file = File::create(directory.join(PLAYLIST))
            .await
            .map_err(|_| Failure::StorageUnavailable)?;
        file.write_all(playlist.as_bytes())
            .await
            .map_err(|_| Failure::StorageUnavailable)?;
        file.sync_all()
            .await
            .map_err(|_| Failure::StorageUnavailable)?;
        Storage::sync_directory(directory)
            .await
            .map_err(|_| Failure::StorageUnavailable)?;
        Ok(Self {
            segment_count,
            bandwidth_bps,
        })
    }
}

async fn sync_part(directory: &Path, part: &Part) -> Result<u64, Failure> {
    let file = File::options()
        .write(true)
        .open(directory.join(part.filename()))
        .await
        .map_err(|_| Failure::StorageUnavailable)?;
    let size = file
        .metadata()
        .await
        .map_err(|_| Failure::StorageUnavailable)?
        .len();
    if size == 0 || size > MAX_VARIANT_BYTES {
        return Err(Failure::OutputLimit);
    }
    file.sync_all()
        .await
        .map_err(|_| Failure::StorageUnavailable)?;
    Ok(size)
}
