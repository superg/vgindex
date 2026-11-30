-- Add non-latin edition field
ALTER TABLE discs
    ADD COLUMN IF NOT EXISTS edition_foreign TEXT[] NOT NULL DEFAULT '{}';

-- Non-latin edition should match length of edition JSON array
UPDATE discs
SET edition_foreign = array_fill(''::TEXT, ARRAY[cardinality(edition)])
WHERE cardinality(edition_foreign) = 0
  AND cardinality(edition) > 0;

-- Move non-latin edition from comments when unambiguous
WITH editions_from_comments AS (
    SELECT
        d.id,
        (regexp_match(
            d.comments,
            '(^|\n)(?:<b>)?(?:Foreign )?Edition \(Non-Latin\):?[ \t]*(?:</b>)?[ \t]*:?[ \t]*([^\n]*)',
            'i'
        ))[2] AS edition_foreign
    FROM discs AS d
    WHERE cardinality(d.edition) = 1
      AND NULLIF(btrim(d.edition[1]), '') IS NOT NULL
      AND d.comments ~* '(^|\n)(?:<b>)?(?:Foreign )?Edition \(Non-Latin\):?[ \t]*(?:</b>)?[ \t]*:?[ \t]*[^\n]*'
      AND (
          SELECT COUNT(*)
          FROM regexp_matches(
              d.comments,
              '(^|\n)(?:<b>)?(?:Foreign )?Edition \(Non-Latin\):?[ \t]*(?:</b>)?[ \t]*:?[ \t]*[^\n]*',
              'ig'
          )
      ) = 1
)
UPDATE discs AS d
SET edition_foreign = ARRAY[COALESCE(btrim(editions.edition_foreign, E' \t\r'), '')],
    comments = NULLIF(
        btrim(
            regexp_replace(
                d.comments,
                '(^|\n)(?:<b>)?(?:Foreign )?Edition \(Non-Latin\):?[ \t]*(?:</b>)?[ \t]*:?[ \t]*[^\n]*(\n|$)',
                E'\\1',
                'i'
            ),
            E' \t\r\n'
        ),
        ''
    )
FROM editions_from_comments AS editions
WHERE d.id = editions.id;
