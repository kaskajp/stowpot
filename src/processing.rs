use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::{io::ErrorKind, path::Path, process::Stdio};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
};

#[derive(Clone, Copy, Debug, Deserialize, JsonSchema, Serialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "stowpot_extraction_failure", rename_all = "snake_case")]
pub(crate) enum Failure {
    InvalidDocument,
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

pub(crate) struct Output {
    pub(crate) bytes: Vec<u8>,
    pub(crate) truncated: bool,
}

pub(crate) fn command(executable: &Path) -> Command {
    let mut command = Command::new(executable);
    command.env_clear();
    if let Some(path) = std::env::var_os("PATH") {
        command.env("PATH", path);
    }
    #[cfg(windows)]
    if let Some(system_root) = std::env::var_os("SystemRoot") {
        command.env("SystemRoot", system_root);
    }
    command
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    command
}

pub(crate) async fn read_output(
    mut command: Command,
    limit: usize,
    input: Option<&[u8]>,
) -> Result<Output, Failure> {
    if input.is_some() {
        command.stdin(Stdio::piped());
    }
    let mut child = command
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|_| Failure::ProcessorUnavailable)?;
    let stdout = child.stdout.take().ok_or(Failure::ProcessorUnavailable)?;
    let stdin = child.stdin.take();
    let send = async move {
        if let Some(input) = input {
            let mut stdin = stdin.ok_or(Failure::ProcessorUnavailable)?;
            if let Err(error) = stdin.write_all(input).await
                && error.kind() != ErrorKind::BrokenPipe
            {
                return Err(Failure::InvalidDocument);
            }
        }
        Ok(())
    };
    let receive = async move {
        let mut bytes = Vec::new();
        stdout
            .take(limit as u64 + 1)
            .read_to_end(&mut bytes)
            .await
            .map_err(|_| Failure::InvalidDocument)?;
        Ok(bytes)
    };
    let ((), mut bytes) = tokio::try_join!(send, receive)?;
    let truncated = bytes.len() > limit;
    if truncated {
        child.kill().await.map_err(|_| Failure::OutputLimit)?;
        bytes.truncate(limit);
    } else if !child
        .wait()
        .await
        .map_err(|_| Failure::InvalidDocument)?
        .success()
    {
        return Err(Failure::InvalidDocument);
    }
    Ok(Output { bytes, truncated })
}

pub(crate) fn decode_text(output: Output) -> Result<(String, bool), Failure> {
    let prefix = match std::str::from_utf8(&output.bytes) {
        Ok(text) => text,
        Err(error) if output.truncated && error.error_len().is_none() => {
            std::str::from_utf8(&output.bytes[..error.valid_up_to()])
                .map_err(|_| Failure::InvalidDocument)?
        }
        Err(_) => return Err(Failure::InvalidDocument),
    };
    Ok((
        prefix.trim_start_matches('\u{feff}').replace('\0', ""),
        output.truncated,
    ))
}
