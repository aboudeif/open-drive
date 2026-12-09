-- 0022_user_locale_theme: typed locale/theme columns (Phase 1, item 1.2;
-- decision D-05: settings + account live in ONE database per deployment,
-- so locale/theme are stored server-side per user and follow the user on
-- any device connected to the same deployment).
--
-- The legacy `language` key inside the opaque `users.settings` JSON is no
-- longer the source of truth: the typed settings endpoints
-- (`GET/PATCH /api/v1/settings`, `GET/PATCH /api/v1/me`) read and write
-- these columns. The JSON blob itself is untouched by this migration (the
-- legacy `/v1/users/me` surface keeps reading it).
ALTER TABLE users ADD COLUMN locale TEXT NOT NULL DEFAULT 'en'
    CHECK (locale IN ('en', 'ar', 'fr', 'es', 'de', 'pt', 'tr', 'ru', 'hi'));
ALTER TABLE users ADD COLUMN theme TEXT NOT NULL DEFAULT 'light'
    CHECK (theme IN ('light', 'dark', 'system'));

-- Backfill locale from the legacy settings blob where it already holds a
-- supported code, so users who set a language through `/v1/users/me`
-- keep it. Rows with no (or an unsupported) stored language keep the
-- 'en' default. Theme was never sent to the server, so there is nothing
-- to backfill for it.
UPDATE users SET locale = json_extract(settings, '$.language')
    WHERE json_extract(settings, '$.language')
        IN ('en', 'ar', 'fr', 'es', 'de', 'pt', 'tr', 'ru', 'hi');
