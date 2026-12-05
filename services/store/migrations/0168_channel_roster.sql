-- Channel messages and the people roster (lina#1468). `lina-core keep channels` takes a channel export into
-- channel; roster holds the people the person confirmed, each linked to their accounts only by that confirmation.
-- Private data: lina_app is granted nothing here. Nothing reads it yet; the part that searches it adds its own grant.

CREATE SCHEMA channel;
CREATE SCHEMA roster;

-- Every account seen on a channel, the person's own included. key is its id on that channel, name the name it has
-- there. phone and mail are evidence for a later linking proposal and link nothing.
CREATE TABLE channel.accounts (
    account_id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    channel text NOT NULL CHECK (length(channel) > 0),
    key text NOT NULL CHECK (length(key) > 0),
    name text,
    phone text,
    mail text,
    UNIQUE (channel, key)
);

-- account_id is the person's own account the room is read through. It is the one place that says which accounts are
-- the person's own; there is no "own" flag.
CREATE TABLE channel.rooms (
    room_id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    account_id bigint NOT NULL REFERENCES channel.accounts ON DELETE CASCADE,
    key text NOT NULL CHECK (length(key) > 0),
    name text,
    UNIQUE (account_id, key)
);

-- A message is stored once by its channel, account, room and own id. attachments is an array of {name, kind} and
-- nothing else of an attachment.
CREATE TABLE channel.messages (
    message_id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    room_id bigint NOT NULL REFERENCES channel.rooms ON DELETE CASCADE,
    key text NOT NULL CHECK (length(key) > 0),
    sender bigint NOT NULL REFERENCES channel.accounts ON DELETE CASCADE,
    ts timestamptz NOT NULL,
    text text NOT NULL,
    attachments jsonb NOT NULL DEFAULT '[]',
    UNIQUE (room_id, key)
);

-- The person using LINA is the one owner row; their name stays in work.person, so it is NULL here. Every other row
-- has the name the person confirmed.
CREATE TABLE roster.people (
    person_id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    name text CHECK (name IS NULL OR length(name) > 0),
    owner boolean NOT NULL DEFAULT false,
    CHECK (owner = (name IS NULL))
);
CREATE UNIQUE INDEX people_one_owner ON roster.people (owner) WHERE owner;
INSERT INTO roster.people (owner) VALUES (true);

-- One row for each account the person confirmed as a person. Intake never writes here. The person's own accounts are
-- not links: they are the accounts rooms are read through.
CREATE TABLE roster.links (
    account_id bigint PRIMARY KEY REFERENCES channel.accounts ON DELETE CASCADE,
    person_id bigint NOT NULL REFERENCES roster.people ON DELETE CASCADE,
    confirmed_at timestamptz NOT NULL DEFAULT now()
);
