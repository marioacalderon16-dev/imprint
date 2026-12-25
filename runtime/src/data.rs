//! What a database has, for `imprint window`. It only looks, except to empty it or
//! delete it, and then it has to be told which one by its name.
use crate::Fail;
use crate::schema::{Kind, LOCK, Table, quoted, stored};
use sqlx::postgres::{PgConnectOptions, PgConnection};
use sqlx::{AssertSqlSafe, Connection, Row};

const PAGE: i64 = 50;
/// Characters of a value that are shown.
const LONG: usize = 200;
/// Where a database is deleted from: not from itself.
const OUTSIDE: &str = "postgres";

/// A line for each record, as `COPY` writes them: a tab between values, and `\N` for none.
fn line<'a>(values: impl IntoIterator<Item = Option<&'a str>>) -> String {
    let one = |v: Option<&str>| v.map_or("\\N".into(), |v| v.replace('\\', "\\\\").replace('\t', "\\t").replace('\n', "\\n").replace('\r', "\\r"));
    values.into_iter().map(one).collect::<Vec<_>>().join("\t")
}

async fn known(c: &mut PgConnection, tables: &[Table]) -> Result<Vec<Table>, Fail> {
    if !sqlx::query_scalar::<_, bool>("SELECT to_regclass('imprint_schema') IS NOT NULL").fetch_one(&mut *c).await? {
        return Ok(vec![]);
    }
    Ok(stored(c, tables).await?.unwrap_or_default())
}

/// `data`, `data show <Data> <page>`, `data empty <database>` or `data delete <database>`.
pub(crate) async fn data(db: &PgConnectOptions, tables: &[Table], args: &[String]) -> Result<(), Fail> {
    let mut c = PgConnection::connect_with(db).await?;
    let name: String = sqlx::query_scalar("SELECT current_database()::text").fetch_one(&mut c).await?;
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let this = |said: &str| if said == name { Ok(()) } else { Err(Fail::from(format!("this database is {name}, not {said}; nothing was changed"))) };
    match args[..] {
        [] => list(&mut c, db, &name, tables).await,
        ["show", table, page] => show(&mut c, tables, table, page.parse()?).await,
        ["empty", said] => {
            this(said)?;
            empty(&mut c, tables).await
        }
        ["delete", said] => {
            this(said)?;
            if name == OUTSIDE {
                return Err(format!("{OUTSIDE} is the database that others are deleted from, so it cannot be deleted").into());
            }
            c.close().await?;
            let mut c = PgConnection::connect_with(&db.clone().database(OUTSIDE)).await?;
            // If someone else is using it, the database refuses.
            sqlx::raw_sql(AssertSqlSafe(format!("DROP DATABASE \"{}\"", name.replace('"', "\"\"")))).execute(&mut c).await?;
            Ok(())
        }
        _ => Err("there is: data, data show <Data> <page>, data empty <database>, data delete <database>".into()),
    }
}

/// The database and where it is; then each table, its records and whose it is.
async fn list(c: &mut PgConnection, db: &PgConnectOptions, name: &str, tables: &[Table]) -> Result<(), Fail> {
    let mut tx = c.begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY").await?;
    let known = known(&mut tx, tables).await?;
    println!("{}", line([Some(name), Some(db.get_host())]));
    let all = sqlx::query(
        "SELECT n.nspname::text, c.relname::text, n.nspname = current_schema() FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE c.relkind IN ('r', 'p') AND NOT c.relispartition AND n.nspname <> 'information_schema' AND n.nspname !~ '^pg_' ORDER BY 1, 2",
    );
    for t in all.fetch_all(&mut *tx).await? {
        let (space, table, here): (String, String, Option<bool>) = (t.try_get(0)?, t.try_get(1)?, t.try_get(2)?);
        let here = here == Some(true);
        let whose = match &table {
            t if here && known.iter().any(|k| k.name == *t) => "program",
            t if here && matches!(t.as_str(), "imprint_schema" | "imprint_sessions" | "imprint_outbox") => "imprint",
            _ => "other",
        };
        let [s, t] = [&space, &table].map(|x| x.replace('"', "\"\""));
        let n: i64 = sqlx::query_scalar(AssertSqlSafe(format!("SELECT count(*) FROM \"{s}\".\"{t}\""))).fetch_one(&mut *tx).await?;
        let shown = if here { table } else { format!("{space}.{table}") };
        println!("{}", line([Some(shown.as_str()), Some(&n.to_string()), Some(whose)]));
    }
    Ok(())
}

/// The names of the columns, and then the records, newest first.
async fn show(c: &mut PgConnection, tables: &[Table], table: &str, page: i64) -> Result<(), Fail> {
    let mut tx = c.begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY").await?;
    let known = known(&mut tx, tables).await?;
    let t = known.iter().find(|t| t.name == table).ok_or(format!("the database has no {table}"))?;
    let short = |c: &str| format!("left(\"{c}\"::text, {})", LONG + 1);
    let mut names = vec!["id", "created"];
    let mut values: Vec<String> = names.iter().map(|c| short(c)).collect();
    for f in &t.fields {
        names.push(&f.name);
        // Not even its hash is shown.
        values.push(if matches!(f.kind, Kind::Secret(..)) { format!("CASE WHEN \"{}\" IS NOT NULL THEN '(secret)' END", f.name) } else { short(&f.name) });
    }
    println!("{}", line(names.iter().map(|n| Some(*n))));
    let skip = (page.max(1) - 1).saturating_mul(PAGE);
    let sql = format!("SELECT {} FROM \"{}\" ORDER BY id DESC LIMIT {PAGE} OFFSET {skip}", values.join(", "), t.name);
    for r in sqlx::query(AssertSqlSafe(sql)).fetch_all(&mut *tx).await? {
        let mut record = vec![];
        for n in 0..names.len() {
            let v: Option<String> = r.try_get(n)?;
            record.push(v.map(|v| if v.chars().count() > LONG { v.chars().take(LONG).chain(['…']).collect() } else { v }));
        }
        println!("{}", line(record.iter().map(|v| v.as_deref())));
    }
    Ok(())
}

/// The tables stay, and what is not of this program is not touched.
async fn empty(c: &mut PgConnection, tables: &[Table]) -> Result<(), Fail> {
    let mut tx = c.begin_with("BEGIN ISOLATION LEVEL READ COMMITTED").await?;
    sqlx::raw_sql("SET LOCAL lock_timeout = '10s'").execute(&mut *tx).await?;
    sqlx::query(LOCK).execute(&mut *tx).await?;
    let mut names: Vec<String> = known(&mut tx, tables).await?.into_iter().map(|t| t.name).collect();
    if names.is_empty() {
        return Err("this database has nothing of an Imprint program".into());
    }
    names.extend(["imprint_sessions".into(), "imprint_outbox".into()]);
    // Without CASCADE: if a table of someone else points here, the database refuses.
    sqlx::raw_sql(AssertSqlSafe(format!("TRUNCATE {} RESTART IDENTITY", quoted(&names)))).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}
