-- People (or rows) a plan found, looked up and did not keep because they
-- lacked one of its must-haves (cmd/src/require.rs). Remembered so the next
-- run neither pays to look them up again nor is handed them by the search.
CREATE TABLE IF NOT EXISTS public.turned_away (
	plan_id         bigint NOT NULL,
	source_key      text NOT NULL,
	-- Who it was, in words, for the search's "already checked" list. Scraped:
	-- sanitised before it is ever replayed into a prompt.
	label           text NOT NULL DEFAULT '',
	reason          text NOT NULL DEFAULT '',
	-- The plan's must-haves when it was turned away. A row counts only while
	-- the plan still asks for the same thing, so loosening the must-haves
	-- lets these people back without anything having to be cleared.
	require_contact text NOT NULL DEFAULT '',
	turned_away_at  timestamptz NOT NULL DEFAULT now(),
	PRIMARY KEY (plan_id, source_key),
	FOREIGN KEY (plan_id) REFERENCES public.plan(plan_id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS turned_away_recent_idx ON public.turned_away (plan_id, turned_away_at DESC);
-- The row as it stood when it was turned away, looked-up details and all
-- (with the search variables it was found under, like a saved candidate).
-- A plan whose must-haves are changed afterwards holds these rows against
-- the new ones in code (pipeline::recheck_turned_away): the ones that now
-- pass become results without a search or a lookup being paid for again.
-- NULL on rows from before this, which cannot be rechecked.
ALTER TABLE public.turned_away ADD COLUMN IF NOT EXISTS row_json jsonb;
