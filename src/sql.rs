//! Database layer for SQLite and PostgreSQL behind one small, rusqlite-like API.
//!
//! The rest of Layra writes SQLite-flavoured SQL with `?1` placeholders. For PostgreSQL
//! the statements are translated (placeholders, `INSERT OR IGNORE`, scalar `MAX(a, b)`,
//! column types in DDL) and the values are converted as loosely as SQLite does it.
//! `COLLATE NOCASE` works on PostgreSQL through an ICU collation called `nocase`.
//!
//! The synchronous `postgres` client must not run on a tokio worker thread, so every
//! PostgreSQL connection lives on its own thread and statements are sent there.

use std::collections::HashMap;
use std::sync::mpsc;

// ---------- values ----------

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Null,
    Int(i64),
    Real(f64),
    Text(String),
    Blob(Vec<u8>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Error {
    /// `query_row` found nothing (see [`OptionalExtension::optional`]).
    NoRows,
    Sql(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::NoRows => f.write_str("Query returned no rows"),
            Error::Sql(s) => f.write_str(s),
        }
    }
}

impl std::error::Error for Error {}

impl From<rusqlite::Error> for Error {
    fn from(e: rusqlite::Error) -> Self {
        match e {
            rusqlite::Error::QueryReturnedNoRows => Error::NoRows,
            e => Error::Sql(e.to_string()),
        }
    }
}

