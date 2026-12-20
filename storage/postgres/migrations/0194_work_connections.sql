-- What the core last found when it read each item of the secrets vault (lina#1903, docs/design/secrets.md "What is
-- recorded"): one row for each item, replaced by the item's next real read, so a screen can say which connections
-- work and, for one that does not, the error the read gave. `error` is NULL when the read worked. Titles, times and
-- error lines only: no value, no hash of a value and no length of a value, since a hash of a short value can be
-- searched and a length narrows a guess.
CREATE TABLE work.connections (
    vault text NOT NULL CHECK (vault <> ''),
    title text NOT NULL CHECK (title <> ''),
    read_at timestamptz NOT NULL DEFAULT now(),
    error text CHECK (error <> ''),
    PRIMARY KEY (vault, title)
);
GRANT SELECT, INSERT, UPDATE ON work.connections TO lina_app;
