-- Replace stylized LEGO with proper title Lego
UPDATE systems
SET archives_dirty = TRUE
WHERE code IN (
    SELECT d.system_code
    FROM discs d
    WHERE d.title LIKE '%LEGO%'
);

UPDATE discs
SET title = replace(title, 'LEGO', 'Lego')
WHERE title LIKE '%LEGO%';

UPDATE discs
SET edition = (
    SELECT array_agg(replace(e.value, 'LEGO', 'Lego') ORDER BY e.ord)
    FROM unnest(discs.edition) WITH ORDINALITY AS e(value, ord)
)
WHERE EXISTS (
    SELECT 1
    FROM unnest(discs.edition) AS e(value)
    WHERE e.value LIKE '%LEGO%'
);

-- When has_main_exe is TRUE, exe_date field label is "EXE Date"
-- When has_main_exe is FALSE, it is "Latest File Date"
ALTER TABLE systems ADD COLUMN has_main_exe BOOLEAN NOT NULL DEFAULT FALSE;

UPDATE systems
SET has_main_exe = TRUE
WHERE has_exe_date;

-- PC and MAC get "Latest File Date"
UPDATE systems
SET has_exe_date = TRUE
WHERE code IN ('PC', 'MAC');