impl From<postgres::Error> for Error {
    fn from(e: postgres::Error) -> Self {
        match e.as_db_error() {
            Some(d) => Error::Sql(match d.detail() {
                Some(det) => format!("{} ({det})", d.message()),
                None => d.message().to_string(),
            }),
            None => Error::Sql(e.to_string()),
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;

pub trait OptionalExtension<T> {
    fn optional(self) -> Result<Option<T>>;
}

impl<T> OptionalExtension<T> for Result<T> {
    fn optional(self) -> Result<Option<T>> {
        match self {
            Ok(v) => Ok(Some(v)),
            Err(Error::NoRows) => Ok(None),
            Err(e) => Err(e),
        }
    }
}

pub trait ToValue {
    fn to_value(&self) -> Value;
}

macro_rules! int_to_value {
    ($($t:ty),*) => {$(impl ToValue for $t { fn to_value(&self) -> Value { Value::Int(*self as i64) } })*};
}
int_to_value!(i64, i32, i16, u8, u16, u32, u64, usize, isize);

impl ToValue for f64 {
    fn to_value(&self) -> Value {
        Value::Real(*self)
    }
}
impl ToValue for f32 {
    fn to_value(&self) -> Value {
        Value::Real(*self as f64)
    }
}
impl ToValue for bool {
    fn to_value(&self) -> Value {
        Value::Int(*self as i64)
    }
}
impl ToValue for str {
    fn to_value(&self) -> Value {
        Value::Text(self.to_string())
    }
}
impl ToValue for String {
    fn to_value(&self) -> Value {
        Value::Text(self.clone())
    }
}
impl ToValue for [u8] {
    fn to_value(&self) -> Value {
        Value::Blob(self.to_vec())
    }
}
impl ToValue for Vec<u8> {
    fn to_value(&self) -> Value {
        Value::Blob(self.clone())
    }
}
impl ToValue for Value {
    fn to_value(&self) -> Value {
        self.clone()
    }
}
impl<T: ToValue + ?Sized> ToValue for &T {
    fn to_value(&self) -> Value {
        (**self).to_value()
    }
}
impl<T: ToValue> ToValue for Option<T> {
    fn to_value(&self) -> Value {
        self.as_ref().map_or(Value::Null, |v| v.to_value())
    }
}

/// Statement parameters: `params![a, b]` or `[]`.
pub trait Params {
    fn values(&self) -> &[Value];
}
impl Params for &[Value] {
    fn values(&self) -> &[Value] {
        self
    }
}
impl Params for [Value; 0] {
    fn values(&self) -> &[Value] {
        &[]
    }
}

#[macro_export]
macro_rules! sql_params {
    () => { &[] as &[$crate::sql::Value] };
    ($($x:expr),+ $(,)?) => { &[$($crate::sql::ToValue::to_value(&$x)),+] as &[$crate::sql::Value] };
}
pub use crate::sql_params as params;

pub trait FromValue: Sized {
    fn from_value(v: &Value) -> std::result::Result<Self, String>;
}

fn type_err(v: &Value, want: &str) -> String {
    format!("Spalte hat Typ {v:?}, erwartet {want}")
}

impl FromValue for i64 {
    fn from_value(v: &Value) -> std::result::Result<Self, String> {
        match v {
            Value::Int(i) => Ok(*i),
            Value::Real(f) if f.fract() == 0.0 => Ok(*f as i64),
            Value::Text(s) => s.trim().parse().map_err(|_| type_err(v, "Ganzzahl")),
            _ => Err(type_err(v, "Ganzzahl")),
        }
    }
}

macro_rules! int_from_value {
    ($($t:ty),*) => {$(impl FromValue for $t {
        fn from_value(v: &Value) -> std::result::Result<Self, String> {
            <$t>::try_from(i64::from_value(v)?).map_err(|e| e.to_string())
        }
    })*};
}
int_from_value!(i32, u32, u64, usize, u8, u16, i16);

impl FromValue for f64 {
    fn from_value(v: &Value) -> std::result::Result<Self, String> {
        match v {
            Value::Int(i) => Ok(*i as f64),
            Value::Real(f) => Ok(*f),
            Value::Text(s) => s.trim().parse().map_err(|_| type_err(v, "Zahl")),
            _ => Err(type_err(v, "Zahl")),
        }
    }
}
impl FromValue for f32 {
    fn from_value(v: &Value) -> std::result::Result<Self, String> {
        f64::from_value(v).map(|f| f as f32)
    }
}
impl FromValue for bool {
    fn from_value(v: &Value) -> std::result::Result<Self, String> {
        Ok(i64::from_value(v)? != 0)
    }
}
impl FromValue for String {
    fn from_value(v: &Value) -> std::result::Result<Self, String> {
        match v {
            Value::Text(s) => Ok(s.clone()),
            Value::Int(i) => Ok(i.to_string()),
            Value::Real(f) => Ok(f.to_string()),
            Value::Blob(b) => String::from_utf8(b.clone()).map_err(|_| type_err(v, "Text")),
            Value::Null => Err(type_err(v, "Text")),
        }
    }
}
impl FromValue for Vec<u8> {
    fn from_value(v: &Value) -> std::result::Result<Self, String> {
        match v {
            Value::Blob(b) => Ok(b.clone()),
            Value::Text(s) => Ok(s.as_bytes().to_vec()),
            _ => Err(type_err(v, "Binärdaten")),
        }
    }
}
impl<T: FromValue> FromValue for Option<T> {
    fn from_value(v: &Value) -> std::result::Result<Self, String> {
        match v {
            Value::Null => Ok(None),
            v => T::from_value(v).map(Some),
        }
    }
}
impl FromValue for Value {
    fn from_value(v: &Value) -> std::result::Result<Self, String> {
        Ok(v.clone())
    }
}

pub trait RowIndex {
    fn index(&self) -> usize;
}
impl RowIndex for usize {
    fn index(&self) -> usize {
        *self
    }
}

/// One result row.
pub struct Row {
    values: Vec<Value>,
}

impl Row {
    pub fn get<I: RowIndex, T: FromValue>(&self, idx: I) -> Result<T> {
        let i = idx.index();
        let v = self.values.get(i).ok_or_else(|| Error::Sql(format!("Spalte {i} gibt es nicht")))?;
        T::from_value(v).map_err(|e| Error::Sql(format!("Spalte {i}: {e}")))
    }

    /// The id in the last column.
    pub fn last_id(&self) -> Result<i64> {
        self.get(self.values.len().saturating_sub(1))
    }

    pub fn into_values(self) -> Vec<Value> {
        self.values
    }
}

// ---------- connection ----------

pub enum Conn {
    Sqlite(rusqlite::Connection),
    Pg(PgConn),
}

impl Conn {
    pub fn open_sqlite(path: &str) -> Result<Self> {
        let c = rusqlite::Connection::open(path)?;
        c.set_prepared_statement_cache_capacity(500);
        Ok(Conn::Sqlite(c))
    }

    #[cfg(test)]
    pub fn open_sqlite_memory() -> Result<Self> {
        Ok(Conn::Sqlite(rusqlite::Connection::open_in_memory()?))
    }

    /// `url`: `postgres://user:pw@host/db` or `host=/var/run/postgresql user=layra dbname=layra`.
    pub fn open_postgres(url: &str) -> Result<Self> {
        Ok(Conn::Pg(PgConn::connect(url)?))
    }

    pub fn is_postgres(&self) -> bool {
        matches!(self, Conn::Pg(_))
    }

    pub fn sqlite_mut(&mut self) -> Option<&mut rusqlite::Connection> {
        match self {
            Conn::Sqlite(c) => Some(c),
            Conn::Pg(_) => None,
        }
    }

    fn run(&self, sql: &str, params: &[Value]) -> Result<(Vec<Row>, u64)> {
        // NaN would be stored as NULL by SQLite and as NaN by PostgreSQL, and no page can show it
        if params.iter().any(|v| matches!(v, Value::Real(f) if !f.is_finite())) {
            return Err(Error::Sql("Ungültige Zahl, nichts gespeichert".into()));
        }
        match self {
            Conn::Sqlite(c) => {
                let mut st = c.prepare_cached(sql)?;
                for (i, v) in params.iter().enumerate() {
                    st.raw_bind_parameter(i + 1, SqliteVal(v))?;
                }
                let n = st.column_count();
                if n == 0 {
                    let changed = st.raw_execute()?;
                    return Ok((Vec::new(), changed as u64));
                }
                let mut rows = st.raw_query();
                let mut out = Vec::new();
                while let Some(r) = rows.next()? {
                    out.push(sqlite_row(r, n)?);
                }
                Ok((out, 0))
            }
            Conn::Pg(p) => p.call(Job::Run(sql.to_string(), params.to_vec())),
        }
    }

    pub fn execute<P: Params>(&self, sql: &str, params: P) -> Result<usize> {
        if self.is_postgres() && skip_on_pg(sql) {
            return Ok(0);
        }
        crate::many::end();
        Ok(self.run(sql, params.values())?.1 as usize)
    }

    /// Several statements without parameters.
    pub fn execute_batch(&self, sql: &str) -> Result<()> {
        crate::many::end();
        match self {
            Conn::Sqlite(c) => Ok(c.execute_batch(sql)?),
            Conn::Pg(p) => {
                let sql: Vec<String> = sql.split(';').filter(|s| !s.trim().is_empty() && !skip_on_pg(s)).map(translate).collect();
                p.call(Job::Batch(sql.join(";\n"))).map(|_| ())
            }
        }
    }

    pub fn query_row<P: Params, T, F: FnOnce(&Row) -> Result<T>>(&self, sql: &str, params: P, f: F) -> Result<T> {
        let rows = self.run(sql, params.values())?.0;
        f(rows.first().ok_or(Error::NoRows)?)
    }

    pub fn query_all<P: Params>(&self, sql: &str, params: P) -> Result<Vec<Row>> {
        Ok(self.run(sql, params.values())?.0)
    }

    pub fn prepare<'a>(&'a self, sql: &str) -> Result<Statement<'a>> {
        Ok(Statement { conn: self, sql: sql.to_string() })
    }

    /// Id of the last inserted row (needs an identity column on PostgreSQL).
    pub fn last_insert_rowid(&self) -> i64 {
        match self {
            Conn::Sqlite(c) => c.last_insert_rowid(),
            Conn::Pg(_) => self.query_row("SELECT lastval()", [], |r| r.get(0usize)).unwrap_or(0),
        }
    }

    /// Inside another transaction (see `Db::atomic`) a savepoint: rolled back alone, saved with the outer one.
    pub fn transaction(&mut self) -> Result<Transaction<'_>> {
        let nested = self.in_transaction();
        self.execute_batch(if nested { BEGIN_PART } else { "BEGIN" })?;
        Ok(Transaction { conn: self, nested, done: false })
    }

