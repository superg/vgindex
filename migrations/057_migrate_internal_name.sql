WITH internal_names_from_comments AS (
    SELECT
        d.id,
        NULLIF(btrim((regexp_match(d.comments, '(^|\n)(?:<b>)?Internal Name:?[\t ]*(?:</b>)?[\t ]*:?[ \t]*([^\n]*)', 'i'))[2], E' \t\r'), '') AS volume_label
    FROM discs AS d
    WHERE d.system_code IN ('GC', 'WII')
      AND NULLIF(btrim(d.volume_label), '') IS NULL
      AND d.comments ~* '(^|\n)(?:<b>)?Internal Name:?[\t ]*(?:</b>)?[\t ]*:?[ \t]*[^\n]*'
)
UPDATE discs AS d
SET volume_label = internal_names.volume_label,
    comments = NULLIF(btrim(regexp_replace(d.comments, '(^|\n)(?:<b>)?Internal Name:?[\t ]*(?:</b>)?[\t ]*:?[ \t]*[^\n]*(\n|$)', E'\\1', 'i'), E' \t\r\n'), '')
FROM internal_names_from_comments AS internal_names
WHERE d.id = internal_names.id
  AND internal_names.volume_label IS NOT NULL;
