use crate::media::Failure;
use std::{fs, io::ErrorKind, path::Path, time::Duration};
use tokio::{
    process::Child,
    time::{MissedTickBehavior, interval},
};

const SCRATCH_CHECK_INTERVAL: Duration = Duration::from_millis(500);
// Allow the init file, playlist, and transitional filenames during atomic renames.
const MAX_SCRATCH_ENTRIES: usize = super::hls::MAX_SEGMENTS as usize + 4;

pub(super) async fn monitor(
    child: &mut Child,
    directory: &Path,
    byte_limit: u64,
) -> Result<(), Failure> {
    let mut checks = interval(SCRATCH_CHECK_INTERVAL);
    checks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            status = child.wait() => {
                let status = status.map_err(|_| Failure::ProcessorUnavailable)?;
                check_scratch(directory, byte_limit).await?;
                return status.success().then_some(()).ok_or(Failure::InvalidMedia);
            }
            _ = checks.tick() => {
                if let Err(failure) = check_scratch(directory, byte_limit).await {
                    child.kill().await.map_err(|_| Failure::ProcessorUnavailable)?;
                    return Err(failure);
                }
            }
        }
    }
}

async fn check_scratch(directory: &Path, byte_limit: u64) -> Result<(), Failure> {
    let directory = directory.to_owned();
    tokio::task::spawn_blocking(move || check_scratch_usage(&directory, byte_limit))
        .await
        .map_err(|_| Failure::StorageUnavailable)?
}

fn check_scratch_usage(directory: &Path, byte_limit: u64) -> Result<(), Failure> {
    let entries = fs::read_dir(directory).map_err(|_| Failure::StorageUnavailable)?;
    let mut total_bytes = 0u64;
    for (count, entry) in entries.enumerate() {
        if count >= MAX_SCRATCH_ENTRIES {
            return Err(Failure::OutputLimit);
        }
        let entry = entry.map_err(|_| Failure::StorageUnavailable)?;
        let metadata = match entry.metadata() {
            Ok(metadata) => metadata,
            // FFmpeg can rename a segment after directory enumeration.
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(_) => return Err(Failure::StorageUnavailable),
        };
        if !metadata.is_file() {
            return Err(Failure::InvalidMedia);
        }
        total_bytes = total_bytes.saturating_add(metadata.len());
        if total_bytes > byte_limit {
            return Err(Failure::OutputLimit);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::processing;
    use std::{path::PathBuf, process::Stdio};

    #[test]
    fn scratch_limit_counts_final_and_temporary_hls_parts_together() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        fs::write(directory.path().join("init.mp4"), b"init")?;
        fs::write(directory.path().join("seg-00000.m4s"), b"segment")?;
        fs::write(directory.path().join("seg-00001.m4s.tmp"), b"partial")?;

        assert!(check_scratch_usage(directory.path(), 18).is_ok());
        assert!(matches!(
            check_scratch_usage(directory.path(), 17),
            Err(Failure::OutputLimit)
        ));
        Ok(())
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn monitor_reaps_a_running_encoder_when_its_scratch_exceeds_the_budget()
    -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        fs::write(directory.path().join("seg-00000.m4s.tmp"), b"partial")?;
        let mut child = processing::command(Path::new("/bin/sleep"))
            .arg("30")
            .spawn()?;

        let result = tokio::time::timeout(
            Duration::from_secs(3),
            monitor(&mut child, directory.path(), 5),
        )
        .await?;

        assert!(matches!(result, Err(Failure::OutputLimit)));
        assert!(child.try_wait()?.is_some());
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires FFmpeg with libx264"]
    async fn ffmpeg_hls_output_above_budget_is_rejected() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let executable = std::env::var_os("STOWPOT_FFMPEG")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("ffmpeg"));
        let mut child = processing::command(&executable)
            .current_dir(directory.path())
            .args([
                "-f",
                "lavfi",
                "-i",
                "testsrc2=s=320x240:r=8",
                "-t",
                "1",
                "-c:v",
                "libx264",
                "-threads",
                "1",
                "-f",
                "hls",
                "-hls_segment_type",
                "fmp4",
                "index.m3u8",
            ])
            .stdout(Stdio::null())
            .spawn()?;

        let result = monitor(&mut child, directory.path(), 128).await;

        assert!(matches!(result, Err(Failure::OutputLimit)));
        assert!(child.try_wait()?.is_some());
        Ok(())
    }
}