    pub fn in_transaction(&self) -> bool {
        match self {
            Conn::Sqlite(c) => !c.is_autocommit(),
            Conn::Pg(p) => p.in_tx.get(),
        }
    }

    /// Does the table have this column?
    pub fn has_column(&self, table: &str, column: &str) -> Result<bool> {
        let sql = match self {
            Conn::Sqlite(_) => format!("SELECT 1 FROM pragma_table_info('{table}') WHERE name = ?1"),
            Conn::Pg(_) => format!(
                "SELECT 1 FROM information_schema.columns WHERE table_schema = current_schema() AND table_name = '{table}' AND column_name = ?1"
            ),
        };
        Ok(!self.query_all(&sql, params![column])?.is_empty())
    }

    /// Names of all tables.
    pub fn tables(&self) -> Result<Vec<String>> {
        let sql = match self {
            Conn::Sqlite(_) => "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
            Conn::Pg(_) => "SELECT table_name FROM information_schema.tables WHERE table_schema = current_schema() AND table_type = 'BASE TABLE' ORDER BY table_name",
        };
        self.query_all(sql, [])?.iter().map(|r| r.get(0usize)).collect()
    }

    /// Foreign keys as (child table, parent table). Only PostgreSQL enforces them during a
    /// copy; SQLite targets have them switched off.
    pub fn foreign_keys(&self) -> Result<Vec<(String, String)>> {
        match self {
            Conn::Sqlite(_) => Ok(Vec::new()),
            Conn::Pg(_) => self
                .query_all(
                    "SELECT tc.table_name, ccu.table_name FROM information_schema.table_constraints tc
                     JOIN information_schema.constraint_column_usage ccu
                       ON ccu.constraint_name = tc.constraint_name AND ccu.constraint_schema = tc.constraint_schema
                     WHERE tc.constraint_type = 'FOREIGN KEY' AND tc.table_schema = current_schema()",
                    [],
                )?
                .iter()
                .map(|r| Ok((r.get(0usize)?, r.get(1usize)?)))
                .collect(),
        }
    }

    /// Column names of a table, in table order.
    pub fn columns(&self, table: &str) -> Result<Vec<String>> {
        let sql = match self {
            Conn::Sqlite(_) => format!("SELECT name FROM pragma_table_info('{table}') ORDER BY cid"),
            Conn::Pg(_) => format!(
                "SELECT column_name FROM information_schema.columns WHERE table_schema = current_schema() AND table_name = '{table}' ORDER BY ordinal_position"
            ),
        };
        self.query_all(&sql, [])?.iter().map(|r| r.get(0usize)).collect()
    }
}

pub struct Statement<'a> {
    conn: &'a Conn,
    sql: String,
}

impl Statement<'_> {
    pub fn query_map<P: Params, T, F: FnMut(&Row) -> Result<T>>(&mut self, params: P, mut f: F) -> Result<std::vec::IntoIter<Result<T>>> {
        let rows = self.conn.run(&self.sql, params.values())?.0;
        Ok(rows.iter().map(&mut f).collect::<Vec<_>>().into_iter())
    }
}

// A part of a transaction that can be rolled back alone. Nested ones may share the name.
pub(crate) const BEGIN_PART: &str = "SAVEPOINT part";
pub(crate) const COMMIT_PART: &str = "RELEASE SAVEPOINT part";
pub(crate) const ROLLBACK_PART: &str = "ROLLBACK TO SAVEPOINT part; RELEASE SAVEPOINT part";

/// Rolled back when dropped without `commit`.
pub struct Transaction<'a> {
    conn: &'a mut Conn,
    nested: bool,
    done: bool,
}

impl Transaction<'_> {
    pub fn commit(mut self) -> Result<()> {
        // when this fails, the rest is rolled back on drop: SQLite keeps the transaction open
        self.conn.execute_batch(if self.nested { COMMIT_PART } else { "COMMIT" })?;
        self.done = true;
        Ok(())
    }
}

impl std::ops::Deref for Transaction<'_> {
    type Target = Conn;
    fn deref(&self) -> &Conn {
        self.conn
    }
}

impl Drop for Transaction<'_> {
    fn drop(&mut self) {
        if !self.done {
            let _ = self.conn.execute_batch(if self.nested { ROLLBACK_PART } else { "ROLLBACK" });
        }
    }
}

// ---------- SQLite binding ----------

struct SqliteVal<'a>(&'a Value);

impl rusqlite::ToSql for SqliteVal<'_> {
    fn to_sql(&self) -> rusqlite::Result<rusqlite::types::ToSqlOutput<'_>> {
        use rusqlite::types::{ToSqlOutput, ValueRef};
        Ok(ToSqlOutput::Borrowed(match self.0 {
            Value::Null => ValueRef::Null,
            Value::Int(i) => ValueRef::Integer(*i),
            Value::Real(f) => ValueRef::Real(*f),
            Value::Text(s) => ValueRef::Text(s.as_bytes()),
            Value::Blob(b) => ValueRef::Blob(b),
        }))
    }
}

