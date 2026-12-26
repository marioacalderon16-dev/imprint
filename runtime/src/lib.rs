//! Runtime shared by every server the Imprint compiler generates.
mod data;
pub mod schema;

pub use {axum, chrono, serde_json, sqlx, tokio};

use argon2::password_hash::{PasswordHasher, PasswordVerifier, phc::PasswordHash};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Datelike, SubsecRound, Utc};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use sqlx::postgres::{PgConnectOptions, PgConnection, PgPool, PgPoolOptions, PgRow, PgSslMode};
use sqlx::{AssertSqlSafe, Row};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::{Semaphore, SemaphorePermit};

// ---------- errors ----------

#[derive(Debug)]
pub struct Error {
    status: StatusCode,
    body: Value,
    /// Another transaction got in the way: running again may work.
    retry: bool,
    /// Seconds until it is worth asking again.
    wait: Option<u64>,
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn new(status: u16, code: &str, message: &str) -> Self {
        Error {
            status: StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
            body: json!({"error": code, "message": message}),
            retry: false,
            wait: None,
        }
    }
    pub fn missing(what: &str) -> Self {
        Self::new(404, "missing", &format!("{what} not found"))
    }
    pub fn conflict(message: &str) -> Self {
        Self::new(409, "conflict", message)
    }
    pub fn forbidden(message: &str) -> Self {
        Self::new(403, "forbidden", message)
    }
    pub fn unauthenticated() -> Self {
        Self::new(401, "unauthenticated", "a valid bearer token is required")
    }
    pub fn internal(detail: impl std::fmt::Display) -> Self {
        eprintln!("internal error: {detail}");
        Self::new(500, "internal", "something went wrong")
    }
}

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let mut r = (self.status, axum::Json(self.body)).into_response();
        if let Some(s) = self.wait {
            r.headers_mut().insert(header::RETRY_AFTER, s.into());
        }
        r
    }
}

impl From<sqlx::Error> for Error {
    fn from(e: sqlx::Error) -> Self {
        if matches!(e, sqlx::Error::RowNotFound) {
            return Error::missing("record");
        }
        if let Some(db) = e.as_database_error() {
            match db.code().as_deref() {
                Some("23505") => {
                    // Unique constraints are named "unique:Data:field,field".
                    let name = db.constraint().unwrap_or("");
                    let fields = name.rsplit(':').next().unwrap_or("");
                    return Error::conflict(&format!("{fields} already taken"));
                }
                Some("23503") => return Error::conflict("another record still depends on this one"),
                // The index of a `unique` does not take any length.
                Some("54000") => return Error::new(422, "invalid", "a text is too long to be unique"),
                Some("23514") => return Error::new(422, "invalid", "a value is out of its allowed range"),
                Some("40001" | "40P01") => {
                    return Error { retry: true, ..Error::new(503, "busy", "too many changes at once, try again") };
                }
                _ => {}
            }
        }
        Error::internal(e)
    }
}

// ---------- entities ----------

pub trait Entity: Sized + Send + Unpin {
    const NAME: &'static str;
    /// Never `*`: a column added while this runs must not change what it reads.
    const COLUMNS: &'static str;
    fn from_row(row: &PgRow) -> std::result::Result<Self, sqlx::Error>;
    fn json(&self) -> Value;
}

/// Loads by id. `lock` holds the row until the transaction ends.
pub async fn load<E: Entity>(c: &mut PgConnection, id: i64, lock: bool) -> Result<E> {
    let sql = format!(
        "SELECT {} FROM \"{}\" WHERE id = $1{}",
        E::COLUMNS,
        E::NAME,
        if lock { " FOR UPDATE" } else { "" }
    );
    match sqlx::query(AssertSqlSafe(sql)).bind(id).fetch_optional(c).await? {
        Some(row) => Ok(E::from_row(&row)?),
        None => Err(Error::missing(E::NAME)),
    }
}

/// The record, when there is one to look for.
pub async fn load_some<E: Entity>(c: &mut PgConnection, id: Option<i64>, lock: bool) -> Result<Option<E>> {
    match id {
        Some(id) => load(c, id, lock).await.map(Some),
        None => Ok(None),
    }
}

/// Holds these records until the transaction ends, always from the lowest id to
/// the highest: two that want the same ones never wait for each other.
pub async fn lock(c: &mut PgConnection, data: &str, ids: Vec<i64>) -> Result<()> {
    let sql = format!("SELECT id FROM \"{data}\" WHERE id = ANY($1) ORDER BY id FOR UPDATE");
    sqlx::query(AssertSqlSafe(sql)).bind(ids).fetch_all(c).await?;
    Ok(())
}

/// The same for records that are about to be read and held one by one, if there
/// are any. A single one is held too: its data has an order among the others.
pub async fn lock_many(c: &mut PgConnection, data: &str, ids: Vec<i64>) -> Result<()> {
    if ids.is_empty() { Ok(()) } else { lock(c, data, ids).await }
}

