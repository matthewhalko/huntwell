-- An operator's sign-in to the admin console, kept here so that deploying or
-- restarting the admin does not sign everyone out (it was a map in memory).
-- Only the SHA-256 of the cookie's token is stored: a copy of this table signs
-- nobody in. Not tenant data.
CREATE TABLE IF NOT EXISTS public.admin_session (
	token_hash  varchar(64) NOT NULL,
	email       varchar(320) NOT NULL,
	created_at  timestamptz NOT NULL DEFAULT now(),
	-- As long as the cookie lives (`admin::api::SESSION_HOURS`).
	expires_at  timestamptz NOT NULL,
	PRIMARY KEY (token_hash)
);
CREATE INDEX IF NOT EXISTS admin_session_expires_idx ON public.admin_session (expires_at);
