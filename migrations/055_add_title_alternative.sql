ALTER TABLE discs
    ADD COLUMN IF NOT EXISTS title_alternative VARCHAR(512);

UPDATE discs
SET title_alternative = left(
        btrim(substring(comments FROM '(?:^|\n)\[T:ALT\][ \t]*([^\r\n]*)')),
        512
    ),
    comments = regexp_replace(
        comments,
        '(^|\n)\[T:ALT\][^\n]*(\n|$)',
        E'\\1'
    )
WHERE title_alternative IS NULL
  AND substring(comments FROM '(?:^|\n)\[T:ALT\][ \t]*([^\r\n]*)') ~ '^[^\s]'
  AND substring(comments FROM '(?:^|\n)\[T:ALT\][ \t]*([^\r\n]*)') !~ '[(),]';

CREATE INDEX IF NOT EXISTS idx_discs_title_alternative_fold_trgm
ON discs USING GIN (public.search_fold(title_alternative) gin_trgm_ops);