pub fn rows<E: Entity>(rows: Vec<PgRow>) -> Result<Vec<E>> {
    Ok(rows.iter().map(E::from_row).collect::<std::result::Result<_, _>>()?)
}

pub fn list<E: Entity>(items: &[E]) -> Value {
    Value::Array(items.iter().map(E::json).collect())
}

pub fn respond(status: u16, body: Value) -> Response {
    let status = StatusCode::from_u16(status).unwrap_or(StatusCode::OK);
    (status, axum::Json(body)).into_response()
}

pub fn no_content() -> Response {
    StatusCode::NO_CONTENT.into_response()
}

/// Replaces ids with the records they point to, in one query.
pub async fn embed<E: Entity>(c: &mut PgConnection, out: &mut Value, field: &str) -> Result<()> {
    let items: &mut [Value] = match out {
        Value::Array(a) => a,
        one => std::slice::from_mut(one),
    };
    let ids: Vec<i64> = items.iter().filter_map(|i| i[field].as_i64()).collect();
    let sql = format!("SELECT {} FROM \"{}\" WHERE id = ANY($1)", E::COLUMNS, E::NAME);
    let found = sqlx::query(AssertSqlSafe(sql)).bind(ids).fetch_all(c).await?;
    let mut by_id = HashMap::new();
    for row in &found {
        by_id.insert(row.try_get::<i64, _>("id")?, E::from_row(row)?.json());
    }
    for item in items {
        if let Some(record) = item[field].as_i64().and_then(|id| by_id.get(&id)) {
            item[field] = record.clone();
        }
    }
    Ok(())
}

// ---------- transactions ----------

type Tx = sqlx::Transaction<'static, sqlx::Postgres>;
const MAX_TRIES: u64 = 50;

/// `serial` is chosen by the compiler: it is on when a decision taken here
/// depends on rows that something else could be changing.
/// Always said: a database can have another one by default.
pub async fn begin(pool: &PgPool, serial: bool) -> Result<Tx> {
    Ok(pool.begin_with(if serial { "BEGIN ISOLATION LEVEL SERIALIZABLE" } else { "BEGIN ISOLATION LEVEL READ COMMITTED" }).await?)
}

