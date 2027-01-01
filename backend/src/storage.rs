use std::path::{Path, PathBuf};

use async_trait::async_trait;
use sha2::{Digest, Sha256};
use tokio::{fs::File, io::AsyncReadExt};

use crate::error::{AppError, AppResult};

#[derive(Debug)]
pub struct TempBlob {
    pub file: File,
    pub path: PathBuf,
}

impl Drop for TempBlob {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_file(&self.path)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::debug!(path = %self.path.display(), %error, "failed to remove temporary blob");
        }
    }
}

#[async_trait]
pub trait ObjectStore: std::fmt::Debug + Send + Sync {
    async fn create_temp(&self) -> AppResult<TempBlob>;
    async fn persist(&self, temp: TempBlob, sha256: &str, size: u64) -> AppResult<()>;
    async fn open(&self, sha256: &str) -> AppResult<File>;
    /// Returns the namespaced path for an upload chunk.
    ///
    /// # Errors
    /// Returns an error when the chunk offset is negative.
    fn upload_chunk_path(&self, upload_id: uuid::Uuid, offset: i64) -> AppResult<PathBuf>;
    async fn persist_chunk(
        &self,
        upload_id: uuid::Uuid,
        offset: i64,
        temp: TempBlob,
    ) -> AppResult<()>;
    async fn verify_chunk(
        &self,
        upload_id: uuid::Uuid,
        offset: i64,
        sha256: &str,
        size: u64,
    ) -> AppResult<()>;
    async fn remove_upload(&self, upload_id: uuid::Uuid) -> AppResult<()>;
}

#[derive(Debug)]
pub struct LocalStore {
    root: PathBuf,
    temp: PathBuf,
}

impl LocalStore {
    pub(crate) async fn new(root: PathBuf) -> AppResult<Self> {
        let temp = root.join("tmp");
        tokio::fs::create_dir_all(&temp).await?;
        let store = Self { root, temp };
        store.clean_temp().await?;
        Ok(store)
    }

    fn blob_path(&self, sha256: &str) -> AppResult<PathBuf> {
        validate_sha256(sha256)?;
        Ok(self.root.join(&sha256[..2]).join(sha256))
    }

    async fn clean_temp(&self) -> AppResult<()> {
        let mut entries = tokio::fs::read_dir(&self.temp).await?;
        while let Some(entry) = entries.next_entry().await? {
            if entry.file_type().await?.is_file() {
                tokio::fs::remove_file(entry.path()).await?;
            }
        }
        Ok(())
    }
}

#[async_trait]
impl ObjectStore for LocalStore {
    async fn create_temp(&self) -> AppResult<TempBlob> {
        let path = self.temp.join(uuid::Uuid::new_v4().to_string());
        let file = File::options()
            .write(true)
            .create_new(true)
            .open(&path)
            .await?;
        Ok(TempBlob { file, path })
    }

    async fn persist(&self, temp: TempBlob, sha256: &str, size: u64) -> AppResult<()> {
        validate_sha256(sha256)?;
        let destination = self.blob_path(sha256)?;
        if let Some(parent) = destination.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        temp.file.sync_all().await?;

        if destination.exists() {
            verify_blob(&destination, sha256, size).await?;
            tokio::fs::remove_file(&temp.path).await?;
            return Ok(());
        }
        tokio::fs::rename(&temp.path, &destination).await?;
        Ok(())
    }

    async fn open(&self, sha256: &str) -> AppResult<File> {
        let path = self.blob_path(sha256)?;
        File::open(path).await.map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                AppError::Conflict("file content is not available on this node".to_owned())
            } else {
                AppError::Io(error)
            }
        })
    }

    fn upload_chunk_path(&self, upload_id: uuid::Uuid, offset: i64) -> AppResult<PathBuf> {
        if offset < 0 {
            return Err(AppError::BadRequest(
                "chunk offset must not be negative".to_owned(),
            ));
        }
        Ok(self
            .root
            .join("uploads")
            .join(upload_id.to_string())
            .join(format!("{offset}.part")))
    }

    async fn persist_chunk(
        &self,
        upload_id: uuid::Uuid,
        offset: i64,
        temp: TempBlob,
    ) -> AppResult<()> {
        let destination = self.upload_chunk_path(upload_id, offset)?;
        if let Some(parent) = destination.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        temp.file.sync_all().await?;
        tokio::fs::rename(&temp.path, destination).await?;
        Ok(())
    }

    async fn verify_chunk(
        &self,
        upload_id: uuid::Uuid,
        offset: i64,
        sha256: &str,
        size: u64,
    ) -> AppResult<()> {
        let path = self.upload_chunk_path(upload_id, offset)?;
        verify_blob(&path, sha256, size).await
    }

    async fn remove_upload(&self, upload_id: uuid::Uuid) -> AppResult<()> {
        let path = self.root.join("uploads").join(upload_id.to_string());
        match tokio::fs::remove_dir_all(path).await {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(AppError::Io(error)),
        }
    }
}

