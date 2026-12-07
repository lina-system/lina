//! `lina-core data report` (lina#104): the row count and a content hash of every table of every schema at one moment,
//! and, against an earlier report, whether everything that report recorded is still there and only additions
//! happened. It only reads.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs;
use std::ops::Add;
use std::path::Path;

use serde::{Deserialize, Serialize};
use tokio_postgres::{IsolationLevel, Transaction};

use crate::Error;

const VERSION: u32 = 1;

#[derive(Serialize, Deserialize)]
struct Report {
    version: u32,
    database: String,
    /// The store's clock, UTC.
    taken_at: String,
    server_version: String,
    /// Every transaction below this one had ended when the report was taken.
    boundary: Xid,
    tables: Vec<Table>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    compared: Option<Compared>,
}

#[derive(Serialize, Deserialize)]
struct Table {
    schema: String,
    table: String,
    /// Sorted by name: the order each row's text is hashed in.
    columns: Vec<String>,
    rows: i64,
    hash: Digest,
}

impl Table {
    fn name(&self) -> String {
        format!("{}.{}", self.schema, self.table)
    }

    fn key(&self) -> (&str, &str) {
        (&self.schema, &self.table)
    }

    fn part(&self) -> Part {
        Part {
            rows: self.rows,
            hash: self.hash,
        }
    }
}

/// The sum, per 64-bit half and modulo 2^64, of the md5 of each row's text. A sum, so the hash of a set of rows is the
/// hash of one part plus the hash of the rest, whatever the order.
#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(into = "String", try_from = "String")]
struct Digest {
    high: u64,
    low: u64,
}

impl Add for Digest {
    type Output = Self;

    fn add(self, other: Self) -> Self {
        Self {
            high: self.high.wrapping_add(other.high),
            low: self.low.wrapping_add(other.low),
        }
    }
}

impl From<Digest> for String {
    fn from(digest: Digest) -> Self {
        format!("{:016x}{:016x}", digest.high, digest.low)
    }
}

impl TryFrom<String> for Digest {
    type Error = String;

    fn try_from(hex: String) -> Result<Self, String> {
        let half = |part: Option<&str>| part.and_then(|part| u64::from_str_radix(part, 16).ok());
        match (hex.len(), half(hex.get(..16)), half(hex.get(16..))) {
            (32, Some(high), Some(low)) => Ok(Self { high, low }),
            _ => Err(format!("{hex} is not a hash of 32 hex digits")),
        }
    }
}

/// A transaction id with its epoch (`xid8`), written as a decimal string.
#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(into = "String", try_from = "String")]
struct Xid(i64);

impl From<Xid> for String {
    fn from(xid: Xid) -> Self {
        xid.0.to_string()
    }
}

impl TryFrom<String> for Xid {
    type Error = String;

    fn try_from(text: String) -> Result<Self, String> {
        text.parse()
            .map(Self)
            .map_err(|_| format!("{text} is not a transaction id"))
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Part {
    rows: i64,
    hash: Digest,
}

impl Add for Part {
    type Output = Self;

    fn add(self, other: Self) -> Self {
        Self {
            rows: self.rows + other.rows,
            hash: self.hash + other.hash,
        }
    }
}

/// A table's rows split at a boundary: the row versions written before it, and those written since.
#[derive(Clone, Copy, Default)]
struct Split {
    old: Part,
    added: Part,
}

enum Outcome {
    /// The before columns that are gone; none when the whole table is gone.
    Missing(Vec<String>),
    Same,
    AddedRows(i64),
    Changed {
        before: i64,
        now: i64,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum Verdict {
    #[serde(rename = "only additions")]
    OnlyAdditions,
    #[serde(rename = "changed")]
    Changed,
}

impl fmt::Display for Verdict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::OnlyAdditions => "only additions",
            Self::Changed => "changed",
        })
    }
}