// ---------- PostgreSQL ----------

/// SQLite-only statements that have no PostgreSQL counterpart.
fn skip_on_pg(sql: &str) -> bool {
    sql.trim_start().to_ascii_uppercase().starts_with("PRAGMA")
}

/// SQLite dialect → PostgreSQL.
pub fn translate(sql: &str) -> String {
    let mut out = String::with_capacity(sql.len() + 32);
    let b = sql.as_bytes();
    let mut i = 0;
    let mut anon = 0;
    let mut quote: Option<u8> = None;
    while i < b.len() {
        let c = b[i];
        if let Some(q) = quote {
            let len = utf8_len(c);
            out.push_str(&sql[i..i + len]);
            if c == q {
                quote = None;
            }
            i += len;
            continue;
        }
        match c {
            b'\'' | b'"' => {
                quote = Some(c);
                out.push(c as char);
                i += 1;
            }
            b'?' => {
                let start = i + 1;
                let mut end = start;
                while end < b.len() && b[end].is_ascii_digit() {
                    end += 1;
                }
                out.push('$');
                if end > start {
                    out.push_str(&sql[start..end]);
                } else {
                    anon += 1;
                    out.push_str(&anon.to_string());
                }
                i = end;
            }
            _ => {
                // copy one UTF-8 character
                let len = utf8_len(c);
                out.push_str(&sql[i..i + len]);
                i += len;
            }
        }
    }
    let mut s = out;
    // SQLite's null-safe "x IS ?" / "x IS NOT ?"
    for (from, to) in [(" IS NOT $", " IS DISTINCT FROM $"), (" IS $", " IS NOT DISTINCT FROM $")] {
        s = s.replace(from, to);
    }
    let upper = s.to_ascii_uppercase();
    if let Some(p) = upper.find("INSERT OR IGNORE INTO") {
        s.replace_range(p..p + "INSERT OR IGNORE INTO".len(), "INSERT INTO");
        let t = s.trim_end().trim_end_matches(';').to_string();
        s = t + " ON CONFLICT DO NOTHING";
    }
    s = scalar_minmax(&s);
    // a list of ids as one parameter, see many.rs
    const LIST: &str = " IN (SELECT value FROM json_each($";
    while let Some(p) = s.find(LIST) {
        let n: String = s[p + LIST.len()..].chars().take_while(char::is_ascii_digit).collect();
        s.replace_range(p..p + LIST.len() + n.len() + "))".len(), &format!(" = ANY(string_to_array(btrim(${n}, '[]'), ',')::bigint[])"));
    }
    let upper = s.to_ascii_uppercase();
    if upper.contains("CREATE TABLE") || upper.contains("ALTER TABLE") {
        s = ddl(&s);
    }
    s
}

fn utf8_len(first: u8) -> usize {
    match first {
        0xF0..=0xFF => 4,
        0xE0..=0xEF => 3,
        0xC0..=0xDF => 2,
        _ => 1,
    }
}

/// Scalar `MAX(a, b)` / `MIN(a, b)` → `GREATEST` / `LEAST` (aggregates have one argument).
fn scalar_minmax(s: &str) -> String {
    let mut out = s.to_string();
    for (from, to) in [("MAX(", "GREATEST("), ("MIN(", "LEAST(")] {
        let mut search = 0;
        while let Some(p) = out[search..].to_ascii_uppercase().find(from).map(|p| p + search) {
            let before_ok = p == 0 || !out.as_bytes()[p - 1].is_ascii_alphanumeric() && out.as_bytes()[p - 1] != b'_';
            let mut depth = 0;
            let mut comma = false;
            for &c in out.as_bytes()[p + from.len()..].iter() {
                match c {
                    b'(' => depth += 1,
                    b')' if depth == 0 => break,
                    b')' => depth -= 1,
                    b',' if depth == 0 => {
                        comma = true;
                        break;
                    }
                    _ => {}
                }
            }
            if before_ok && comma {
                out.replace_range(p..p + from.len(), to);
                search = p + to.len();
            } else {
                search = p + from.len();
            }
        }
    }
    out
}

/// Column types of CREATE / ALTER TABLE.
fn ddl(s: &str) -> String {
    let mut out = String::new();
    let mut word = String::new();
    let words: Vec<(bool, String)> = {
        let mut v = Vec::new();
        for ch in s.chars() {
            if ch.is_alphanumeric() || ch == '_' {
                word.push(ch);
            } else {
                if !word.is_empty() {
                    v.push((true, std::mem::take(&mut word)));
                }
                v.push((false, ch.to_string()));
            }
        }
        if !word.is_empty() {
            v.push((true, word));
        }
        v
    };
    let next_word = |i: usize| words[i + 1..].iter().find(|(w, _)| *w).map(|(_, s)| s.to_ascii_uppercase());
    for (i, (is_word, w)) in words.iter().enumerate() {
        if !is_word {
            out.push_str(w);
            continue;
        }
        match w.to_ascii_uppercase().as_str() {
            "INTEGER" if next_word(i).as_deref() == Some("PRIMARY") => out.push_str("BIGINT GENERATED BY DEFAULT AS IDENTITY"),
            "INTEGER" => out.push_str("BIGINT"),
            "REAL" => out.push_str("DOUBLE PRECISION"),
            "BLOB" => out.push_str("BYTEA"),
            _ => out.push_str(w),
        }
    }
    out
}

enum Job {
    Run(String, Vec<Value>),
    Batch(String),
}

type Reply = mpsc::Sender<Result<(Vec<Row>, u64)>>;

pub struct PgConn {
    tx: mpsc::Sender<(Job, Reply)>,
    /// A transaction is open.
    in_tx: std::cell::Cell<bool>,
}

