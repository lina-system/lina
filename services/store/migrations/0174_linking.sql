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
