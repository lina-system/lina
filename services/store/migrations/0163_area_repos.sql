-- An area's repository stays named after the last goal leaves it (lina#1548). Removal, backup and the
-- forge move read this, so a repository's history is not dropped while a goal's files may still be there.
CREATE TABLE work.area_repos (
    area text PRIMARY KEY CHECK (area <> '' AND area <> 'inbox' AND area <> 'brain')
);
INSERT INTO work.area_repos (area)
SELECT DISTINCT area FROM work.goals WHERE area IS NOT NULL AND area NOT IN ('inbox', 'brain')
UNION
SELECT DISTINCT repo FROM work.artifacts
WHERE repo IS NOT NULL AND repo NOT IN ('inbox', 'brain');
GRANT SELECT, INSERT ON work.area_repos TO lina_app;
