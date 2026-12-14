create table if not exists devices(
    id UUID PRIMARY KEY,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    last_seen_at TIMESTAMPTZ,
    ip_address INET,
    platform VARCHAR(20),
    revoked BOOLEAN NOT NULL DEFAULT FALSE,
    token_hash BYTEA
)