#[derive(Serialize, Deserialize)]
struct Compared {
    before_taken_at: String,
    before_database: String,
    missing: Vec<Missing>,
    changed: Vec<Changed>,
    added_tables: Vec<String>,
    added_columns: Vec<Columns>,
    added_rows: Vec<Rows>,
    same: usize,
    verdict: Verdict,
}

#[derive(Serialize, Deserialize)]
struct Missing {
    table: String,
    /// Empty when the whole table is gone.
    columns: Vec<String>,
}

#[derive(Serialize, Deserialize)]
struct Changed {
    table: String,
    before_rows: i64,
    rows: i64,
}

#[derive(Serialize, Deserialize)]
struct Columns {
    table: String,
    columns: Vec<String>,
}

#[derive(Serialize, Deserialize)]
struct Rows {
    table: String,
    rows: i64,
}

/// Text output depends on these settings, so they are fixed: the same rows hash the same on any server and in any
/// session. An empty search_path writes every regclass and type name with its schema.
const SETTINGS: &str = "SET LOCAL TimeZone = 'UTC';
    SET LOCAL DateStyle = 'ISO';
    SET LOCAL IntervalStyle = 'postgres';
    SET LOCAL bytea_output = 'hex';
    SET LOCAL extra_float_digits = 1;
    SET LOCAL lc_monetary = 'C';
    SET LOCAL search_path = ''";

