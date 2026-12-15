ALTER TABLE discs
    ADD COLUMN IF NOT EXISTS title_stylized VARCHAR(512);

UPDATE discs
SET title_stylized = title_foreign,
    title_foreign = NULL
WHERE title_stylized IS NULL
  AND title_foreign IS NOT NULL
  AND btrim(title_foreign) <> ''
  AND title_foreign !~ '[^\u0001-\u024F\u1E00-\u1EFF\u2000-\u2BFF]';

CREATE INDEX IF NOT EXISTS idx_discs_title_stylized_fold_trgm
ON discs USING GIN (public.search_fold(title_stylized) gin_trgm_ops);
