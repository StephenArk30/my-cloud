CREATE TABLE upload_sessions (
    id UUID PRIMARY KEY,
    user_id UUID NOT NULL REFERENCES admin_users(id) ON DELETE CASCADE,
    name TEXT NOT NULL CHECK (length(name) BETWEEN 1 AND 1024),
    mime_type TEXT NOT NULL CHECK (length(mime_type) BETWEEN 1 AND 255),
    size_bytes BIGINT NOT NULL CHECK (size_bytes >= 0),
    expected_sha256 CHAR(64) NOT NULL CHECK (expected_sha256 ~ '^[0-9a-f]{64}$'),
    status TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'completed', 'expired')),
    result_file_id UUID UNIQUE REFERENCES files(id),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    expires_at TIMESTAMPTZ NOT NULL,
    completed_at TIMESTAMPTZ,
    cleaned_at TIMESTAMPTZ,
    CHECK (expires_at > created_at),
    CHECK ((status = 'completed') = (result_file_id IS NOT NULL)),
    CHECK ((status = 'completed') = (completed_at IS NOT NULL))
);

CREATE INDEX upload_sessions_expiry_idx ON upload_sessions(expires_at) WHERE status = 'active';
CREATE INDEX upload_sessions_cleanup_idx ON upload_sessions(cleaned_at)
    WHERE cleaned_at IS NULL AND status IN ('completed', 'expired');

CREATE TABLE upload_chunks (
    upload_id UUID NOT NULL REFERENCES upload_sessions(id) ON DELETE CASCADE,
    chunk_offset BIGINT NOT NULL CHECK (chunk_offset >= 0),
    chunk_size BIGINT NOT NULL CHECK (chunk_size BETWEEN 1 AND 8388608),
    chunk_sha256 CHAR(64) NOT NULL CHECK (chunk_sha256 ~ '^[0-9a-f]{64}$'),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (upload_id, chunk_offset),
    CHECK (chunk_offset <= 9223372036854775807 - chunk_size)
);

CREATE TABLE download_tickets (
    id UUID PRIMARY KEY,
    token_hash CHAR(64) NOT NULL UNIQUE CHECK (token_hash ~ '^[0-9a-f]{64}$'),
    file_id UUID NOT NULL REFERENCES files(id) ON DELETE CASCADE,
    user_id UUID NOT NULL REFERENCES admin_users(id) ON DELETE CASCADE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    expires_at TIMESTAMPTZ NOT NULL,
    CHECK (expires_at > created_at)
);

CREATE INDEX download_tickets_user_idx ON download_tickets(user_id);
CREATE INDEX download_tickets_expiry_idx ON download_tickets(expires_at);