const HEADER: &str = "SELECT current_user::text,
        (SELECT rolsuper OR rolbypassrls FROM pg_catalog.pg_roles WHERE rolname = current_user),
        current_database()::text,
        to_char(now() AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'),
        current_setting('server_version'),
        pg_snapshot_xmin(pg_current_snapshot())::text::bigint";

const TABLES: &str = "SELECT n.nspname::text, c.relname::text,
        coalesce(array_agg(a.attname::text ORDER BY a.attname) FILTER (WHERE a.attname IS NOT NULL), '{}')
    FROM pg_catalog.pg_class c
    JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
    LEFT JOIN pg_catalog.pg_attribute a
        ON a.attrelid = c.oid AND a.attnum > 0 AND NOT a.attisdropped AND a.attgenerated = ''
    WHERE c.relkind = 'r'
        AND n.nspname NOT IN ('pg_catalog', 'information_schema')
        AND n.nspname NOT LIKE 'pg\\_toast%'
        AND n.nspname NOT LIKE 'pg\\_temp\\_%'
    GROUP BY n.nspname, c.relname
    ORDER BY n.nspname, c.relname";

fn quote(identifier: &str) -> String {
    format!("\"{}\"", identifier.replace('"', "\"\""))
}

/// The query that splits a table's rows at the boundary `$1`: per side, the count and the sums of the two halves of
/// each row's md5 over `columns` in their order. A row version is old when the transaction that wrote it is below the
/// boundary; its 32-bit `xmin` is widened against the snapshot's 64-bit xmax, and 0 to 2 are frozen or bootstrap ids.
fn scan_sql(schema: &str, table: &str, columns: &[String]) -> String {
    let row: Vec<String> = columns
        .iter()
        .map(|column| format!("t.{}", quote(column)))
        .collect();
    format!(
        "SELECT old, count(*),
            sum(('x' || substr(h, 1, 16))::bit(64)::bigint)::text,
            sum(('x' || substr(h, 17, 16))::bit(64)::bigint)::text
        FROM (SELECT md5(ROW({row})::text) AS h, x < 3 OR s.cur - ((s.cur - x) & 4294967295) < $1 AS old
            FROM {schema}.{table} AS t,
                (SELECT pg_snapshot_xmax(pg_current_snapshot())::text::bigint AS cur) AS s,
                LATERAL (SELECT t.xmin::text::bigint AS x) AS v) AS r
        GROUP BY old",
        row = row.join(", "),
        schema = quote(schema),
        table = quote(table),
    )
}

async fn scan(
    transaction: &Transaction<'_>,
    schema: &str,
    table: &str,
    columns: &[String],
    boundary: Xid,
) -> Result<Split, Error> {
    let mut split = Split::default();
    for row in transaction
        .query(&scan_sql(schema, table, columns), &[&boundary.0])
        .await?
    {
        // Sums of signed 64-bit halves; the low 64 bits of the sum are the sum modulo 2^64.
        let half = |index| {
            row.get::<_, String>(index)
                .parse::<i128>()
                .map(|sum| sum as u64)
                .expect("a sum of bigints is an integer")
        };
        let part = Part {
            rows: row.get(1),
            hash: Digest {
                high: half(2),
                low: half(3),
            },
        };
        if row.get(0) {
            split.old = part;
        } else {
            split.added = part;
        }
    }
    Ok(split)
}

/// Rows recorded before are still there when the old part matches them, or when old and added together do: a table
/// written anew as a whole, as a restore into another database writes it.
fn judge(before: Part, split: Split) -> Outcome {
    if split.old == before {
        match split.added.rows {
            0 => Outcome::Same,
            rows => Outcome::AddedRows(rows),
        }
    } else if split.old + split.added == before {
        Outcome::Same
    } else {
        Outcome::Changed {
            before: before.rows,
            now: split.old.rows + split.added.rows,
        }
    }
}

fn read(path: &str) -> Result<Report, Error> {
    let report: Report = serde_json::from_str(&fs::read_to_string(path)?)
        .map_err(|error| Error::Storage(format!("{path}: {error}")))?;
    if report.version != VERSION {
        return Err(Error::Storage(format!(
            "{path} is a report of version {}; this command reads version {VERSION}",
            report.version
        )));
    }
    Ok(report)
}

async fn compare(
    transaction: &Transaction<'_>,
    before: &Report,
    scanned: &[(Table, Split)],
) -> Result<Compared, Error> {
    let now: HashMap<(&str, &str), &(Table, Split)> =
        scanned.iter().map(|pair| (pair.0.key(), pair)).collect();
    let mut compared = Compared {
        before_taken_at: before.taken_at.clone(),
        before_database: before.database.clone(),
        missing: Vec::new(),
        changed: Vec::new(),
        added_tables: Vec::new(),
        added_columns: Vec::new(),
        added_rows: Vec::new(),
        same: 0,
        verdict: Verdict::OnlyAdditions,
    };
    for had in &before.tables {
        let name = had.name();
        let outcome = match now.get(&had.key()) {
            None => Outcome::Missing(Vec::new()),
            Some((table, split)) => {
                let gone: Vec<String> = had
                    .columns
                    .iter()
                    .filter(|column| !table.columns.contains(column))
                    .cloned()
                    .collect();
                let added: Vec<String> = table
                    .columns
                    .iter()
                    .filter(|column| !had.columns.contains(column))
                    .cloned()
                    .collect();
                if !added.is_empty() {
                    compared.added_columns.push(Columns {
                        table: name.clone(),
                        columns: added,
                    });
                }
                if !gone.is_empty() {
                    Outcome::Missing(gone)
                } else if table.columns == had.columns {
                    judge(had.part(), *split)
                } else {
                    let split = scan(
                        transaction,
                        &had.schema,
                        &had.table,
                        &had.columns,
                        before.boundary,
                    )
                    .await?;
                    judge(had.part(), split)
                }
            }
        };
        match outcome {
            Outcome::Missing(columns) => compared.missing.push(Missing {
                table: name,
                columns,
            }),
            Outcome::Same => compared.same += 1,
            Outcome::AddedRows(rows) => compared.added_rows.push(Rows { table: name, rows }),
            Outcome::Changed { before, now } => compared.changed.push(Changed {
                table: name,
                before_rows: before,
                rows: now,
            }),
        }
    }
    let had: HashSet<(&str, &str)> = before.tables.iter().map(Table::key).collect();
    compared.added_tables = scanned
        .iter()
        .filter(|(table, _)| !had.contains(&table.key()))
        .map(|(table, _)| table.name())
        .collect();
    if !compared.missing.is_empty() || !compared.changed.is_empty() {
        compared.verdict = Verdict::Changed;
    }
    Ok(compared)
}

fn print(compared: &Compared) {
    println!("verdict: {}", compared.verdict);
    println!("same: {} tables", compared.same);
    for missing in &compared.missing {
        match missing.columns.as_slice() {
            [] => println!("missing table: {}", missing.table),
            columns => println!(
                "missing columns: {} ({})",
                missing.table,
                columns.join(", ")
            ),
        }
    }
    for changed in &compared.changed {
        println!(
            "changed: {} ({} rows before, {} now)",
            changed.table, changed.before_rows, changed.rows
        );
    }
    for table in &compared.added_tables {
        println!("added table: {table}");
    }
    for added in &compared.added_columns {
        println!(
            "added columns: {} ({})",
            added.table,
            added.columns.join(", ")
        );
    }
    for added in &compared.added_rows {
        println!("added rows: {} ({})", added.table, added.rows);
    }
}

/// With the owner's connection string: row-level security hides other agents' rows from lina_app.
pub async fn run(file: &str, flags: &[&str]) -> Result<(), Error> {
    let before = match flags {
        [] => None,
        ["--before", path] => Some(read(path)?),
        _ => return Err(Error::Usage),
    };
    if Path::new(file).try_exists()? {
        return Err(Error::Storage(format!("{file} already exists")));
    }
    let mut client = crate::owner_client().await?;
    // One snapshot for every table, so the report is one moment.
    let transaction = client
        .build_transaction()
        .isolation_level(IsolationLevel::RepeatableRead)
        .read_only(true)
        .start()
        .await?;
    transaction.batch_execute(SETTINGS).await?;
    let header = transaction.query_one(HEADER, &[]).await?;
    let role: String = header.get(0);
    if !header.get::<_, bool>(1) {
        return Err(Error::Storage(format!(
            "the role {role} is neither a superuser nor bypasses row-level security, so it would count only the \
             rows its policies show; connect as the store's owner"
        )));
    }
    let own = Xid(header.get(5));
    let boundary = before.as_ref().map_or(own, |before| before.boundary);

    let mut scanned = Vec::new();
    for row in transaction.query(TABLES, &[]).await? {
        let (schema, table, columns): (String, String, Vec<String>) =
            (row.get(0), row.get(1), row.get(2));
        let split = scan(&transaction, &schema, &table, &columns, boundary).await?;
        let all = split.old + split.added;
        let table = Table {
            schema,
            table,
            columns,
            rows: all.rows,
            hash: all.hash,
        };
        scanned.push((table, split));
    }
    let compared = match &before {
        Some(before) => Some(compare(&transaction, before, &scanned).await?),
        None => None,
    };
    let report = Report {
        version: VERSION,
        database: header.get(2),
        taken_at: header.get(3),
        server_version: header.get(4),
        boundary: own,
        tables: scanned.into_iter().map(|(table, _)| table).collect(),
        compared,
    };

    let partial = format!("{file}.partial");
    let json = serde_json::to_string_pretty(&report).map_err(std::io::Error::other)?;
    fs::write(&partial, json + "\n")?;
    fs::rename(&partial, file)?;
    let rows: i64 = report.tables.iter().map(|table| table.rows).sum();
    println!("{} tables, {rows} rows, {file}", report.tables.len());
    match &report.compared {
        Some(compared) => {
            print(compared);
            match compared.verdict {
                Verdict::OnlyAdditions => Ok(()),
                Verdict::Changed => Err(Error::Storage(
                    "something the before report recorded is missing or changed".to_owned(),
                )),
            }
        }
        None => Ok(()),
    }
}