/// Command of a batch that begins or ends (a part of) a transaction.
#[derive(Clone, Copy, PartialEq)]
enum TxCmd {
    Begin,
    Commit,
    Rollback,
    /// Back to a savepoint: what failed since then no longer counts.
    RollbackTo,
}

impl Job {
    fn tx_cmd(&self) -> Option<TxCmd> {
        let Job::Batch(sql) = self else { return None };
        match sql.trim() {
            "BEGIN" => Some(TxCmd::Begin),
            "COMMIT" => Some(TxCmd::Commit),
            "ROLLBACK" => Some(TxCmd::Rollback),
            s if s.starts_with("ROLLBACK TO") => Some(TxCmd::RollbackTo),
            _ => None,
        }
    }
}

/// State of the transaction on the connection thread.
#[derive(Clone, Copy, PartialEq)]
enum TxState {
    None,
    Open,
    /// A statement failed. PostgreSQL answers COMMIT with a silent rollback then.
    Failed,
    /// The connection broke: nothing of the transaction is left, the rest must not run on its own.
    Lost,
}

/// The connection of the "postgres" thread.
struct PgWorker {
    url: String,
    client: Option<postgres::Client>,
    cache: HashMap<String, postgres::Statement>,
    state: TxState,
}

impl PgWorker {
    fn connected(&self) -> bool {
        self.client.as_ref().is_some_and(|c| !c.is_closed())
    }

    fn reconnect(&mut self) -> Result<()> {
        self.cache.clear();
        let c = postgres::Client::connect(&self.url, postgres::NoTls).map_err(|e| Error::Sql(format!("PostgreSQL nicht erreichbar: {e}")))?;
        tracing::warn!("Verbindung zu PostgreSQL wiederhergestellt");
        self.client = Some(c);
        Ok(())
    }

    /// A panic in the client must not end the thread, all of Layra would be without a database.
    fn job(&mut self, job: &Job) -> Result<(Vec<Row>, u64)> {
        let Some(client) = self.client.as_mut() else { return Err(Error::Sql("PostgreSQL-Verbindung getrennt".into())) };
        let cache = &mut self.cache;
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| pg_job(client, cache, job))) {
            Ok(Ok(r)) => Ok(r),
            Ok(Err(e)) => {
                // PostgreSQL says that it ends the connection a moment before `is_closed` knows it
                use postgres::error::Severity;
                if matches!(e.as_db_error().and_then(|d| d.parsed_severity()), Some(Severity::Fatal | Severity::Panic)) {
                    self.client = None;
                }
                Err(e.into())
            }
            Err(_) => {
                self.client = None;
                Err(Error::Sql("Interner Fehler in der Datenbankverbindung".into()))
            }
        }
    }

    fn handle(&mut self, job: &Job) -> Result<(Vec<Row>, u64)> {
        let cmd = job.tx_cmd();
        if self.state != TxState::None && !self.connected() {
            self.state = TxState::Lost;
        }
        if self.state == TxState::Lost {
            if matches!(cmd, Some(TxCmd::Commit | TxCmd::Rollback)) {
                self.state = TxState::None;
            }
            return match cmd {
                Some(TxCmd::Rollback) => Ok((Vec::new(), 0)),
                _ => Err(Error::Sql("Verbindung zu PostgreSQL unterbrochen, nichts gespeichert".into())),
            };
        }
        if self.state == TxState::Failed && cmd == Some(TxCmd::Commit) {
            self.state = TxState::None;
            self.job(&Job::Batch("ROLLBACK".into()))?;
            return Err(Error::Sql("Ein Teil ist fehlgeschlagen, nichts gespeichert".into()));
        }
        if !self.connected() {
            self.reconnect()?;
        }
        let mut r = self.job(job);
        if r.is_err() && !self.connected() && self.state == TxState::None && self.reconnect().is_ok() {
            // the connection broke (e.g. PostgreSQL restarted): once more on a new one
            r = self.job(job);
        }
        self.state = match cmd {
            Some(TxCmd::Begin) if r.is_ok() => TxState::Open,
            Some(TxCmd::Begin | TxCmd::Commit | TxCmd::Rollback) => TxState::None,
            Some(TxCmd::RollbackTo) if r.is_ok() => TxState::Open,
            _ if r.is_err() && self.state == TxState::Open => TxState::Failed,
            _ => self.state,
        };
        r
    }
}

impl PgConn {
    fn connect(url: &str) -> Result<Self> {
        let (tx, rx) = mpsc::channel::<(Job, Reply)>();
        let (ready_tx, ready_rx) = mpsc::channel();
        let url = url.to_string();
        std::thread::Builder::new()
            .name("postgres".into())
            .spawn(move || {
                let client = match postgres::Client::connect(&url, postgres::NoTls) {
                    Ok(c) => {
                        let _ = ready_tx.send(Ok(()));
                        c
                    }
                    Err(e) => {
                        let _ = ready_tx.send(Err(Error::from(e)));
                        return;
                    }
                };
                let mut w = PgWorker { url, client: Some(client), cache: HashMap::new(), state: TxState::None };
                for (job, reply) in rx {
                    let _ = reply.send(w.handle(&job));
                }
            })
            .map_err(|e| Error::Sql(e.to_string()))?;
        ready_rx.recv().map_err(|_| Error::Sql("PostgreSQL-Verbindung abgebrochen".into()))??;
        Ok(Self { tx, in_tx: std::cell::Cell::new(false) })
    }

    fn call(&self, job: Job) -> Result<(Vec<Row>, u64)> {
        let cmd = job.tx_cmd();
        let (rtx, rrx) = mpsc::channel();
        self.tx.send((job, rtx)).map_err(|_| Error::Sql("PostgreSQL-Verbindung getrennt".into()))?;
        let r = rrx.recv().map_err(|_| Error::Sql("PostgreSQL-Verbindung getrennt".into()))?;
        match cmd {
            Some(TxCmd::Begin) => self.in_tx.set(r.is_ok()),
            Some(TxCmd::Commit | TxCmd::Rollback) => self.in_tx.set(false),
            _ => {}
        }
        r
    }
}

