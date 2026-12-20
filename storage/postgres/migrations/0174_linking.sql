-- Linking proposals (lina#1845). After an intake, `lina-core keep channels` proposes pairs of accounts that may be one
-- person on one linking to-do of the person's, and `lina-core roster answer` and `lina-core roster split` take what
-- the person says. Private data: lina_app is granted nothing here.

-- The pairs of the one open linking to-do and nothing else. n is the pair's number on the to-do. evidence is an object
-- with any of the keys phone, mail and name, each the value the two accounts share. An answered pair's row is
-- deleted, so no row records a merge.
CREATE TABLE roster.proposals (
    n integer PRIMARY KEY CHECK (n BETWEEN 1 AND 20),
    account_a bigint NOT NULL REFERENCES channel.accounts ON DELETE CASCADE,
    account_b bigint NOT NULL REFERENCES channel.accounts ON DELETE CASCADE,
    evidence jsonb NOT NULL CHECK (evidence <> '{}'),
    CHECK (account_a < account_b),
    UNIQUE (account_a, account_b)
);

-- What the person said of a pair that is not a link. A 'different' pair is never proposed again. A 'later' pair, the
-- answer "not now", may be, after every pair that was never asked, the longest-ago first.
CREATE TABLE roster.answers (
    account_a bigint NOT NULL REFERENCES channel.accounts ON DELETE CASCADE,
    account_b bigint NOT NULL REFERENCES channel.accounts ON DELETE CASCADE,
    answer text NOT NULL CHECK (answer IN ('different', 'later')),
    at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (account_a, account_b),
    CHECK (account_a < account_b)
);

-- Proposing reads the newest message and the messages of the recent window, on a table of millions of rows.
CREATE INDEX messages_ts ON channel.messages (ts);

-- A person the answer the same person joined into another: the id it had, and the person that took its links. A page
-- marked `roster:<n>` for the joined person names the kept one, whenever its row is written. The row goes with the
-- kept person, so a split that ends that person leaves nothing of the join.
CREATE TABLE roster.joined (
    person_id bigint PRIMARY KEY,
    kept bigint NOT NULL REFERENCES roster.people (person_id) ON DELETE CASCADE
);

-- As in 0172, and `roster:<n>` of a joined person names the person that kept its links.
CREATE OR REPLACE FUNCTION roster.person_of(mark text) RETURNS bigint
    LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp
BEGIN ATOMIC
    WITH named AS (
        SELECT CASE
            WHEN person_of.mark = 'owner' THEN (SELECT o.person_id FROM roster.people AS o WHERE o.owner)
            WHEN person_of.mark ~ '^roster:[1-9][0-9]{0,17}$' THEN substr(person_of.mark, 8)::bigint
        END AS id
    )
    SELECT p.person_id FROM named
    JOIN roster.people AS p
        ON p.person_id = coalesce((SELECT j.kept FROM roster.joined AS j WHERE j.person_id = named.id), named.id);
END;
