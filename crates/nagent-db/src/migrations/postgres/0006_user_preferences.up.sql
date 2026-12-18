-- 0006_user_preferences.up.sql — per-user UI preferences.
--
-- Several Discussion-mode opt-ins ("share my location with the LLM",
-- "forward the browser timezone to the LLM") were previously stored
-- in `localStorage`, keyed under `nagent.chat.*`. That meant the
-- toggle did not survive a browser switch, a private-browsing
-- session, or a profile reset — and worse, a user who opted in on
-- one device kept getting the location block on every other device
-- they happened to share the laptop with. This migration hoists
-- those flags into the auth DB so the same user gets the same
-- behaviour regardless of where they log in.
--
-- Storage layout (one row per user):
--   user_id                    UUID PRIMARY KEY REFERENCES users(id)
--                              ON DELETE CASCADE — preferences are
--                              strictly scoped to a single account;
--                              deleting the account wipes its row.
--   share_location_enabled     BOOLEAN NOT NULL DEFAULT false — mirrors
--                              the previous LOCATION_ENABLED_KEY
--                              localStorage flag.
--   share_timezone_enabled     BOOLEAN NOT NULL DEFAULT false — mirrors
--                              the previous TIMEZONE_ENABLED_KEY
--                              localStorage flag.
--   updated_at                 TIMESTAMPTZ NOT NULL DEFAULT NOW()
--                              — last write time, surfaced by the GET
--                              handler so the UI can tell the user when
--                              the choice was last changed (useful for
--                              audit + to detect a stale UI cache).
--
-- The flags are native BOOLEAN on postgres; sqlite keeps INTEGER 0/1
-- and its repository decodes with the `!= 0` convention.
--
-- No additional indexes needed: lookups are always by `user_id`, the
-- primary key.

CREATE TABLE user_preferences (
    user_id UUID PRIMARY KEY
                               REFERENCES users(id) ON DELETE CASCADE,
    share_location_enabled BOOLEAN NOT NULL DEFAULT false,
    share_timezone_enabled BOOLEAN NOT NULL DEFAULT false,
    updated_at TIMESTAMPTZ    NOT NULL DEFAULT NOW()
);