/// For reading: every query sees the data as it was at the first one.
pub async fn snapshot(pool: &PgPool) -> Result<Tx> {
    Ok(pool.begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY").await?)
}

/// Commits, or undoes everything. None means: run it again.
pub async fn finish<T>(tx: Tx, result: Result<T>, tries: &mut u64) -> Option<Result<T>> {
    let result = match result {
        Ok(v) => tx.commit().await.map(|_| v).map_err(Error::from),
        Err(e) => {
            drop(tx.rollback().await);
            Err(e)
        }
    };
    match result {
        Err(e) if e.retry && *tries < MAX_TRIES => {
            *tries += 1;
            let mut noise = [0u8; 1];
            let _ = getrandom::fill(&mut noise);
            tokio::time::sleep(Duration::from_millis(u64::from(noise[0]) % (4 * *tries).min(60))).await;
            None
        }
        r => Some(r),
    }
}

// ---------- arithmetic ----------

fn fits(n: Option<i64>) -> Result<i64> {
    n.ok_or_else(|| Error::new(422, "invalid", "a number is too large"))
}
pub fn plus(a: i64, b: i64) -> Result<i64> {
    fits(a.checked_add(b))
}
pub fn minus(a: i64, b: i64) -> Result<i64> {
    fits(a.checked_sub(b))
}
pub fn times(a: i64, b: i64) -> Result<i64> {
    fits(a.checked_mul(b))
}

/// Without decimals, like the database does it: -7 / 2 is -3.
pub fn over(a: i64, b: i64) -> Result<i64> {
    if b == 0 { Err(by_zero()) } else { fits(a.checked_div(b)) }
}
pub fn rest(a: i64, b: i64) -> Result<i64> {
    if b == 0 { Err(by_zero()) } else { Ok(a.wrapping_rem(b)) }
}
fn by_zero() -> Error {
    Error::new(422, "invalid", "this divides by zero")
}
/// Letter by letter, like the database: a Σ is σ also at the end of a word.
pub fn has(text: &str, part: &str) -> bool {
    let lower = |t: &str| t.chars().flat_map(char::to_lowercase).collect::<String>();
    lower(text).contains(&lower(part))
}
/// Two texts made one, as long as a loop does not make it endless.
pub fn joined(text: String) -> Result<String> {
    if text.len() > 1 << 20 { Err(Error::new(422, "invalid", "a text is too long")) } else { Ok(text) }
}

/// What `now` is for a whole route: as precise as what the database keeps.
pub fn this_moment() -> DateTime<Utc> {
    Utc::now().trunc_subsecs(6)
}
/// RFC 3339 ends with the year 9999.
fn writable(t: &DateTime<Utc>) -> bool {
    (0..=9999).contains(&t.year())
}
/// Some seconds after a time, or before if they are negative.
pub fn shift(t: DateTime<Utc>, seconds: i64) -> Result<DateTime<Utc>> {
    let to = chrono::Duration::try_seconds(seconds).and_then(|d| t.checked_add_signed(d));
    to.filter(writable).ok_or_else(|| Error::new(422, "invalid", "a time is too far away"))
}

// ---------- input ----------

pub struct Input {
    values: Map<String, Value>,
    problems: Map<String, Value>,
    from_query: bool,
    strict: bool,
}

impl Input {
    pub fn body(bytes: &[u8]) -> Result<Self> {
        let values = if bytes.is_empty() {
            Map::new()
        } else {
            match serde_json::from_slice(bytes) {
                Ok(Value::Object(m)) => m,
                _ => return Err(Error::new(400, "malformed", "the body must be a JSON object")),
            }
        };
        Ok(Input { values, problems: Map::new(), from_query: false, strict: true })
    }

    pub fn query(q: HashMap<String, String>) -> Self {
        let values = q.into_iter().map(|(k, v)| (k, Value::String(v))).collect();
        Input { values, problems: Map::new(), from_query: true, strict: true }
    }

    /// What a service answered. It may say more than was declared.
    pub fn reply(v: &Value) -> Result<Self> {
        // Even if every field may be missing, an error page is not an answer.
        let values = v.as_object().cloned().ok_or_else(|| Error::new(422, "invalid", "the answer must be a JSON object"))?;
        Ok(Input { values, problems: Map::new(), from_query: false, strict: false })
    }

    fn take<T>(&mut self, name: &str, required: bool, read: impl FnOnce(&Value, bool) -> std::result::Result<T, String>) -> Option<T> {
        match self.values.remove(name) {
            None => {
                if required {
                    self.problems.insert(name.into(), "is required".into());
                }
                None
            }
            Some(v) => match read(&v, self.from_query) {
                Ok(v) => Some(v),
                Err(p) => {
                    self.problems.insert(name.into(), p.into());
                    None
                }
            },
        }
    }

    pub fn text(&mut self, name: &str, required: bool, min: i64, max: i64) -> Option<String> {
        self.take(name, required, |v, _| {
            let s = v.as_str().ok_or("must be text")?;
            if s.contains('\0') {
                return Err("contains an invalid character".into());
            }
            let n = s.chars().count() as i64;
            if n < min || n > max {
                return Err(format!("must have between {min} and {max} characters"));
            }
            Ok(s.to_string())
        })
    }

    pub fn choice(&mut self, name: &str, required: bool, options: &[&str]) -> Option<String> {
        self.take(name, required, |v, _| match v.as_str() {
            Some(s) if options.contains(&s) => Ok(s.to_string()),
            _ => Err(format!("must be one of: {}", options.join(", "))),
        })
    }

    pub fn int(&mut self, name: &str, required: bool, min: i64, max: i64) -> Option<i64> {
        self.take(name, required, |v, q| {
            let n = if q { v.as_str().and_then(|s| s.parse().ok()) } else { v.as_i64() };
            let n = n.ok_or("must be a whole number")?;
            if n < min || n > max {
                return Err(format!("must be between {min} and {max}"));
            }
            Ok(n)
        })
    }

    pub fn bool(&mut self, name: &str, required: bool) -> Option<bool> {
        self.take(name, required, |v, q| {
            let b = if q { v.as_str().and_then(|s| s.parse().ok()) } else { v.as_bool() };
            b.ok_or_else(|| "must be true or false".to_string())
        })
    }

    pub fn time(&mut self, name: &str, required: bool) -> Option<DateTime<Utc>> {
        self.take(name, required, |v, _| {
            v.as_str()
                .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                // As precise as what the database keeps.
                .map(|t| t.with_timezone(&Utc).trunc_subsecs(6))
                .filter(writable)
                .ok_or_else(|| "must be an RFC 3339 time, between the years 0 and 9999 in UTC".to_string())
        })
    }

    pub fn finish(mut self) -> Result<()> {
        if self.strict {
            for name in self.values.keys() {
                self.problems.insert(name.clone(), "is not accepted here".into());
            }
        }
        if self.problems.is_empty() {
            return Ok(());
        }
        Err(Error {
            status: StatusCode::UNPROCESSABLE_ENTITY,
            body: json!({"error": "invalid", "message": "some fields are not valid", "fields": self.problems}),
            retry: false,
            wait: None,
        })
    }
}

pub fn given<T>(v: Option<T>) -> Result<T> {
    v.ok_or_else(|| Error::internal("validated input was absent"))
}

pub fn path_id(path: &HashMap<String, String>, key: &str, what: &str) -> Result<i64> {
    path.get(key).and_then(|s| s.parse().ok()).ok_or_else(|| Error::missing(what))
}

// ---------- secrets and sessions ----------

fn random<const N: usize>() -> Result<[u8; N]> {
    let mut b = [0u8; N];
    getrandom::fill(&mut b).map_err(Error::internal)?;
    Ok(b)
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// How many routes work with secrets at once. Each takes a whole core, 19 MB and a
/// connection to the database, and there must be some left for the others.
fn places() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get() - 1).clamp(1, 4)
}

