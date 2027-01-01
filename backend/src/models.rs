use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::{
    config::NodeRole,
    error::{AppError, AppResult},
};

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct FileEntry {
    pub id: Uuid,
    pub name: String,
    pub size_bytes: i64,
    pub sha256: String,
    pub mime_type: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UploadEventPayload {
    pub file: FileEntry,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteEventPayload {
    pub deleted_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EventType {
    Upload,
    Delete,
}

impl EventType {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Upload => "upload",
            Self::Delete => "delete",
        }
    }

    /// Parses an event type stored in `PostgreSQL` or received over HTTP.
    ///
    /// # Errors
    /// Returns an error for an unknown event type.
    pub fn parse(value: &str) -> AppResult<Self> {
        match value {
            "upload" => Ok(Self::Upload),
            "delete" => Ok(Self::Delete),
            _ => Err(AppError::Internal(
                "unknown replication event type".to_owned(),
            )),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct ReplicationEvent {
    pub seq: i64,
    pub event_type: String,
    pub file_id: Uuid,
    pub payload: serde_json::Value,
    pub payload_hash: String,
    pub created_at: DateTime<Utc>,
}

impl ReplicationEvent {
    /// Builds a signed-hash upload event for a file.
    ///
    /// # Errors
    /// Returns an error if event payload serialization fails.
    pub fn upload(seq: i64, file: &FileEntry) -> AppResult<Self> {
        let payload = serde_json::to_value(UploadEventPayload { file: file.clone() })?;
        Self::new(seq, EventType::Upload, file.id, payload)
    }

    /// Builds a deletion tombstone event.
    ///
    /// # Errors
    /// Returns an error if event payload serialization fails.
    pub fn delete(seq: i64, file_id: Uuid, deleted_at: DateTime<Utc>) -> AppResult<Self> {
        let payload = serde_json::to_value(DeleteEventPayload { deleted_at })?;
        Self::new(seq, EventType::Delete, file_id, payload)
    }

    fn new(
        seq: i64,
        event_type: EventType,
        file_id: Uuid,
        payload: serde_json::Value,
    ) -> AppResult<Self> {
        let payload_hash = compute_event_hash(seq, event_type, file_id, &payload)?;
        Ok(Self {
            seq,
            event_type: event_type.as_str().to_owned(),
            file_id,
            payload,
            payload_hash,
            created_at: Utc::now(),
        })
    }

    /// Verifies the event sequence, type, file ID and payload digest.
    ///
    /// # Errors
    /// Returns an error when the event type or digest is invalid.
    pub fn verify_hash(&self) -> AppResult<()> {
        let actual = compute_event_hash(
            self.seq,
            EventType::parse(&self.event_type)?,
            self.file_id,
            &self.payload,
        )?;
        if actual != self.payload_hash {
            return Err(AppError::Conflict(
                "replication event hash mismatch".to_owned(),
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Serialize)]
struct EventDigest<'a> {
    seq: i64,
    #[serde(rename = "event_type")]
    event_type: EventType,
    #[serde(rename = "file_id")]
    file_id: Uuid,
    payload: &'a serde_json::Value,
}

fn compute_event_hash(
    seq: i64,
    event_type: EventType,
    file_id: Uuid,
    payload: &serde_json::Value,
) -> AppResult<String> {
    let digest = EventDigest {
        seq,
        event_type,
        file_id,
        payload,
    };
    Ok(hex::encode(Sha256::digest(serde_json::to_vec(&digest)?)))
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct NodeState {
    pub cluster_id: Uuid,
    pub epoch: i64,
    pub role: String,
    pub next_seq: i64,
    pub applied_seq: i64,
    pub reported_primary_seq: i64,
    pub last_sync_at: Option<DateTime<Utc>>,
    pub last_error: Option<String>,
}

impl NodeState {
    /// Returns the strongly typed persisted node role.
    ///
    /// # Errors
    /// Returns an error if the database contains an unknown role.
    pub fn role(&self) -> AppResult<NodeRole> {
        self.role
            .parse()
            .map_err(|_| AppError::Internal("invalid role stored in node_state".to_owned()))
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileListResponse {
    pub files: Vec<FileEntry>,
    pub next_cursor: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file() -> FileEntry {
        FileEntry {
            id: Uuid::nil(),
            name: "document.txt".to_owned(),
            size_bytes: 4,
            sha256: "a".repeat(64),
            mime_type: "text/plain".to_owned(),
            created_at: Utc::now(),
        }
    }

    #[test]
    fn event_hash_detects_tampering() -> Result<(), Box<dyn std::error::Error>> {
        let mut event = ReplicationEvent::upload(1, &file())?;
        event.verify_hash()?;
        event.payload["file"]["name"] = serde_json::Value::String("changed".to_owned());
        assert!(event.verify_hash().is_err());
        Ok(())
    }

    #[test]
    fn delete_event_round_trip() -> Result<(), Box<dyn std::error::Error>> {
        let event = ReplicationEvent::delete(2, Uuid::nil(), Utc::now())?;
        event.verify_hash()?;
        assert_eq!(EventType::parse(&event.event_type)?, EventType::Delete);
        assert!(EventType::parse("invalid").is_err());
        Ok(())
    }
}
