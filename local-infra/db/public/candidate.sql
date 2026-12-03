-- Rows a run's search found and never got to: it met its target first, or
-- found more than it was asked for. Kept so the next run looks these up
-- before it pays to search again (pipeline.rs, `saved_candidates`).
CREATE TABLE IF NOT EXISTS public.candidate (
	plan_id     bigint NOT NULL,
	source_key  text NOT NULL,
	-- The row exactly as the search returned it.
	row_json    jsonb NOT NULL,
	-- A hash of what the plan searches for and collects. A row counts only
	-- while the plan is still the plan that found it, so an edited or rebuilt
	-- plan never looks up rows shaped for its old self.
	plan_shape  varchar(40) NOT NULL DEFAULT '',
	found_at    timestamptz NOT NULL DEFAULT now(),
	PRIMARY KEY (plan_id, source_key),
	FOREIGN KEY (plan_id) REFERENCES public.plan(plan_id) ON DELETE CASCADE
);