const MAX_WAIT: Duration = Duration::from_secs(5);

/// A route that works with secrets waits here for its turn, before it takes a connection.
pub async fn turn() -> Result<SemaphorePermit<'static>> {
    static TURNS: OnceLock<Semaphore> = OnceLock::new();
    match tokio::time::timeout(MAX_WAIT, TURNS.get_or_init(|| Semaphore::new(places())).acquire()).await {
        Ok(t) => t.map_err(Error::internal),
        Err(_) => Err(Error { wait: Some(MAX_WAIT.as_secs()), ..Error::new(503, "busy", "too many people are logging in, try again") }),
    }
}

/// Runs what is slow on purpose outside the async threads. Whoever hangs up loses their
/// turn, but not what they started: that is why it is counted here again.
async fn slowly<T: Send + 'static>(work: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    static RUNNING: OnceLock<Arc<Semaphore>> = OnceLock::new();
    let place = RUNNING.get_or_init(|| Arc::new(Semaphore::new(places()))).clone().acquire_owned().await.map_err(Error::internal)?;
    tokio::task::spawn_blocking(move || {
        let _place = place;
        work()
    })
    .await
    .map_err(Error::internal)?
}

fn hash_now(secret: &str) -> Result<String> {
    Ok(argon2::Argon2::default().hash_password(secret.as_bytes()).map_err(Error::internal)?.to_string())
}

pub async fn hash_secret(secret: String) -> Result<String> {
    slowly(move || hash_now(&secret)).await
}

async fn verify_secret(secret: String, stored: Option<String>) -> Result<bool> {
    static DUMMY: OnceLock<String> = OnceLock::new();
    slowly(move || {
        // An unknown user costs the same time as a wrong password.
        let known = stored.is_some();
        let hash = match stored {
            Some(h) => h,
            None => match DUMMY.get() {
                Some(h) => h.clone(),
                None => DUMMY.get_or_init(|| hash_now("dummy").unwrap_or_default()).clone(),
            },
        };
        let ok = PasswordHash::new(&hash)
            .map(|h| argon2::Argon2::default().verify_password(secret.as_bytes(), &h).is_ok())
            .unwrap_or(false);
        Ok(ok && known)
    })
    .await
}

const MAX_LOGINS: u32 = 10;
const LOGIN_WINDOW: Duration = Duration::from_secs(15 * 60);

/// Logins that did not succeed, by account: when the first was, and how many.
/// Only in memory, so each server keeps its own count.
#[derive(Default)]
struct Logins {
    failed: HashMap<[u8; 32], (Instant, u32)>,
    swept: Option<Instant>,
}

impl Logins {
    /// Counts before the password is checked, so that many at once do not get past the limit.
    fn attempt(&mut self, account: [u8; 32], now: Instant) -> std::result::Result<(), Duration> {
        let current = |since: Instant| now.duration_since(since) < LOGIN_WINDOW;
        if self.swept.is_none_or(|t| now.duration_since(t) > Duration::from_secs(60)) {
            self.failed.retain(|_, (since, _)| current(*since));
            self.swept = Some(now);
        }
        let (since, n) = self.failed.entry(account).or_insert((now, 0));
        if !current(*since) {
            (*since, *n) = (now, 0);
        }
        if *n >= MAX_LOGINS {
            return Err(LOGIN_WINDOW - now.duration_since(*since));
        }
        *n += 1;
        Ok(())
    }

    fn succeeded(&mut self, account: &[u8; 32]) {
        self.failed.remove(account);
    }
}

fn logins() -> std::sync::MutexGuard<'static, Logins> {
    static LOGINS: OnceLock<Mutex<Logins>> = OnceLock::new();
    LOGINS.get_or_init(Mutex::default).lock().unwrap_or_else(|e| e.into_inner())
}

/// `sql` selects id and secret of the entity by its key. `hold` locks it if that is still its secret.
pub async fn login(c: &mut PgConnection, kind: &str, sql: &'static str, hold: &'static str, key: String, secret: String) -> Result<String> {
    // An unknown account counts too: the limit must not tell which ones exist.
    let account: [u8; 32] = Sha256::digest(format!("{kind}\0{key}")).into();
    let row = sqlx::query(sql).bind(key).fetch_optional(&mut *c).await?;
    // From here until the secret is checked nothing asks the database: a transaction
    // that has to start again must not count as someone who got it wrong.
    logins().attempt(account, Instant::now()).map_err(|left| Error {
        wait: Some(left.as_secs() + 1),
        ..Error::new(429, "too_many", "too many failed logins, try again later")
    })?;
    let (id, stored) = match &row {
        Some(r) => (r.try_get::<i64, _>(0)?, Some(r.try_get::<String, _>(1)?)),
        None => (0, None),
    };
    let wrong = || Error::new(401, "unauthenticated", "wrong credentials");
    if !verify_secret(secret, stored.clone()).await? {
        return Err(wrong());
    }
    logins().succeeded(&account);
    // Checking takes a while. If the secret changed meanwhile, its sessions are already
    // closed, and this one would stay open.
    if sqlx::query(hold).bind(id).bind(stored).execute(&mut *c).await?.rows_affected() == 0 {
        return Err(wrong());
    }
    let token = hex(&random::<32>()?);
    sqlx::query("INSERT INTO imprint_sessions (token, kind, owner, expires) VALUES ($1, $2, $3, now() + interval '30 days')")
        .bind(hex(&Sha256::digest(token.as_bytes())))
        .bind(kind)
        .bind(id)
        .execute(c)
        .await?;
    Ok(token)
}

