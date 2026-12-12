use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::{io::ErrorKind, path::Path, process::Stdio};
use tokio::{
    fs::File,
    io::{self, AsyncReadExt, AsyncWriteExt},
    process::{ChildStderr, Command},
};

pub(crate) const HEADER_BYTES: usize = 16;
const PDF_DIAGNOSTIC_BYTES: u64 = 4 * 1024;
const PDF_PASSWORD_ERROR: &[u8] = b"Command Line Error: Incorrect password";

#[derive(Clone, Copy, Debug, Deserialize, JsonSchema, Serialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "stowpot_extraction_failure", rename_all = "snake_case")]
pub(crate) enum Failure {
    InvalidDocument,
    PasswordRequired,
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

pub(crate) async fn read_header(path: &Path, expected_size: u64) -> Result<Vec<u8>, Failure> {
    let file = File::open(path)
        .await
        .map_err(|_| Failure::StorageUnavailable)?;
    let metadata = file
        .metadata()
        .await
        .map_err(|_| Failure::StorageUnavailable)?;
    if metadata.len() != expected_size {
        return Err(Failure::StorageUnavailable);
    }
    let mut header = Vec::with_capacity(HEADER_BYTES);
    file.take(HEADER_BYTES as u64)
        .read_to_end(&mut header)
        .await
        .map_err(|_| Failure::StorageUnavailable)?;
    Ok(header)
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

pub(crate) async fn read_pdf_output(mut command: Command, limit: usize) -> Result<Output, Failure> {
    command.env("LC_ALL", "C").stderr(Stdio::piped());
    read_output(command, limit, None).await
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
    let stderr = child.stderr.take();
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
        let truncated = bytes.len() > limit;
        if truncated {
            child.kill().await.map_err(|_| Failure::OutputLimit)?;
            bytes.truncate(limit);
            return Ok((Output { bytes, truncated }, None));
        }
        let status = child.wait().await.map_err(|_| Failure::InvalidDocument)?;
        Ok((Output { bytes, truncated }, Some(status)))
    };
    let ((), (output, status), diagnostics) =
        tokio::try_join!(send, receive, read_diagnostics(stderr))?;
    if let Some(status) = status
        && !status.success()
    {
        if status.code() == Some(1) && diagnostics.trim_ascii_end() == PDF_PASSWORD_ERROR {
            return Err(Failure::PasswordRequired);
        }
        return Err(Failure::InvalidDocument);
    }
    Ok(output)
}

async fn read_diagnostics(stderr: Option<ChildStderr>) -> Result<Vec<u8>, Failure> {
    let mut diagnostics = Vec::new();
    if let Some(mut stderr) = stderr {
        (&mut stderr)
            .take(PDF_DIAGNOSTIC_BYTES + 1)
            .read_to_end(&mut diagnostics)
            .await
            .map_err(|_| Failure::InvalidDocument)?;
        if diagnostics.len() as u64 > PDF_DIAGNOSTIC_BYTES {
            // Keep draining so a noisy processor cannot block before exiting.
            diagnostics.clear();
            io::copy(&mut stderr, &mut io::sink())
                .await
                .map_err(|_| Failure::InvalidDocument)?;
        }
    }
    Ok(diagnostics)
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
