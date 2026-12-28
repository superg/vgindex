UPDATE systems
SET has_internal_serial = TRUE,
    archives_dirty = TRUE
WHERE code IN ('XBOX', 'XBOX360');

UPDATE discs
SET internal_serial = NULLIF(array_to_string(serial, ', '), ''),
    serial = '{}'
WHERE system_code IN ('XBOX', 'XBOX360')
  AND cardinality(serial) > 0;

CREATE INDEX idx_discs_active_sort_internal_serial
ON discs (LOWER(internal_serial), display_title_sort_key, id)
WHERE status <> 'Disabled';