/// Expired sessions no longer open anything; this is only so that they do not pile up.
/// Not in `login`: looking at all of them there makes isolated logins start again.
async fn sweep(pool: PgPool) {
    loop {
        if let Err(e) = sqlx::query("DELETE FROM imprint_sessions WHERE expires < now()").execute(&pool).await {
            eprintln!("removing expired sessions: {e}");
        }
        tokio::time::sleep(Duration::from_secs(3600)).await;
    }
}

fn token_hash(headers: &HeaderMap) -> Result<String> {
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.strip_prefix("Bearer "))
        .ok_or_else(Error::unauthenticated)?;
    Ok(hex(&Sha256::digest(token.trim().as_bytes())))
}

pub async fn authenticate<E: Entity>(c: &mut PgConnection, headers: &HeaderMap, lock: bool) -> Result<E> {
    let hash = token_hash(headers)?;
    let id: Option<i64> = sqlx::query_scalar("SELECT owner FROM imprint_sessions WHERE token = $1 AND kind = $2 AND expires > now()")
        .bind(hash)
        .bind(E::NAME)
        .fetch_optional(&mut *c)
        .await?;
    let id = id.ok_or_else(Error::unauthenticated)?;
    load(c, id, lock).await.map_err(|e| if e.status == StatusCode::NOT_FOUND { Error::unauthenticated() } else { e })
}

pub async fn logout(c: &mut PgConnection, headers: &HeaderMap) -> Result<()> {
    sqlx::query("DELETE FROM imprint_sessions WHERE token = $1").bind(token_hash(headers)?).execute(c).await?;
    Ok(())
}

/// After its secret changes, whoever got in with the old one is out. `asking` is who changes it: that session stays.
pub async fn close_sessions(c: &mut PgConnection, kind: &str, owner: i64, asking: Option<&HeaderMap>) -> Result<()> {
    let stays = asking.map(token_hash).transpose()?;
    sqlx::query("DELETE FROM imprint_sessions WHERE kind = $1 AND owner = $2 AND token IS DISTINCT FROM $3")
        .bind(kind)
        .bind(owner)
        .bind(stays)
        .execute(c)
        .await?;
    Ok(())
}

// ---------- later: the outbox ----------

/// What to run when the answer arrives, and the values it needs.
pub type Then = Option<(&'static str, Value)>;

pub type Resumed<'a> = std::pin::Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>>;
/// `reply` is None when the service refused.
pub type Resume = for<'a> fn(&'a mut PgConnection, &'a str, &'a Value, Option<&'a Value>) -> Resumed<'a>;

/// Whether an answer has what its service declares.
pub type Valid = fn(&str, &str, &Value) -> Result<()>;

/// What the program does with the answers of its services.
pub struct Later {
    pub resume: Resume,
    pub valid: Valid,
    /// The names `resume` knows.
    pub keys: &'static [&'static str],
}

/// Saved in the same transaction as the data, so both exist or neither does.
pub async fn later(c: &mut PgConnection, service: &str, action: &str, payload: Value, then: Then) -> Result<()> {
    let (resume, state) = then.unzip();
    sqlx::query("INSERT INTO imprint_outbox (service, action, payload, resume, state) VALUES ($1, $2, $3, $4, $5)")
        .bind(service)
        .bind(action)
        .bind(payload)
        .bind(resume)
        .bind(state)
        .execute(c)
        .await?;
    Ok(())
}

pub fn captured<T: serde::de::DeserializeOwned>(state: &Value, name: &str) -> Result<T> {
    serde_json::from_value(state[name].clone()).map_err(|e| Error::internal(format!("saved value {name}: {e}")))
}

const MAX_ATTEMPTS: i32 = 12;
const WORKERS: usize = 4;

struct Service {
    url: String,
    token: Option<String>,
}

struct Mailroom {
    pool: PgPool,
    http: reqwest::Client,
    services: HashMap<String, Service>,
    program: Later,
}

enum Answer {
    Accepted(Value),
    Refused(Value),
    /// Nobody knows whether it happened: ask again with the same key.
    Unknown(String),
}

