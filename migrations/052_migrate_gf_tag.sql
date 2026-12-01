UPDATE discs
SET comments = replace(comments, '[T:GF]', '[T:V]')
WHERE comments LIKE '%[T:GF]%';
