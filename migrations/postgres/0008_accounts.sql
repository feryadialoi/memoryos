-- People, their sessions and devices (docs/adr/0010-accounts.md). Additive.
-- memoryos_app, the role that serves memory, gets no rights on these tables.

CREATE TABLE users (
    id           uuid PRIMARY KEY,
    email        text NOT NULL,
    display_name text NOT NULL,
    created_at   timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE external_identities (
    provider   text NOT NULL,
    subject    text NOT NULL,
    user_id    uuid NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (provider, subject)
);
CREATE INDEX external_identities_user_idx ON external_identities (user_id);

CREATE TABLE browser_sessions (
    id           uuid PRIMARY KEY,
    user_id      uuid NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    token_hash   text NOT NULL UNIQUE,
    user_agent   text,
    created_at   timestamptz NOT NULL DEFAULT now(),
    last_used_at timestamptz NOT NULL DEFAULT now(),
    expires_at   timestamptz NOT NULL
);
CREATE INDEX browser_sessions_user_idx ON browser_sessions (user_id);

-- A sign-in between leaving for the provider and coming back. The browser holds the reference.
CREATE TABLE oauth_states (
    reference_hash text PRIMARY KEY,
    state          text NOT NULL,
    pkce_verifier  text NOT NULL,
    nonce          text NOT NULL,
    return_to      text NOT NULL,
    expires_at     timestamptz NOT NULL
);
CREATE INDEX oauth_states_expires_idx ON oauth_states (expires_at);

-- `memoryos login` between the approval in the browser and the program collecting its keys.
CREATE TABLE cli_login_codes (
    code_hash      text PRIMARY KEY,
    user_id        uuid NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    device_name    text NOT NULL,
    code_challenge text NOT NULL,
    expires_at     timestamptz NOT NULL
);
CREATE INDEX cli_login_codes_expires_idx ON cli_login_codes (expires_at);

-- device_id groups the keys one `memoryos login` created.
ALTER TABLE api_keys
    ADD COLUMN user_id      uuid REFERENCES users (id) ON DELETE CASCADE,
    ADD COLUMN device_id    uuid,
    ADD COLUMN last_used_at timestamptz;
CREATE INDEX api_keys_user_idx ON api_keys (user_id) WHERE user_id IS NOT NULL;

-- Deleting an account removes its audit rows, which memoryos_app may not do. The table owner does,
-- also when it is not a superuser. memoryos_app stays subject to the policy.
ALTER TABLE audit_events NO FORCE ROW LEVEL SECURITY;
