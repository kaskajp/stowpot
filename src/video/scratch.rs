use crate::ids::AssetId;
use std::{
    io::{self, ErrorKind},
    path::{Path, PathBuf},
};
use tempfile::TempDir;
use uuid::Uuid;

pub(super) fn asset_root(directory: &Path, asset: AssetId) -> PathBuf {
    directory.join(".video-work").join(asset.to_string())
}

pub(super) fn create(parent: &Path, name: &str) -> io::Result<TempDir> {
    create_directory(parent_of(parent)?)?;
    create_directory(parent)?;
    tempfile::Builder::new()
        .prefix(name)
        .rand_bytes(0)
        .tempdir_in(parent)
}

pub(super) async fn reclaim(current: &Path, attempt: i32) -> io::Result<()> {
    remove_claims(parent_of(current)?, Some(attempt)).await
}

pub(crate) async fn remove_asset_scratch(directory: &Path, asset: AssetId) -> io::Result<()> {
    let parent = asset_root(directory, asset);
    remove_claims(&parent, None).await?;
    match tokio::fs::remove_dir(parent).await {
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::NotFound | ErrorKind::DirectoryNotEmpty
            ) =>
        {
            Ok(())
        }
        result => result,
    }
}

async fn remove_claims(parent: &Path, before: Option<i32>) -> io::Result<()> {
    for path in [parent_of(parent)?, parent] {
        match tokio::fs::symlink_metadata(path).await {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => return Err(invalid_directory()),
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        }
    }

    let mut entries = match tokio::fs::read_dir(parent).await {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    while let Some(entry) = entries.next_entry().await? {
        let filename = entry.file_name();
        let Some(generation) = filename.to_str().and_then(claim_generation) else {
            continue;
        };
        // Claim attempts increase in PostgreSQL, irrespective of worker clocks.
        if before.is_none_or(|attempt| generation < attempt) && remove_candidate(&entry).await? {
            tracing::debug!(generation, "reclaimed interrupted video scratch");
        }
    }
    Ok(())
}

fn parent_of(path: &Path) -> io::Result<&Path> {
    path.parent()
        .ok_or_else(|| io::Error::other("video scratch has no parent directory"))
}

fn create_directory(path: &Path) -> io::Result<()> {
    match std::fs::create_dir(path) {
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {
            if std::fs::symlink_metadata(path)?.is_dir() {
                return Ok(());
            }
            Err(invalid_directory())
        }
        result => result,
    }
}

fn invalid_directory() -> io::Error {
    io::Error::new(ErrorKind::InvalidData, "video scratch is not a directory")
}

fn claim_generation(name: &str) -> Option<i32> {
    let (generation, claim_id) = name.split_once('-')?;
    let generation: i32 = generation.parse().ok()?;
    let claim_id = Uuid::parse_str(claim_id).ok()?;
    (generation > 0 && claim_id.get_version_num() == 7).then_some(generation)
}

async fn remove_candidate(entry: &tokio::fs::DirEntry) -> io::Result<bool> {
    match entry.file_type().await {
        Ok(file_type) if file_type.is_dir() => {}
        Ok(_) => return Ok(false),
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    }
    match tokio::fs::remove_dir_all(entry.path()).await {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn reclamation_removes_only_older_claim_directories_for_the_asset() -> io::Result<()> {
        let mount = tempfile::tempdir()?;
        let root = asset_root(mount.path(), AssetId::generate());
        let other_root = asset_root(mount.path(), AssetId::generate());
        let interrupted = create(&root, &format!("1-{}", Uuid::now_v7()))?.keep();
        let current = create(&root, &format!("2-{}", Uuid::now_v7()))?;
        let newer = create(&root, &format!("3-{}", Uuid::now_v7()))?;
        let other = create(&other_root, &format!("1-{}", Uuid::now_v7()))?;
        std::fs::write(interrupted.join("partial-segment.tmp"), b"unfinished")?;
        let unowned = root.join("1-not-a-claim");
        std::fs::create_dir(&unowned)?;
        let legacy = mount.path().join(".video-legacy");
        std::fs::create_dir(&legacy)?;

        reclaim(current.path(), 2).await?;

        assert!(!interrupted.exists());
        for path in [
            current.path(),
            newer.path(),
            other.path(),
            &unowned,
            &legacy,
        ] {
            assert!(
                path.is_dir(),
                "{} should survive reclamation",
                path.display()
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn purging_scratch_leaves_unmanaged_paths_and_other_assets() -> io::Result<()> {
        let mount = tempfile::tempdir()?;
        let id = AssetId::generate();
        let root = asset_root(mount.path(), id);
        let interrupted = create(&root, &format!("1-{}", Uuid::now_v7()))?.keep();
        std::fs::write(interrupted.join("partial-segment.tmp"), b"unfinished")?;
        let other_root = asset_root(mount.path(), AssetId::generate());
        let other = create(&other_root, &format!("1-{}", Uuid::now_v7()))?;
        let unmanaged = root.join("manual-file");
        std::fs::write(&unmanaged, b"preserve")?;

        remove_asset_scratch(mount.path(), id).await?;

        assert!(!interrupted.exists());
        assert!(other.path().is_dir());
        assert_eq!(std::fs::read(&unmanaged)?, b"preserve");
        std::fs::remove_file(unmanaged)?;
        remove_asset_scratch(mount.path(), id).await?;
        assert!(!root.exists());
        remove_asset_scratch(mount.path(), id).await?;
        Ok(())
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn purging_scratch_does_not_follow_an_asset_directory_symlink() -> io::Result<()> {
        let mount = tempfile::tempdir()?;
        let id = AssetId::generate();
        let root = asset_root(mount.path(), id);
        let other_root = asset_root(mount.path(), AssetId::generate());
        let other = create(&other_root, &format!("1-{}", Uuid::now_v7()))?;
        std::os::unix::fs::symlink(other_root, root)?;

        let error = remove_asset_scratch(mount.path(), id).await.unwrap_err();

        assert_eq!(error.kind(), ErrorKind::InvalidData);
        assert!(other.path().is_dir());
        Ok(())
    }
}