fn pg_job(client: &mut postgres::Client, cache: &mut HashMap<String, postgres::Statement>, job: &Job) -> std::result::Result<(Vec<Row>, u64), postgres::Error> {
    match job {
        Job::Batch(sql) => {
            if sql.to_ascii_uppercase().contains("ALTER TABLE") || sql.to_ascii_uppercase().contains("CREATE TABLE") {
                cache.clear(); // cached plans may refer to the old table shape
            }
            client.batch_execute(sql)?;
            Ok((Vec::new(), 0))
        }
        Job::Run(sql, params) => {
            let st = match cache.get(sql) {
                Some(st) => st.clone(),
                None => {
                    let st = client.prepare(&translate(sql))?;
                    if cache.len() > 2000 {
                        cache.clear();
                    }
                    cache.insert(sql.clone(), st.clone());
                    st
                }
            };
            let args: Vec<PgVal> = params.iter().cloned().map(PgVal).collect();
            let refs: Vec<&(dyn postgres::types::ToSql + Sync)> = args.iter().map(|a| a as &(dyn postgres::types::ToSql + Sync)).collect();
            if st.columns().is_empty() {
                let n = client.execute(&st, &refs)?;
                return Ok((Vec::new(), n));
            }
            let rows = client.query(&st, &refs)?;
            let out = rows
                .iter()
                .map(|r| {
                    let values = (0..r.len()).map(|i| r.try_get::<_, PgOut>(i).map(|v| v.0)).collect::<std::result::Result<Vec<_>, _>>()?;
                    Ok(Row { values })
                })
                .collect::<std::result::Result<Vec<_>, postgres::Error>>()?;
            Ok((out, 0))
        }
    }
}

type BoxErr = Box<dyn std::error::Error + Sync + Send>;

/// A parameter, converted to whatever type PostgreSQL expects there.
#[derive(Debug)]
struct PgVal(Value);

impl postgres::types::ToSql for PgVal {
    fn to_sql(&self, ty: &postgres::types::Type, out: &mut bytes::BytesMut) -> std::result::Result<postgres::types::IsNull, BoxErr> {
        use postgres::types::{IsNull, Type};
        let text = |s: &str, out: &mut bytes::BytesMut| s.to_sql(&Type::TEXT, out);
        match &self.0 {
            Value::Null => Ok(IsNull::Yes),
            Value::Int(i) => match *ty {
                Type::INT8 => i.to_sql(ty, out),
                Type::INT4 => (i32::try_from(*i)?).to_sql(ty, out),
                Type::INT2 => (i16::try_from(*i)?).to_sql(ty, out),
                Type::FLOAT8 => (*i as f64).to_sql(ty, out),
                Type::FLOAT4 => (*i as f32).to_sql(ty, out),
                Type::BOOL => (*i != 0).to_sql(ty, out),
                Type::NUMERIC => numeric_to_sql(*i as f64, out),
                _ => text(&i.to_string(), out),
            },
            Value::Real(f) => match *ty {
                Type::FLOAT8 => f.to_sql(ty, out),
                Type::FLOAT4 => (*f as f32).to_sql(ty, out),
                Type::INT8 => (f.round() as i64).to_sql(ty, out),
                Type::INT4 => (f.round() as i32).to_sql(ty, out),
                Type::INT2 => (f.round() as i16).to_sql(ty, out),
                Type::BOOL => (*f != 0.0).to_sql(ty, out),
                Type::NUMERIC => numeric_to_sql(*f, out),
                _ => text(&f.to_string(), out),
            },
            Value::Text(s) => match *ty {
                Type::INT8 => s.trim().parse::<i64>()?.to_sql(ty, out),
                Type::INT4 => s.trim().parse::<i32>()?.to_sql(ty, out),
                Type::INT2 => s.trim().parse::<i16>()?.to_sql(ty, out),
                Type::FLOAT8 => s.trim().parse::<f64>()?.to_sql(ty, out),
                Type::FLOAT4 => s.trim().parse::<f32>()?.to_sql(ty, out),
                Type::NUMERIC => numeric_to_sql(s.trim().parse::<f64>()?, out),
                Type::BOOL => (!matches!(s.trim(), "" | "0" | "false")).to_sql(ty, out),
                Type::BYTEA => s.as_bytes().to_sql(ty, out),
                _ => text(s, out),
            },
            Value::Blob(b) => match *ty {
                Type::BYTEA => b.to_sql(ty, out),
                _ => text(&String::from_utf8_lossy(b), out),
            },
        }
    }

    fn accepts(_: &postgres::types::Type) -> bool {
        true
    }

    postgres::types::to_sql_checked!();
}

/// NUMERIC in binary format (only needed for values bound to NUMERIC expressions).
fn numeric_to_sql(f: f64, out: &mut bytes::BytesMut) -> std::result::Result<postgres::types::IsNull, BoxErr> {
    use bytes::BufMut;
    if !f.is_finite() {
        return Err("keine gültige Zahl".into());
    }
    let neg = f < 0.0;
    let s = format!("{:.6}", f.abs());
    let (int, frac) = s.split_once('.').unwrap_or((&s, ""));
    let frac = frac.trim_end_matches('0');
    // digits in base 10000, int part padded on the left, fraction on the right
    let int = int.trim_start_matches('0');
    let pad = (4 - int.len() % 4) % 4;
    let int_s = "0".repeat(pad) + int;
    let mut digits: Vec<i16> = int_s.as_bytes().chunks(4).map(|c| std::str::from_utf8(c).unwrap().parse().unwrap()).collect();
    let weight = digits.len() as i16 - 1;
    let fpad = (4 - frac.len() % 4) % 4;
    let frac_s = frac.to_string() + &"0".repeat(fpad);
    digits.extend(frac_s.as_bytes().chunks(4).map(|c| std::str::from_utf8(c).unwrap().parse::<i16>().unwrap()));
    out.put_i16(digits.len() as i16);
    out.put_i16(if int.is_empty() && digits.is_empty() { 0 } else { weight });
    out.put_u16(if neg { 0x4000 } else { 0 });
    out.put_u16(frac.len() as u16);
    for d in digits {
        out.put_i16(d);
    }
    Ok(postgres::types::IsNull::No)
}

