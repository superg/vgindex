UPDATE systems
SET has_internal_serial = TRUE,
    archives_dirty = TRUE
WHERE code IN ('XBOX', 'XBOX360');

UPDATE discs
SET internal_serial = NULLIF(serial[1], ''),
    serial = '{}'
WHERE system_code IN ('XBOX', 'XBOX360')
  AND cardinality(serial) = 1;

CREATE INDEX idx_discs_active_sort_internal_serial
ON discs (LOWER(internal_serial), display_title_sort_key, id)
WHERE status <> 'Disabled';

INSERT INTO disc_tags (disc_id, tag_id)
SELECT d.id, t.id
FROM discs AS d
JOIN tags AS t ON LOWER(t.name) = LOWER('Recordable Disc')
WHERE d.comments ILIKE '%NR Disc%'
   OR d.comments ILIKE '%RVT-R%'
   OR d.comments ILIKE '%CAT-R%'
ON CONFLICT DO NOTHING;
