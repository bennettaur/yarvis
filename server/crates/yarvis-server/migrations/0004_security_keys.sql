-- Hardware security keys (WebAuthn credentials) that sign approvals. A
-- credential works only for the RP ID, the host, it was registered on.
CREATE TABLE security_keys (
    id             TEXT PRIMARY KEY,
    name           TEXT NOT NULL,
    credential_id  BYTEA NOT NULL UNIQUE,
    public_key     BYTEA NOT NULL,
    rp_id          TEXT NOT NULL,
    vendor         TEXT NOT NULL,
    aaguid         TEXT NOT NULL,
    sign_count     BIGINT NOT NULL,
    created_by     TEXT,
    created_at     BIGINT NOT NULL,
    last_used_at   BIGINT,
    revoked_at     BIGINT
);

-- Each challenge is good for one ceremony, once, until it expires.
CREATE TABLE security_key_challenges (
    id          TEXT PRIMARY KEY,
    purpose     TEXT NOT NULL CHECK (purpose IN ('register', 'sign')),
    challenge   BYTEA NOT NULL,
    rp_id       TEXT NOT NULL,
    origin      TEXT NOT NULL,
    device_id   TEXT NOT NULL,
    expires_at  BIGINT NOT NULL
);