impl Answer {
    /// An answer that breaks what the service declares tells nothing, whether or not someone waits for it.
    fn checked(self, useless: impl Fn(&Value) -> Option<String>) -> Self {
        match self {
            Answer::Accepted(r) => match useless(&r) {
                Some(why) => Answer::Unknown(why),
                None => Answer::Accepted(r),
            },
            a => a,
        }
    }
}

impl Mailroom {
    async fn ask(&self, id: i64, service: &str, action: &str, payload: &Value) -> Answer {
        let Some(s) = self.services.get(service) else { return Answer::Unknown("no address".into()) };
        let url = format!("{}/{action}", s.url.trim_end_matches('/'));
        let mut req = self.http.post(url).header("Idempotency-Key", id.to_string()).json(payload);
        if let Some(t) = &s.token {
            req = req.bearer_auth(t);
        }
        let r = match req.send().await {
            Ok(r) => r,
            Err(e) => return Answer::Unknown(e.without_url().to_string()),
        };
        let status = r.status();
        let body = match r.bytes().await {
            Ok(b) => serde_json::from_slice(&b).unwrap_or(Value::Null),
            Err(e) => return Answer::Unknown(e.without_url().to_string()),
        };
        // Only these two are a "no". Others, such as 401 or 404, usually mean
        // a wrong setting, and must not be taken for a refused payment.
        match status.as_u16() {
            200..=299 => Answer::Accepted(body),
            402 | 422 => Answer::Refused(body),
            _ => Answer::Unknown(format!("answered {status}")),
        }
    }

    async fn one(&self) -> std::result::Result<bool, sqlx::Error> {
        let names: Vec<&String> = self.services.keys().collect();
        // Claiming pushes next_try forward and commits: no transaction is open during
        // the call, and if this process dies the job becomes available again.
        let row = sqlx::query(
            "UPDATE imprint_outbox SET attempts = attempts + 1, next_try = now() + interval '60 seconds' \
             WHERE id = (SELECT id FROM imprint_outbox WHERE done IS NULL AND (attempts < $1 OR resume IS NOT NULL) AND next_try <= now() \
                         AND (resume IS NULL OR resume = ANY($3)) AND service = ANY($2) ORDER BY next_try LIMIT 1 FOR UPDATE SKIP LOCKED) \
             RETURNING id, service, action, payload, attempts, resume, state, accepted, reply",
        )
        .bind(MAX_ATTEMPTS)
        .bind(names)
        .bind(self.program.keys)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else { return Ok(false) };
        let (id, service, action): (i64, String, String) = (row.try_get(0)?, row.try_get(1)?, row.try_get(2)?);
        let (payload, attempts, resume): (Value, i32, Option<String>) = (row.try_get(3)?, row.try_get(4)?, row.try_get(5)?);
        let known: Option<bool> = row.try_get(7)?;

        // An answer that was already saved is not asked for again, unless it
        // turns out to be useless. The key is the same, so nothing happens twice.
        let useless = |r: &Value| (self.program.valid)(&service, &action, r).err().map(|e| format!("the answer is not valid: {}", e.body));
        let saved = match known {
            Some(true) => Some(Answer::Accepted(row.try_get(8)?)).filter(|a| !matches!(a, Answer::Accepted(r) if useless(r).is_some())),
            Some(false) => Some(Answer::Refused(row.try_get(8)?)),
            None => None,
        };
        let fresh = saved.is_none();
        let answer = match saved {
            Some(a) => a,
            None => self.ask(id, &service, &action, &payload).await.checked(useless),
        };
        let failure = match (answer, resume) {
            (Answer::Unknown(why), _) => Some(why),
            (Answer::Refused(_), None) => Some("refused".into()),
            (Answer::Accepted(_), None) => {
                sqlx::query("UPDATE imprint_outbox SET done = now(), last_error = NULL WHERE id = $1").bind(id).execute(&self.pool).await?;
                None
            }
            (a, Some(key)) => {
                let (accepted, reply) = match a {
                    Answer::Accepted(r) => (true, r),
                    Answer::Refused(r) => (false, r),
                    Answer::Unknown(_) => return Ok(true),
                };
                if fresh {
                    sqlx::query("UPDATE imprint_outbox SET accepted = $2, reply = $3 WHERE id = $1").bind(id).bind(accepted).bind(&reply).execute(&self.pool).await?;
                }
                let state: Value = row.try_get(6)?;
                self.go_on(id, &key, &state, accepted.then_some(&reply)).await.err().map(|e| e.body.to_string())
            }
        };
        if let Some(why) = failure {
            eprintln!("later {service}.{action} #{id}, attempt {attempts}: {why}");
            sqlx::query("UPDATE imprint_outbox SET last_error = $2, next_try = now() + least(power(2, least(attempts, 13) - 1), 3600) * interval '1 second' WHERE id = $1")
                .bind(id)
                .bind(why)
                .execute(&self.pool)
                .await?;
        }
        Ok(true)
    }