/// A result column, whatever its PostgreSQL type.
struct PgOut(Value);

impl<'a> postgres::types::FromSql<'a> for PgOut {
    fn from_sql(ty: &postgres::types::Type, raw: &'a [u8]) -> std::result::Result<Self, BoxErr> {
        use postgres::types::Type;
        Ok(PgOut(match *ty {
            Type::BOOL => Value::Int(bool::from_sql(ty, raw)? as i64),
            Type::INT2 => Value::Int(i16::from_sql(ty, raw)? as i64),
            Type::INT4 => Value::Int(i32::from_sql(ty, raw)? as i64),
            Type::INT8 => Value::Int(i64::from_sql(ty, raw)?),
            Type::OID => Value::Int(u32::from_sql(ty, raw)? as i64),
            Type::FLOAT4 => Value::Real(f32::from_sql(ty, raw)? as f64),
            Type::FLOAT8 => Value::Real(f64::from_sql(ty, raw)?),
            Type::NUMERIC => numeric_from_sql(raw)?,
            Type::BYTEA => Value::Blob(raw.to_vec()),
            _ => Value::Text(String::from_utf8_lossy(raw).into_owned()),
        }))
    }

    fn from_sql_null(_: &postgres::types::Type) -> std::result::Result<Self, BoxErr> {
        Ok(PgOut(Value::Null))
    }

    fn accepts(_: &postgres::types::Type) -> bool {
        true
    }
}

fn numeric_from_sql(raw: &[u8]) -> std::result::Result<Value, BoxErr> {
    let rd = |i: usize| -> std::result::Result<i16, BoxErr> {
        Ok(i16::from_be_bytes(raw.get(i..i + 2).ok_or("NUMERIC zu kurz")?.try_into()?))
    };
    let n = rd(0)? as usize;
    let weight = rd(2)? as i32;
    let sign = rd(4)? as u16;
    let scale = rd(6)?;
    if sign == 0xC000 {
        return Ok(Value::Null); // NaN
    }
    let mut v = 0f64;
    for k in 0..n {
        v += rd(8 + 2 * k)? as f64 * 10000f64.powi(weight - k as i32);
    }
    if sign == 0x4000 {
        v = -v;
    }
    Ok(if scale == 0 && v.abs() < 9.0e15 { Value::Int(v.round() as i64) } else { Value::Real(v) })
}

fn sqlite_row(r: &rusqlite::Row, columns: usize) -> rusqlite::Result<Row> {
    use rusqlite::types::ValueRef;
    let value = |i| {
        Ok(match r.get_ref(i)? {
            ValueRef::Null => Value::Null,
            ValueRef::Integer(i) => Value::Int(i),
            ValueRef::Real(f) => Value::Real(f),
            ValueRef::Text(t) => Value::Text(String::from_utf8_lossy(t).into_owned()),
            ValueRef::Blob(b) => Value::Blob(b.to_vec()),
        })
    };
    Ok(Row { values: (0..columns).map(value).collect::<rusqlite::Result<_>>()? })
}

impl Conn {
    /// Every row of a table, one after the other: pictures and 3D files of a whole table together
    /// may not fit into the memory. With PostgreSQL it takes an open transaction.
    fn each_row(&self, table: &str, cols: &str, mut f: impl FnMut(Row) -> Result<()>) -> Result<()> {
        let sql = format!("SELECT {cols} FROM {table}");
        match self {
            Conn::Sqlite(c) => {
                let mut st = c.prepare(&sql)?;
                let n = st.column_count();
                let mut rows = st.query([])?;
                while let Some(r) = rows.next()? {
                    f(sqlite_row(r, n)?)?;
                }
                Ok(())
            }
            Conn::Pg(_) => {
                self.execute_batch(&format!("DECLARE copy_{table} NO SCROLL CURSOR FOR {sql}"))?;
                let mut count = 5;
                loop {
                    let rows = self.query_all(&format!("FETCH {count} FROM copy_{table}"), [])?;
                    if rows.is_empty() {
                        return self.execute_batch(&format!("CLOSE copy_{table}"));
                    }
                    // many at once only while they are short
                    let long = rows.iter().flat_map(|r| &r.values).any(|v| matches!(v, Value::Blob(b) if b.len() > 10_000));
                    rows.into_iter().try_for_each(&mut f)?;
                    count = if long { 5 } else { 500 };
                }
            }
        }
    }
}

