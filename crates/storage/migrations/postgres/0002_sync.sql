-- SPDX-License-Identifier: AGPL-3.0-or-later
-- Solde schema, version 2 (PostgreSQL): bank connections, sync jobs,
-- schedules, and idempotent transaction ingestion.
--
-- Mirrored by ../sqlite/0002_sync.sql: keep both files in step, same tables,
-- columns, constraints and indexes (`cargo xtask schema-parity` checks it).
-- Ids are UUID (canonical text in SQLite); timestamps are TIMESTAMPTZ (fixed
-- width text in SQLite). Nothing here holds a credential in the clear: the
-- sealed columns carry opaque ciphertext produced by the sync engine's vault.

-- One bank login, owned by exactly one member. Only that member may complete
-- its 2FA; `sealed_credentials` and `sealed_session` are ciphertext.
CREATE TABLE bank_connections (
    id UUID PRIMARY KEY,
    household_id UUID NOT NULL REFERENCES households (id) ON DELETE CASCADE,
    owner_user_id UUID NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    connector_id TEXT NOT NULL,
    sealed_credentials TEXT NOT NULL,
    sealed_session TEXT,
    created_at TIMESTAMPTZ NOT NULL
);

CREATE INDEX bank_connections_household_idx ON bank_connections (household_id);
CREATE INDEX bank_connections_owner_idx ON bank_connections (owner_user_id);

-- One connection feeding one account, keyed by the bank's account id. The
-- authoritative flag marks the source that wins on conflicts; `state` holds
-- back a source whose account belongs to another member until they share it.
CREATE TABLE account_sources (
    id UUID PRIMARY KEY,
    account_id UUID NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
    connection_id UUID NOT NULL REFERENCES bank_connections (id) ON DELETE CASCADE,
    remote_account_id TEXT NOT NULL,
    authoritative BIGINT NOT NULL CHECK (authoritative IN (0, 1)),
    state TEXT NOT NULL CHECK (state IN ('active', 'pending_claim'))
);

CREATE UNIQUE INDEX account_sources_remote_key ON account_sources (connection_id, remote_account_id);
CREATE INDEX account_sources_account_idx ON account_sources (account_id);

-- Sync jobs: at most one active (queued, running or waiting for its owner)
-- per connection, enforced by a partial unique index below. A worker holds a
-- lease and a fencing token, so a stale worker can never finish a job another
-- one took over.
CREATE TABLE sync_jobs (
    id UUID PRIMARY KEY,
    connection_id UUID NOT NULL REFERENCES bank_connections (id) ON DELETE CASCADE,
    household_id UUID NOT NULL REFERENCES households (id) ON DELETE CASCADE,
    requested_by UUID REFERENCES users (id) ON DELETE SET NULL,
    trigger_kind TEXT NOT NULL CHECK (trigger_kind IN ('scheduled', 'mcp', 'user_interactive')),
    status TEXT NOT NULL CHECK (status IN ('queued', 'running', 'needs_user_action', 'succeeded', 'failed')),
    attempts BIGINT NOT NULL DEFAULT 0,
    worker TEXT,
    fencing_token BIGINT NOT NULL DEFAULT 0,
    lease_expires_at TIMESTAMPTZ,
    next_attempt_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL,
    finished_at TIMESTAMPTZ
);

CREATE UNIQUE INDEX sync_jobs_one_active_per_connection ON sync_jobs (connection_id) WHERE status IN ('queued', 'running', 'needs_user_action');
CREATE INDEX sync_jobs_connection_idx ON sync_jobs (connection_id, created_at);
CREATE INDEX sync_jobs_due_idx ON sync_jobs (status, next_attempt_at);

-- One schedule per connection (v1: a fixed interval, no cron).
CREATE TABLE sync_schedules (
    connection_id UUID PRIMARY KEY REFERENCES bank_connections (id) ON DELETE CASCADE,
    interval_seconds BIGINT NOT NULL CHECK (interval_seconds > 0),
    next_run_at TIMESTAMPTZ NOT NULL,
    enabled BIGINT NOT NULL CHECK (enabled IN (0, 1))
);

CREATE INDEX sync_schedules_due_idx ON sync_schedules (next_run_at);

-- Idempotent ingestion: the bank id plus the occurrence index identify a
-- booked transaction within its account. Pending rows the bank gives no id
-- keep both columns NULL and are replaced as a set instead.
ALTER TABLE transactions ADD COLUMN occurrence_index BIGINT;
-- Which connection imported the row. NULL for manual transactions, so a sync
-- never touches one.
ALTER TABLE transactions ADD COLUMN source_connection_id UUID REFERENCES bank_connections (id) ON DELETE SET NULL;

CREATE UNIQUE INDEX transactions_remote_key ON transactions (account_id, remote_id, occurrence_index) WHERE remote_id IS NOT NULL AND occurrence_index IS NOT NULL;
CREATE INDEX transactions_source_idx ON transactions (source_connection_id);