    /// Runs what follows an answer. The job is closed in the same transaction,
    /// so its effects happen exactly once.
    async fn go_on(&self, id: i64, key: &str, state: &Value, reply: Option<&Value>) -> Result<()> {
        let mut tries = 0;
        loop {
            let mut tx = begin(&self.pool, true).await?;
            let r = self.close(&mut tx, id, key, state, reply).await;
            if let Some(r) = finish(tx, r, &mut tries).await {
                return r;
            }
        }
    }

    async fn close(&self, c: &mut PgConnection, id: i64, key: &str, state: &Value, reply: Option<&Value>) -> Result<()> {
        let mine = sqlx::query("UPDATE imprint_outbox SET done = now(), last_error = NULL WHERE id = $1 AND done IS NULL").bind(id).execute(&mut *c).await?;
        if mine.rows_affected() == 0 {
            return Ok(());
        }
        (self.program.resume)(c, key, state, reply).await
    }

    async fn work(self: std::sync::Arc<Self>) {
        loop {
            match self.one().await {
                Ok(true) => continue,
                Ok(false) => {}
                Err(e) => eprintln!("later: {e}"),
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }
}

// ---------- startup ----------

const SYSTEM_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS imprint_sessions (token text PRIMARY KEY, kind text NOT NULL, owner bigint NOT NULL, expires timestamptz NOT NULL);
CREATE TABLE IF NOT EXISTS imprint_outbox (id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY, service text NOT NULL, action text NOT NULL,
  payload jsonb NOT NULL, attempts int NOT NULL DEFAULT 0, next_try timestamptz NOT NULL DEFAULT now(), done timestamptz, last_error text);
ALTER TABLE imprint_outbox ADD COLUMN IF NOT EXISTS resume text, ADD COLUMN IF NOT EXISTS state jsonb,
  ADD COLUMN IF NOT EXISTS accepted bool, ADD COLUMN IF NOT EXISTS reply jsonb;
CREATE INDEX IF NOT EXISTS imprint_outbox_pending ON imprint_outbox (next_try) WHERE done IS NULL;
CREATE TABLE IF NOT EXISTS imprint_schema (only_one bool PRIMARY KEY DEFAULT true CHECK (only_one), definition text NOT NULL);
"#;

type Fail = Box<dyn std::error::Error>;

/// Whether this server can do its work, which takes a database that answers.
pub async fn health(axum::extract::State(pool): axum::extract::State<PgPool>) -> Response {
    match tokio::time::timeout(Duration::from_secs(5), sqlx::query("SELECT 1").execute(&pool)).await {
        Ok(Ok(_)) => respond(200, json!({"status": "ok"})),
        _ => Error::new(503, "unavailable", "the database does not answer").into_response(),
    }
}

/// How long the requests under way have to finish once the server is told to stop.
/// Docker, among others, kills it after 10 seconds.
const LAST_CALL: Duration = Duration::from_secs(8);

/// Ctrl+C, or the signal that Docker, systemd and the like send.
async fn told_to_stop() {
    #[cfg(unix)]
    if let Ok(mut term) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
        }
        return;
    }
    drop(tokio::signal::ctrl_c().await);
}

/// Whether what is sent to the database may cross a network without encryption.
fn exposed(db: &PgConnectOptions) -> bool {
    let host = db.get_host();
    let here = db.get_socket().is_some() || host.starts_with('/') || matches!(host, "localhost" | "127.0.0.1" | "::1" | "[::1]");
    !here && matches!(db.get_ssl_mode(), PgSslMode::Disable | PgSslMode::Allow | PgSslMode::Prefer)
}