/// Copies all rows of every table that exists in both databases from `from` into `to`
/// (the tables in `to` are emptied first). Used for the SQLite → PostgreSQL import and
/// for backups/restores with PostgreSQL.
pub fn copy_all(from: &Conn, to: &mut Conn) -> Result<usize> {
    let src_tables = from.tables()?;
    let dst_tables = to.tables()?;
    let tables: Vec<String> = order_for_fk(src_tables.into_iter().filter(|t| dst_tables.contains(t)).collect(), &to.foreign_keys()?);
    if let Conn::Sqlite(c) = to {
        c.execute_batch("PRAGMA foreign_keys = OFF")?;
    }
    let mut total = 0;
    let r = (|| {
        let tx = to.transaction()?;
        for t in tables.iter().rev() {
            tx.execute(&format!("DELETE FROM {t}"), [])?;
        }
        for t in &tables {
            let dst_cols = tx.columns(t)?;
            let cols: Vec<String> = from.columns(t)?.into_iter().filter(|c| dst_cols.contains(c)).collect();
            if cols.is_empty() {
                continue;
            }
            let list = cols.join(", ");
            let marks: Vec<String> = (1..=cols.len()).map(|i| format!("?{i}")).collect();
            let insert = format!("INSERT INTO {t} ({list}) VALUES ({})", marks.join(", "));
            from.each_row(t, &list, |row| {
                tx.execute(&insert, row.into_values().as_slice())?;
                total += 1;
                Ok(())
            })?;
            if tx.is_postgres() && cols.iter().any(|c| c == "id") {
                // identity columns continue after the copied ids
                let _ = tx.query_all(
                    &format!("SELECT setval(pg_get_serial_sequence('{t}', 'id'), COALESCE((SELECT MAX(id) FROM {t}), 0) + 1, false)"),
                    [],
                );
            }
        }
        tx.commit()
    })();
    if let Conn::Sqlite(c) = to {
        c.execute_batch("PRAGMA foreign_keys = ON")?;
    }
    r.map(|_| total)
}

/// Parents before children. `fks` = (child, parent).
fn order_for_fk(tables: Vec<String>, fks: &[(String, String)]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut rest = tables.clone();
    while !rest.is_empty() {
        let before = rest.len();
        let (ready, wait): (Vec<String>, Vec<String>) = rest.into_iter().partition(|t| {
            fks.iter().filter(|(c, p)| c == t && p != t && tables.contains(p)).all(|(_, p)| out.contains(p))
        });
        out.extend(ready);
        rest = wait;
        if rest.len() == before {
            out.append(&mut rest); // cycle: keep the order
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only with `LAYRA_TEST_PG`.
    #[test]
    fn a_connection_ended_by_postgres_is_not_used_again() {
        let Ok(url) = std::env::var("LAYRA_TEST_PG") else { return };
        let client = postgres::Client::connect(&url, postgres::NoTls).unwrap();
        let mut w = PgWorker { url, client: Some(client), cache: HashMap::new(), state: TxState::None };
        for _ in 0..10 {
            // the message about the end arrives a moment before the end itself
            assert!(w.handle(&Job::Run("SELECT pg_terminate_backend(pg_backend_pid())".into(), Vec::new())).is_err());
            assert!(!w.connected());
            assert!(w.handle(&Job::Run("SELECT 1".into(), Vec::new())).is_ok());
        }
    }

    #[test]
    fn translation() {
        assert_eq!(translate("SELECT a FROM t WHERE x = ?1 AND y = '?2'"), "SELECT a FROM t WHERE x = $1 AND y = '?2'");
        assert_eq!(translate("UPDATE t SET a = ? WHERE b = ?"), "UPDATE t SET a = $1 WHERE b = $2");
        assert_eq!(
            translate("INSERT OR IGNORE INTO materials (name, density) VALUES (?1, ?2)"),
            "INSERT INTO materials (name, density) VALUES ($1, $2) ON CONFLICT DO NOTHING"
        );
        assert_eq!(translate("UPDATE spools SET used_g = MAX(0, used_g - COALESCE(x, 0)) WHERE id = ?2"), "UPDATE spools SET used_g = GREATEST(0, used_g - COALESCE(x, 0)) WHERE id = $2");
        assert_eq!(translate("SELECT MAX(id), min(a) FROM t"), "SELECT MAX(id), min(a) FROM t");
        assert_eq!(
            translate("CREATE TABLE IF NOT EXISTS x (id INTEGER PRIMARY KEY, n INTEGER NOT NULL, p REAL, d BLOB, s TEXT COLLATE NOCASE)"),
            "CREATE TABLE IF NOT EXISTS x (id BIGINT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY, n BIGINT NOT NULL, p DOUBLE PRECISION, d BYTEA, s TEXT COLLATE NOCASE)"
        );
        assert_eq!(translate("ALTER TABLE jobs ADD COLUMN heater_wh REAL NOT NULL DEFAULT 0"), "ALTER TABLE jobs ADD COLUMN heater_wh DOUBLE PRECISION NOT NULL DEFAULT 0");
        assert_eq!(translate("SELECT 'Größe ?' || ?1"), "SELECT 'Größe ?' || $1");
        assert_eq!(translate("SELECT id FROM u WHERE spool_id IS ?3"), "SELECT id FROM u WHERE spool_id IS NOT DISTINCT FROM $3");
        assert_eq!(
            translate(&format!("SELECT a FROM t WHERE id {} AND b = ?2", crate::many::IN_LIST)),
            "SELECT a FROM t WHERE id = ANY(string_to_array(btrim($1, '[]'), ',')::bigint[]) AND b = $2"
        );
    }

    #[test]
    fn fk_order() {
        let t = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let fks = vec![("job_usage".to_string(), "jobs".to_string()), ("order_items".into(), "orders".into())];
        assert_eq!(order_for_fk(t(&["job_usage", "jobs", "order_items", "orders", "settings"]), &fks), t(&["jobs", "orders", "settings", "job_usage", "order_items"]));
    }

    #[test]
    fn numeric_roundtrip() {
        for f in [0.0, 1.0, 12345.678, -0.5, 10000.0, 0.0001] {
            let mut b = bytes::BytesMut::new();
            numeric_to_sql(f, &mut b).unwrap();
            match numeric_from_sql(&b).unwrap() {
                Value::Int(i) => assert_eq!(i as f64, f),
                Value::Real(r) => assert!((r - f).abs() < 1e-9, "{r} vs {f}"),
                v => panic!("{v:?}"),
            }
        }
    }
}
