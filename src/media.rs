use crate::processing;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::path::Path;
use tokio::{fs::File, io::AsyncReadExt, process::Command};

const PROBE_OUTPUT_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy, Eq, JsonSchema, PartialEq, Serialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "stowpot_media_status", rename_all = "snake_case")]
pub(crate) enum Status {
    Pending,
    Ready,
    Unsupported,
    Failed,
}

#[derive(Clone, Copy, Debug, JsonSchema, Serialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "stowpot_media_failure", rename_all = "snake_case")]
pub(crate) enum Failure {
    InvalidMedia,
    InputLimit,
    OutputLimit,
    StorageUnavailable,
    ProcessorUnavailable,
    TimedOut,
}

impl Failure {
    pub(crate) fn retryable(self) -> bool {
        matches!(
            self,
            Self::StorageUnavailable | Self::ProcessorUnavailable | Self::TimedOut
        )
    }
}

impl From<processing::Failure> for Failure {
    fn from(failure: processing::Failure) -> Self {
        match failure {
            processing::Failure::InvalidDocument | processing::Failure::PasswordRequired => {
                Self::InvalidMedia
            }
            processing::Failure::InputLimit => Self::InputLimit,
            processing::Failure::OutputLimit => Self::OutputLimit,
            processing::Failure::StorageUnavailable => Self::StorageUnavailable,
            processing::Failure::ProcessorUnavailable => Self::ProcessorUnavailable,
            processing::Failure::TimedOut => Self::TimedOut,
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Container {
    Wave,
    Flac,
    Ogg,
    Frames,
    Mp4,
    Matroska,
}

pub(crate) const HEADER_BYTES: usize = 16;

impl Container {
    pub(crate) fn detect(header: &[u8]) -> Option<Self> {
        match header {
            [
                b'R',
                b'I',
                b'F',
                b'F',
                _,
                _,
                _,
                _,
                b'W',
                b'A',
                b'V',
                b'E',
                ..,
            ]
            | [
                b'R',
                b'F',
                b'6',
                b'4',
                _,
                _,
                _,
                _,
                b'W',
                b'A',
                b'V',
                b'E',
                ..,
            ] => Some(Self::Wave),
            [b'f', b'L', b'a', b'C', ..] => Some(Self::Flac),
            [b'O', b'g', b'g', b'S', ..] => Some(Self::Ogg),
            [_, _, _, _, b'f', b't', b'y', b'p', ..] => Some(Self::Mp4),
            [0x1a, 0x45, 0xdf, 0xa3, ..] => Some(Self::Matroska),
            [b'I', b'D', b'3', ..] => Some(Self::Frames),
            [0xff, second, ..] if second & 0xe0 == 0xe0 => Some(Self::Frames),
            _ => None,
        }
    }

    pub(crate) fn supports_video(self) -> bool {
        matches!(self, Self::Mp4 | Self::Matroska | Self::Ogg)
    }

    pub(crate) fn configure_input(self, command: &mut Command, path: &Path) {
        let formats = match self {
            Self::Wave => "wav",
            Self::Flac => "flac",
            Self::Ogg => "ogg",
            Self::Frames => "mp3,aac",
            Self::Mp4 => "mov",
            Self::Matroska => "matroska,webm",
        };
        command.args([
            "-v",
            "error",
            "-max_alloc",
            "67108864",
            "-threads",
            "1",
            "-probesize",
            "8388608",
            "-analyzeduration",
            "5000000",
            "-protocol_whitelist",
            "file",
            "-format_whitelist",
            formats,
        ]);
        if matches!(self, Self::Mp4) {
            command.args(["-enable_drefs", "0", "-use_absolute_path", "0"]);
        }
        command.arg("-i").arg(path);
    }
}

#[derive(Deserialize)]
pub(crate) struct Probe {
    pub(crate) streams: Vec<Stream>,
    pub(crate) format: Format,
}

#[derive(Deserialize)]
pub(crate) struct Format {
    duration: Option<String>,
}

impl Format {
    pub(crate) fn duration(&self) -> Result<Option<f64>, Failure> {
        let Some(value) = self.duration.as_deref().filter(|value| *value != "N/A") else {
            return Ok(None);
        };
        let seconds = value.parse::<f64>().map_err(|_| Failure::InvalidMedia)?;
        if !seconds.is_finite() || seconds <= 0.0 {
            return Err(Failure::InvalidMedia);
        }
        Ok(Some(seconds))
    }
}

#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum StreamKind {
    Audio,
    Video,
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
pub(crate) struct Stream {
    pub(crate) index: u32,
    pub(crate) codec_type: StreamKind,
    pub(crate) codec_name: Option<String>,
    pub(crate) profile: Option<String>,
    pub(crate) channels: Option<i32>,
    pub(crate) width: Option<u32>,
    pub(crate) height: Option<u32>,
    pub(crate) sample_aspect_ratio: Option<String>,
    #[serde(default)]
    pub(crate) side_data_list: Vec<SideData>,
    #[serde(default)]
    pub(crate) disposition: Disposition,
}

#[derive(Default, Deserialize)]
pub(crate) struct Disposition {
    #[serde(default)]
    pub(crate) attached_pic: u8,
}

#[derive(Deserialize)]
pub(crate) struct SideData {
    pub(crate) rotation: Option<i32>,
}

pub(crate) async fn probe(
    executable: &Path,
    container: Container,
    path: &Path,
) -> Result<Probe, Failure> {
    let mut command = processing::command(executable);
    container.configure_input(&mut command, path);
    command.args(["-of", "json", "-show_entries",
        "format=duration:stream=index,codec_type,codec_name,profile,channels,width,height,sample_aspect_ratio:stream_disposition=attached_pic:stream_side_data=rotation"]);
    let output = processing::read_output(command, PROBE_OUTPUT_BYTES, None).await?;
    if output.truncated {
        return Err(Failure::OutputLimit);
    }
    serde_json::from_slice(&output.bytes).map_err(|_| Failure::InvalidMedia)
}

pub(crate) async fn source_container(path: &Path, size: u64) -> Result<Option<Container>, Failure> {
    let file = File::open(path)
        .await
        .map_err(|_| Failure::StorageUnavailable)?;
    if file
        .metadata()
        .await
        .map_err(|_| Failure::StorageUnavailable)?
        .len()
        != size
    {
        return Err(Failure::StorageUnavailable);
    }
    let mut header = Vec::new();
    file.take(HEADER_BYTES as u64)
        .read_to_end(&mut header)
        .await
        .map_err(|_| Failure::StorageUnavailable)?;
    Ok(Container::detect(&header))
}
