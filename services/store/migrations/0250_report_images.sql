CREATE TABLE goals.report_images (
    report_id text NOT NULL,
    version integer NOT NULL,
    position integer NOT NULL CHECK (position >= 0),
    agent_id text NOT NULL,
    media text NOT NULL CHECK (media IN ('image/png', 'image/jpeg', 'image/gif', 'image/webp')),
    bytes bytea NOT NULL,
    PRIMARY KEY (report_id, version, position),
    FOREIGN KEY (report_id, version) REFERENCES goals.report_versions (report_id, version)
);

-- The foreign key alone can see versions hidden by row security.
CREATE POLICY report_image_version ON goals.report_images AS RESTRICTIVE FOR INSERT
    WITH CHECK (EXISTS (SELECT FROM goals.report_versions v
                        WHERE (v.report_id, v.version) = (report_images.report_id, report_images.version)));
GRANT SELECT, INSERT ON goals.report_images TO lina_app;

CREATE VIEW goals.report_item_images AS
SELECT report_id, version, r.newest, i.position, i.media, i.bytes
FROM goals.report_items r JOIN goals.report_images i USING (report_id, version)
WHERE public.lina_current_agent() IS NULL AND i.agent_id = r.agent;
GRANT SELECT ON goals.report_item_images TO lina_app;
