UPDATE discs
SET contents = replace(contents, '[T:GF]', '[T:V]')
WHERE contents LIKE '%[T:GF]%';
