-- 0009_agents_act_for.sql
-- An agent may work for one user: it may then manage that user's set
-- reminders (never their settings). Removing either principal removes the
-- link. Lives in the policy database.

CREATE TABLE IF NOT EXISTS agent_owners (
    agent_id TEXT PRIMARY KEY,
    user_id TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_agent_owners_user
    ON agent_owners (user_id);
