-- Teams, their members and invites (docs/adr/0012-teams.md). Additive.
-- memoryos_app, the role that serves memory, gets no rights on these tables.

CREATE TABLE teams (
    id         uuid PRIMARY KEY,
    slug       text NOT NULL UNIQUE,
    name       text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE team_members (
    team_id   uuid NOT NULL REFERENCES teams (id) ON DELETE CASCADE,
    user_id   uuid NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    role      text NOT NULL CHECK (role IN ('member', 'admin', 'owner')),
    joined_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (team_id, user_id)
);
CREATE INDEX team_members_user_idx ON team_members (user_id);

-- A used or withdrawn invite is deleted. One goes with the membership of the person who made it.
CREATE TABLE team_invites (
    id         uuid PRIMARY KEY,
    team_id    uuid NOT NULL,
    invited_by uuid NOT NULL,
    token_hash text NOT NULL UNIQUE,
    role       text NOT NULL CHECK (role IN ('member', 'admin')),
    created_at timestamptz NOT NULL DEFAULT now(),
    expires_at timestamptz NOT NULL,
    FOREIGN KEY (team_id, invited_by) REFERENCES team_members (team_id, user_id) ON DELETE CASCADE
);
CREATE INDEX team_invites_inviter_idx ON team_invites (team_id, invited_by);
