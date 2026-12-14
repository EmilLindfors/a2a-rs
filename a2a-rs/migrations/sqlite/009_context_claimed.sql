-- v0.12.0 Migration: a context the agent opened, which nobody has claimed yet.
--
-- `contexts.owner` could say two things — a principal, or NULL for a context
-- opened by an anonymous caller and so open to everyone. A turn the agent
-- starts on its own serves no caller, and recording it either way is wrong:
-- as an owner it would lock the agent's clients out, and as NULL it would open
-- the context to every principal for good. `claimed = 0` is the third answer:
-- the row exists (a digest needs it to refer to, and retention measures from
-- it), and the next caller that is not the agent claims it.
--
-- Every row already here was written by a claim, so the default marks it so.
-- An agent turn recorded before this column existed is indistinguishable from
-- an anonymous caller's and stays open; `AsyncContextOwnership::claim_context`
-- is how an agent closes one.
--
-- Kept in its own file because SQLite cannot express ADD COLUMN idempotently;
-- see `run_base_migrations`, which tolerates the duplicate-column error.

ALTER TABLE contexts ADD COLUMN claimed INTEGER NOT NULL DEFAULT 1;