pub(crate) fn validate_sha256(sha256: &str) -> AppResult<()> {
    if sha256.len() != 64 || !sha256.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(AppError::BadRequest(
            "SHA-256 must contain exactly 64 hexadecimal characters".to_owned(),
        ));
    }
    if sha256.bytes().any(|byte| byte.is_ascii_uppercase()) {
        return Err(AppError::BadRequest(
            "SHA-256 must use lowercase hexadecimal".to_owned(),
        ));
    }
    Ok(())
}

pub(crate) async fn verify_blob(
    path: &Path,
    expected_sha256: &str,
    expected_size: u64,
) -> AppResult<()> {
    validate_sha256(expected_sha256)?;
    let mut file = File::open(path).await?;
    let mut hasher = Sha256::new();
    let mut size = 0_u64;
    let mut buffer = vec![0_u8; 64 * 1024];
    loop {
        let count = file.read(&mut buffer).await?;
        if count == 0 {
            break;
        }
        size = size.saturating_add(count as u64);
        hasher.update(&buffer[..count]);
    }
    let actual_sha256 = hex::encode(hasher.finalize());
    if size != expected_size || actual_sha256 != expected_sha256 {
        return Err(AppError::Conflict(
            "blob failed size or SHA-256 verification".to_owned(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use sha2::{Digest, Sha256};
    use tempfile::TempDir;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;

    #[tokio::test]
    async fn persists_and_reads_content_addressed_blobs() -> Result<(), Box<dyn std::error::Error>>
    {
        let directory = TempDir::new()?;
        let store = LocalStore::new(directory.path().to_path_buf()).await?;
        let content = b"replicated content";
        let digest = hex::encode(Sha256::digest(content));

        let mut temp = store.create_temp().await?;
        temp.file.write_all(content).await?;
        store.persist(temp, &digest, content.len() as u64).await?;

        let mut duplicate = store.create_temp().await?;
        duplicate.file.write_all(content).await?;
        store
            .persist(duplicate, &digest, content.len() as u64)
            .await?;

        let mut file = store.open(&digest).await?;
        let mut actual = Vec::new();
        file.read_to_end(&mut actual).await?;
        assert_eq!(actual, content);
        assert!(store.open(&"a".repeat(64)).await.is_err());
        Ok(())
    }

    #[tokio::test]
    async fn startup_removes_only_temporary_files() -> Result<(), Box<dyn std::error::Error>> {
        let directory = TempDir::new()?;
        let temp_root = directory.path().join("tmp");
        tokio::fs::create_dir_all(&temp_root).await?;
        let stale = temp_root.join("stale");
        tokio::fs::write(&stale, b"partial").await?;
        let nested = temp_root.join("nested");
        tokio::fs::create_dir(&nested).await?;
        let store = LocalStore::new(directory.path().to_path_buf()).await?;
        assert!(!stale.exists());
        assert!(nested.exists());
        assert!(store.create_temp().await.is_ok());
        Ok(())
    }

    #[tokio::test]
    async fn upload_chunks_are_verified_and_removed() -> Result<(), Box<dyn std::error::Error>> {
        let directory = TempDir::new()?;
        let store = LocalStore::new(directory.path().to_path_buf()).await?;
        let upload_id = uuid::Uuid::new_v4();
        let content = b"chunk-data";
        let digest = hex::encode(Sha256::digest(content));
        let mut temp = store.create_temp().await?;
        temp.file.write_all(content).await?;
        store.persist_chunk(upload_id, 0, temp).await?;
        store
            .verify_chunk(upload_id, 0, &digest, content.len() as u64)
            .await?;
        assert!(store.upload_chunk_path(upload_id, -1).is_err());
        store.remove_upload(upload_id).await?;
        assert!(
            store
                .verify_chunk(upload_id, 0, &digest, content.len() as u64)
                .await
                .is_err()
        );
        Ok(())
    }

    #[tokio::test]
    async fn temporary_blob_is_removed_on_drop() -> Result<(), Box<dyn std::error::Error>> {
        let directory = TempDir::new()?;
        let store = LocalStore::new(directory.path().to_path_buf()).await?;
        let temp = store.create_temp().await?;
        let path = temp.path.clone();
        assert!(path.exists());
        drop(temp);
        assert!(!path.exists());
        Ok(())
    }

    #[tokio::test]
    async fn detects_corrupt_content() -> Result<(), Box<dyn std::error::Error>> {
        let directory = TempDir::new()?;
        let path = directory.path().join("blob");
        tokio::fs::write(&path, b"actual").await?;
        let expected = hex::encode(Sha256::digest(b"different"));
        assert!(verify_blob(&path, &expected, 9).await.is_err());
        let actual_hash = hex::encode(Sha256::digest(b"actual"));
        assert!(verify_blob(&path, &actual_hash, 1).await.is_err());
        assert!(verify_blob(&path, &expected, 6).await.is_err());
        assert!(verify_blob(&path, &actual_hash, 6).await.is_ok());
        Ok(())
    }

    #[test]
    fn validates_hash_before_constructing_paths() {
        assert!(validate_sha256(&"a".repeat(64)).is_ok());
        assert!(validate_sha256(&"A".repeat(64)).is_err());
        assert!(validate_sha256("../../etc/passwd").is_err());
        assert!(validate_sha256(&"g".repeat(64)).is_err());
    }
}
