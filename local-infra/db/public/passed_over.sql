-- Sites a plan's search opened and returned no result from: a firm it looked
-- at and found did not qualify (pipeline.rs, `passed_over`). Nothing else
-- records that verdict: the trail holds only the page's address, and the
-- firm is not stored, so the next call opened the same firm again (run 127
-- opened one firm's site in all three of its searches and never returned it).
-- A directory or register lands here too; the prompt says so, and nothing
-- refuses a page because of this table.
CREATE TABLE IF NOT EXISTS public.passed_over (
	plan_id     bigint NOT NULL,
	-- Bare host, no "www.", host-shaped characters only.
	host        text NOT NULL,
	-- As on `candidate`: an edited plan may judge the same firm differently.
	plan_shape  varchar(40) NOT NULL DEFAULT '',
	passed_at   timestamptz NOT NULL DEFAULT now(),
	PRIMARY KEY (plan_id, host),
	FOREIGN KEY (plan_id) REFERENCES public.plan(plan_id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS passed_over_recent_idx ON public.passed_over (plan_id, passed_at DESC);
