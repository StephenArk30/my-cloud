CREATE TABLE admin_users (
    id UUID PRIMARY KEY,
    username TEXT NOT NULL UNIQUE CHECK (length(username) BETWEEN 1 AND 128),
    password_hash TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE sessions (
    id UUID PRIMARY KEY,
    token_hash CHAR(64) NOT NULL UNIQUE CHECK (token_hash ~ '^[0-9a-f]{64}$'),
    user_id UUID NOT NULL REFERENCES admin_users(id) ON DELETE CASCADE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    expires_at TIMESTAMPTZ NOT NULL
);
CREATE INDEX sessions_expires_at_idx ON sessions(expires_at);

CREATE TABLE files (
    id UUID PRIMARY KEY,
    name TEXT NOT NULL CHECK (length(name) BETWEEN 1 AND 1024),
    size_bytes BIGINT NOT NULL CHECK (size_bytes >= 0),
    sha256 CHAR(64) NOT NULL CHECK (sha256 ~ '^[0-9a-f]{64}$'),
    mime_type TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('active', 'deleted')),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    deleted_at TIMESTAMPTZ
);
CREATE INDEX files_active_created_idx ON files(created_at DESC, id DESC) WHERE status = 'active';

CREATE TABLE replication_events (
    seq BIGINT PRIMARY KEY CHECK (seq > 0),
    event_type TEXT NOT NULL CHECK (event_type IN ('upload', 'delete')),
    file_id UUID NOT NULL REFERENCES files(id),
    payload JSONB NOT NULL,
    payload_hash CHAR(64) NOT NULL CHECK (payload_hash ~ '^[0-9a-f]{64}$'),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE node_state (
    singleton BOOLEAN PRIMARY KEY DEFAULT true CHECK (singleton),
    cluster_id UUID NOT NULL,
    epoch BIGINT NOT NULL CHECK (epoch >= 1),
    role TEXT NOT NULL CHECK (role IN ('primary', 'replica')),
    next_seq BIGINT NOT NULL CHECK (next_seq >= 1),
    applied_seq BIGINT NOT NULL DEFAULT 0 CHECK (applied_seq >= 0),
    reported_primary_seq BIGINT NOT NULL DEFAULT 0 CHECK (reported_primary_seq >= 0),
    last_sync_at TIMESTAMPTZ,
    last_error TEXT,
    CHECK (applied_seq < next_seq)
);