/// Runs the program: serves it, moves its database when asked to `migrate`, or shows what it has with `data`.
pub async fn serve(tables: Vec<schema::Table>, services: &[&str], program: Later, routes: impl FnOnce(PgPool) -> axum::Router) -> std::result::Result<(), Fail> {
    let db = std::env::var("DATABASE_URL").map_err(|_| "DATABASE_URL is not set")?;
    // Always connected under its name, so that a migration knows it is here.
    let known = db.parse::<PgConnectOptions>()?.application_name(schema::SERVER);
    if exposed(&known) {
        eprintln!("warning: the connection to the database may not be encrypted; add sslmode=verify-full to DATABASE_URL, or at least sslmode=require");
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.split_first() {
        None => {}
        Some((a, rest)) if a == "migrate" => {
            if !schema::migrate(&db, SYSTEM_SCHEMA, &tables, rest).await? {
                std::process::exit(1);
            }
            return Ok(());
        }
        // Not under the name of a server, because it is not one.
        Some((a, rest)) if a == "data" => return data::data(&db.parse()?, &tables, rest).await,
        Some((a, _)) => return Err(format!("unknown command {a}; there is: migrate, data").into()),
    }
    let port: u16 = std::env::var("PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(8080);
    let host = std::env::var("HOST").unwrap_or_else(|_| "127.0.0.1".into());
    let pool = PgPoolOptions::new().max_connections(10).min_connections(1).connect_with(known).await?;
    schema::prepare(&pool, SYSTEM_SCHEMA, &tables).await?;
    // Without `IS NOT NULL`, a program with no keys would count the calls that nothing follows: anything is `<> ALL` of none.
    let orphans = sqlx::query("SELECT service, action, count(*) FROM imprint_outbox WHERE done IS NULL AND resume IS NOT NULL AND resume <> ALL($1) GROUP BY 1, 2 ORDER BY 1, 2")
        .bind(program.keys)
        .fetch_all(&pool)
        .await?;
    for o in orphans {
        let (service, action, n): (String, String, i64) = (o.try_get(0)?, o.try_get(1)?, o.try_get(2)?);
        eprintln!("{n} calls to {service}.{action} wait: this program no longer has what an earlier version did with the answer");
    }

    tokio::spawn(sweep(pool.clone()));

    let mut known = HashMap::new();
    for s in services {
        let var = format!("{}_URL", s.to_uppercase());
        match std::env::var(&var) {
            Ok(url) => {
                let token = std::env::var(format!("{}_TOKEN", s.to_uppercase())).ok();
                known.insert(s.to_string(), Service { url, token });
            }
            Err(_) => eprintln!("{var} is not set: calls to {s} are saved and will wait"),
        }
    }
    if !known.is_empty() {
        let http = reqwest::Client::builder().timeout(Duration::from_secs(20)).build()?;
        let room = std::sync::Arc::new(Mailroom { pool: pool.clone(), http, services: known, program });
        for _ in 0..WORKERS {
            tokio::spawn(room.clone().work());
        }
    }

    let listener = tokio::net::TcpListener::bind((host.as_str(), port)).await?;
    println!("listening on http://{}", listener.local_addr()?);
    let (stop, mut stopping) = tokio::sync::watch::channel(());
    let server = axum::serve(listener, routes(pool)).with_graceful_shutdown(async move {
        told_to_stop().await;
        drop(stop);
    });
    tokio::select! {
        r = server => r?,
        _ = async {
            drop(stopping.changed().await);
            tokio::time::sleep(LAST_CALL).await;
        } => eprintln!("stopped with requests still under way"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An answer whose only field may be missing.
    fn optional(v: Value) -> bool {
        Input::reply(&v).and_then(|mut i| {
            i.text("receipt", false, 1, 200);
            i.finish()
        }).is_ok()
    }

    #[test]
    fn only_accepted_answers_are_checked() {
        let useless = |v: &Value| (!optional(v.clone())).then(|| "no".to_string());
        assert!(matches!(Answer::Accepted(json!([])).checked(useless), Answer::Unknown(_)));
        assert!(matches!(Answer::Accepted(json!({})).checked(useless), Answer::Accepted(_)));
        assert!(matches!(Answer::Refused(Value::Null).checked(useless), Answer::Refused(_)));
    }

    #[test]
    fn warns_of_a_database_far_away_without_encryption() {
        let seen = |url: &str| exposed(&url.parse().unwrap());
        assert!(seen("postgres://a@db.example.com/x"));
        assert!(seen("postgres://a@db.example.com/x?sslmode=disable"));
        assert!(!seen("postgres://a@db.example.com/x?sslmode=require"));
        assert!(!seen("postgres://a@db.example.com/x?sslmode=verify-full"));
        assert!(!seen("postgres://localhost/x"));
        assert!(!seen("postgres://a@127.0.0.1/x"));
        assert!(!seen("postgres:///x?host=/tmp"));
    }

    #[test]
    fn failed_logins_are_limited_by_account() {
        let (mut l, start) = (Logins::default(), Instant::now());
        let (ana, leo) = ([1; 32], [2; 32]);
        for _ in 0..MAX_LOGINS {
            assert!(l.attempt(ana, start).is_ok());
        }
        assert_eq!(l.attempt(ana, start + Duration::from_secs(60)), Err(LOGIN_WINDOW - Duration::from_secs(60)));
        assert!(l.attempt(leo, start).is_ok());
        assert!(l.attempt(ana, start + LOGIN_WINDOW).is_ok());
        // What has expired does not stay in memory.
        assert!(!l.failed.contains_key(&leo));
    }

    #[test]
    fn a_login_that_works_starts_the_count_again() {
        let (mut l, now) = (Logins::default(), Instant::now());
        for _ in 0..3 * MAX_LOGINS {
            assert!(l.attempt([1; 32], now).is_ok());
            l.succeeded(&[1; 32]);
        }
    }

    #[test]
    fn only_an_object_is_an_answer() {
        assert!(optional(json!({})));
        assert!(optional(json!({"receipt": "r", "more": [1]})));
        for bad in [Value::Null, json!([]), json!("ok"), json!(1), json!({"receipt": 1})] {
            assert!(!optional(bad.clone()), "{bad}");
        }
    }
}
