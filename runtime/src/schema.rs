//! The tables of a program: how they are created, and how a database moves
//! from the ones it has to the ones a new version declares.
use crate::Fail;
use serde::{Deserialize, Serialize};
use sqlx::postgres::{PgConnection, PgPool};
use sqlx::{AssertSqlSafe, Connection};
use std::collections::BTreeSet;
use std::fmt::Write;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Kind {
    Text(i64, i64),
    Int(i64, i64),
    Secret(i64, i64),
    Bool,
    Time,
    Choice(Vec<String>),
    Ref(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Column {
    pub name: String,
    /// The name it had before. The database only remembers the current one.
    #[serde(skip)]
    pub was: Option<String>,
    pub kind: Kind,
    pub opt: bool,
    /// As SQL.
    pub default: Option<String>,
    pub unique: bool,
    pub cascade: bool,
    /// What the records that are already there will have in it.
    #[serde(skip)]
    pub fill: Option<Fill>,
}

/// A calculation over each record, with the names the program uses.
#[derive(Debug, Clone)]
pub struct Fill {
    pub value: String,
    /// It gives a time as a number of seconds.
    pub epoch: bool,
    /// Whether there may be none, the data, and when it is the one. They are called j1, j2...
    pub joins: Vec<(bool, String, String)>,
    /// The data and field of all it looks at.
    pub uses: Vec<(String, String)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Table {
    pub name: String,
    #[serde(skip)]
    pub was: Option<String>,
    pub fields: Vec<Column>,
    pub uniques: Vec<Vec<String>>,
}

impl Kind {
    fn sql(&self) -> &'static str {
        match self {
            Kind::Text(..) | Kind::Secret(..) | Kind::Choice(_) => "text",
            Kind::Int(..) | Kind::Ref(_) => "bigint",
            Kind::Bool => "boolean",
            Kind::Time => "timestamptz",
        }
    }

    /// What the database checks of every value.
    fn rule(&self, c: &str) -> Option<String> {
        match self {
            Kind::Text(a, b) => Some(format!("char_length(\"{c}\") BETWEEN {a} AND {b}")),
            Kind::Int(a, b) => Some(format!("\"{c}\" BETWEEN {a} AND {b}")),
            Kind::Choice(o) => Some(format!("\"{c}\" IN ({})", o.iter().map(|x| format!("'{x}'")).collect::<Vec<_>>().join(", "))),
            _ => None,
        }
    }

    /// Whether everything this accepts is accepted by `new`. None: they are different types.
    fn fits(&self, new: &Kind) -> Option<bool> {
        match (self, new) {
            (Kind::Text(a, b), Kind::Text(c, d)) | (Kind::Int(a, b), Kind::Int(c, d)) => Some(c <= a && d >= b),
            // Only hashes are left, so the new length is for the next ones.
            (Kind::Secret(..), Kind::Secret(..)) => Some(true),
            (Kind::Choice(a), Kind::Choice(b)) => Some(a.iter().all(|x| b.contains(x))),
            (a, b) => (a == b).then_some(true),
        }
    }
}

/// How a column of one type becomes one of another: what its values must be
/// like, and the new value. None: it cannot.
fn convert(from: &Kind, to: &Kind, c: &str) -> Option<(String, String)> {
    let col = format!("\"{c}\"");
    Some(match (from, to) {
        (Kind::Int(..), Kind::Text(a, b)) => (format!("char_length({col}::text) BETWEEN {a} AND {b}"), format!("{col}::text")),
        (Kind::Choice(_), Kind::Text(..)) | (Kind::Text(..), Kind::Choice(_)) => (to.rule(c)?, col),
        // Only what an Int looks like: from any other text there would be no way back.
        (Kind::Text(..), Kind::Int(a, b)) => {
            let when = |then: &str, other: &str| format!("CASE WHEN {col} ~ '^(0|-?[1-9][0-9]{{0,18}})$' THEN {then} ELSE {other} END");
            // What is none stays so. An Int has at most 19 digits, and numeric is not endless.
            let fits = when(&format!("{col}::numeric BETWEEN {a} AND {b}"), &format!("{col} IS NULL"));
            let value = format!("CASE WHEN {fits} THEN {col}::bigint END");
            (fits, value)
        }
        _ => return None,
    })
}

impl Fill {
    /// The `id` of each record, `v` as it was calculated and `w` as it is saved.
    /// `table` says where to take each data from, with the names the program uses.
    fn sql<E>(&self, data: &str, f: &Column, table: impl Fn(&str) -> Result<String, E>) -> Result<String, E> {
        let mut from = format!("{} \"{data}\"", table(data)?);
        for (n, (maybe, to, on)) in self.joins.iter().enumerate() {
            write!(from, " {}JOIN {} j{} ON {on}", if *maybe { "LEFT " } else { "" }, table(to)?, n + 1).ok();
        }
        let value = match &f.kind {
            Kind::Int(..) | Kind::Ref(_) => "v::bigint",
            Kind::Time if self.epoch => "timestamptz 'epoch' + floor(v)::bigint * interval '1 second' + ((v - floor(v)) * 1000000)::int * interval '1 microsecond'",
            _ => "v",
        };
        let value = self.rule(f).map_or(value.to_string(), |r| format!("CASE WHEN {r} THEN {value} END"));
        let value = f.default.as_ref().map_or(value.clone(), |d| format!("coalesce({value}, {d})"));
        Ok(format!("(SELECT id, v, {value} AS w FROM (SELECT \"{data}\".id AS id, {} AS v FROM {from}) y)", self.value))
    }
    fn rule(&self, f: &Column) -> Option<String> {
        if self.epoch { Some("v >= -62167219200 AND v < 253402300800".into()) } else { f.kind.rule("v") }
    }
}

impl std::fmt::Display for Kind {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Kind::Text(a, b) => write!(f, "Text({a}..{b})"),
            Kind::Int(i64::MIN, i64::MAX) => write!(f, "Int"),
            Kind::Int(a, b) => write!(f, "Int({a}..{b})"),
            Kind::Secret(..) => write!(f, "Secret"),
            Kind::Bool => write!(f, "Bool"),
            Kind::Time => write!(f, "Time"),
            Kind::Choice(o) => write!(f, "Choice({})", o.join(", ")),
            Kind::Ref(d) => write!(f, "{d}"),
        }
    }
}

impl Column {
    fn sql(&self) -> String {
        let mut out = format!("\"{}\" {}{}", self.name, self.kind.sql(), if self.opt { "" } else { " NOT NULL" });
        if let Some(d) = &self.default {
            write!(out, " DEFAULT {d}").ok();
        }
        if let Some(r) = self.kind.rule(&self.name) {
            write!(out, " CHECK ({r})").ok();
        }
        out
    }

    fn link(&self, table: &str) -> Option<String> {
        let Kind::Ref(to) = &self.kind else { return None };
        let rule = if self.cascade { " ON DELETE CASCADE" } else { "" };
        Some(format!("ALTER TABLE \"{table}\" ADD FOREIGN KEY (\"{}\") REFERENCES \"{to}\" (id){rule};\n", self.name))
    }

    fn index(&self, table: &str) -> String {
        format!("CREATE INDEX ON \"{table}\" (\"{}\");\n", self.name)
    }
}

fn unique_name(table: &str, cols: &[String]) -> String {
    format!("\"unique:{table}:{}\"", cols.join(","))
}

pub(crate) fn quoted(cols: &[String]) -> String {
    cols.iter().map(|c| format!("\"{c}\"")).collect::<Vec<_>>().join(", ")
}

impl Table {
    /// The table, and what ties it to others once they all exist.
    fn sql(&self) -> (String, String) {
        let n = &self.name;
        let (mut table, mut links) = (String::new(), String::new());
        write!(table, "CREATE TABLE \"{n}\" (\n  id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,\n  created timestamptz NOT NULL DEFAULT now()").ok();
        for f in &self.fields {
            write!(table, ",\n  {}", f.sql()).ok();
            if f.unique {
                let c = std::slice::from_ref(&f.name);
                write!(table, ",\n  CONSTRAINT {} UNIQUE ({})", unique_name(n, c), quoted(c)).ok();
            }
            if let Some(l) = f.link(n) {
                links.push_str(&l);
                links.push_str(&f.index(n));
            }
        }
        for u in &self.uniques {
            write!(table, ",\n  CONSTRAINT {} UNIQUE ({})", unique_name(n, u), quoted(u)).ok();
        }
        table.push_str("\n);\n");
        (table, links)
    }

    fn all_uniques(&self) -> Vec<Vec<String>> {
        self.fields.iter().filter(|f| f.unique).map(|f| vec![f.name.clone()]).chain(self.uniques.iter().cloned()).collect()
    }
}

/// Databases created before migrations existed stored exactly this text.
fn create(tables: &[Table]) -> String {
    let (tables, links): (Vec<_>, Vec<_>) = tables.iter().map(Table::sql).unzip();
    tables.concat() + &links.concat()
}

/// Whether such a text is of these tables, whatever the order they are declared in.
fn is_old(known: &str, tables: &[Table]) -> bool {
    let parts = |sql: &str| {
        let mut all: Vec<String> = sql.split(";\n").map(String::from).collect();
        all.sort();
        all
    };
    parts(known) == parts(&create(tables))
}

// ---------- the plan ----------

#[derive(Debug, Default)]
struct Step {
    what: String,
    /// Each counts the records in the way, and says what is wrong with them.
    tests: Vec<(String, String)>,
    /// What to write after --drop, and how to count what would be lost.
    drop: Option<(String, String)>,
    /// Calls to services that are waiting may need what this touches.
    quiet: bool,
    /// A server of the previous version would fail, or do what it did not, after this.
    stop: bool,
    /// Why it can never be done.
    refused: Option<String>,
}

#[derive(Debug, Default)]
struct Plan {
    steps: Vec<Step>,
    /// SQL, each with its turn: what goes away, new names, new things, changes, ties.
    ops: Vec<(u8, String)>,
}

const GONE: u8 = 0;
const GONE_TABLES: u8 = 1;
const NAMES: u8 = 2;
const NEW: u8 = 3;
const CHANGED: u8 = 4;
const FILLED: u8 = 5;
const TIES: u8 = 6;

/// Drops the constraints of one type that only look at one column. Postgres
/// chose their names, and keeps them when the column changes its own.
fn drop_constraints(table: &str, column: &str, kind: char) -> String {
    format!(
        "DO $$ DECLARE r record; BEGIN FOR r IN SELECT conname FROM pg_constraint c JOIN pg_attribute a ON a.attrelid = c.conrelid AND c.conkey = ARRAY[a.attnum] \
         WHERE c.conrelid = '\"{table}\"'::regclass AND c.contype = '{kind}' AND a.attname = '{column}' \
         LOOP EXECUTE format('ALTER TABLE \"{table}\" DROP CONSTRAINT %I', r.conname); END LOOP; END $$;"
    )
}

/// The column a field comes from: its own name wins over `was`.
fn came<'a>(o: &'a Table, f: &Column) -> Option<&'a Column> {
    o.fields.iter().find(|x| x.name == f.name).or_else(|| o.fields.iter().find(|x| Some(&x.name) == f.was.as_ref()))
}

/// Where to take a data from before anything changes, given what is used; or what is missing.
type Now<'a> = dyn Fn(&[(String, String)], &str) -> Result<String, String> + 'a;

impl Plan {
    fn step(&mut self, what: String) -> &mut Step {
        self.steps.push(Step { what, ..Default::default() });
        let last = self.steps.len() - 1;
        &mut self.steps[last]
    }
    fn op(&mut self, turn: u8, sql: String) {
        self.ops.push((turn, sql));
    }

    fn new(old: &[Table], new: &[Table]) -> Plan {
        let mut p = Plan::default();
        // The table each one comes from: its own name wins over `was`.
        let from = |t: &Table| old.iter().find(|o| o.name == t.name).or_else(|| old.iter().find(|o| Some(&o.name) == t.was.as_ref()));
        let renamed = |name: &str| new.iter().find(|t| from(t).is_some_and(|o| o.name == name)).map_or(name.to_string(), |t| t.name.clone());

        // A data as the database has it now, with the names and types it will have.
        // Otherwise, what is missing.
        let now = |uses: &[(String, String)], name: &str| -> Result<String, String> {
            let (t, o) = new.iter().find(|t| t.name == name).and_then(|t| Some((t, from(t)?))).ok_or(name)?;
            let mut cols = String::from("id, created");
            for (_, c) in uses.iter().filter(|(d, c)| d == name && c != "id" && c != "created" && c != "*") {
                let (f, x) = t.fields.iter().find(|f| f.name == *c).and_then(|f| Some((f, came(o, f)?))).ok_or_else(|| format!("{name}.{c}"))?;
                let kind = if let Kind::Ref(d) = &x.kind { Kind::Ref(renamed(d)) } else { x.kind.clone() };
                let value = match (kind.fits(&f.kind), convert(&kind, &f.kind, &x.name)) {
                    (Some(_), _) => format!("\"{}\"", x.name),
                    (_, Some((_, v))) => v,
                    _ => return Err(format!("{name}.{c}")),
                };
                write!(cols, ", {value} AS \"{c}\"").ok();
            }
            Ok(format!("(SELECT {cols} FROM \"{}\")", o.name))
        };

        for t in new {
            let Some(o) = from(t) else {
                p.step(format!("add {}", t.name));
                let (table, links) = t.sql();
                p.op(NEW, table);
                p.op(TIES, links);
                continue;
            };
            if o.name != t.name {
                let s = p.step(format!("rename {} to {}", o.name, t.name));
                (s.quiet, s.stop) = (true, true);
                p.op(NAMES, format!("ALTER TABLE \"{}\" RENAME TO \"{}\";", o.name, t.name));
                // Sessions know their owner by the name of its data.
                p.op(NAMES, format!("UPDATE imprint_sessions SET kind = '{}' WHERE kind = '{}';", t.name, o.name));
            }
            p.table(o, t, &renamed, &now);
        }

        let gone: Vec<&Table> = old.iter().filter(|o| !new.iter().any(|t| from(t).is_some_and(|x| x.name == o.name))).collect();
        for o in &gone {
            let s = p.step(format!("remove {} and all its records", o.name));
            s.drop = Some((o.name.clone(), format!("SELECT count(*) FROM \"{}\"", o.name)));
            (s.quiet, s.stop) = (true, true);
            // Or their tokens would open the door of a future data with this name.
            p.op(GONE, format!("DELETE FROM imprint_sessions WHERE kind = '{}';", o.name));
        }
        if !gone.is_empty() {
            // Together, because they can point to each other.
            p.op(GONE_TABLES, format!("DROP TABLE {};", quoted(&gone.iter().map(|o| o.name.clone()).collect::<Vec<_>>())));
        }
        p.ops.sort_by_key(|(turn, _)| *turn);
        p
    }

    fn table(&mut self, o: &Table, t: &Table, renamed: &dyn Fn(&str) -> String, now: &Now) {
        let (was, name) = (&o.name, &t.name);
        let from = |f: &Column| came(o, f);
        let filled = |f: &Column| f.fill.as_ref().map(|x| x.sql(name, f, |d| now(&x.uses, d)));

        for f in &t.fields {
            let full = format!("{name}.{}", f.name);
            let c = &f.name;
            let Some(x) = from(f) else {
                if let Some(fill) = &f.fill {
                    let uses: Vec<String> = fill.uses.iter().filter(|(_, c)| c != "*").map(|(d, c)| if d == name { c.clone() } else { format!("{d}.{c}") }).collect();
                    let s = self.step(format!("add {full}{}", if uses.is_empty() { String::new() } else { format!(", calculated from {}", uses.join(", ")) }));
                    s.stop = true;
                    match filled(f) {
                        Some(Ok(sql)) => {
                            if let Some(rule) = fill.rule(f) {
                                s.tests.push((format!("SELECT count(*) FROM {sql} x WHERE NOT ({rule})"), format!("records would have a value that does not fit {}", f.kind)));
                            }
                            if !f.opt && f.default.is_none() {
                                s.tests.push((format!("SELECT count(*) FROM {sql} x WHERE v IS NULL"), "records would not have it, because something it is calculated from is none; give it a default value too, as in `= 0`".into()));
                            }
                        }
                        Some(Err(missing)) => s.refused = Some(format!("the database does not have {missing} as it is declared; migrate that first")),
                        None => {}
                    }
                    self.op(NEW, format!("ALTER TABLE \"{name}\" ADD COLUMN \"{c}\" {};", f.kind.sql()));
                    if let Ok(sql) = fill.sql::<()>(name, f, |d| Ok(format!("\"{d}\""))) {
                        self.op(FILLED, format!("UPDATE \"{name}\" SET \"{c}\" = x.w FROM {sql} x WHERE x.id = \"{name}\".id;"));
                    }
                    if let Some(d) = &f.default {
                        self.op(FILLED, format!("ALTER TABLE \"{name}\" ALTER COLUMN \"{c}\" SET DEFAULT {d};"));
                    }
                    if !f.opt {
                        self.op(FILLED, format!("ALTER TABLE \"{name}\" ALTER COLUMN \"{c}\" SET NOT NULL;"));
                    }
                    if let Some(rule) = f.kind.rule(c) {
                        self.op(FILLED, format!("ALTER TABLE \"{name}\" ADD CHECK ({rule});"));
                    }
                    if let Some(l) = f.link(name) {
                        self.op(TIES, l + &f.index(name));
                    }
                    continue;
                }
                let s = self.step(format!("add {full}"));
                if !f.opt && f.default.is_none() {
                    s.tests.push((format!("SELECT count(*) FROM \"{was}\""), "records would not have it; give it a default value first, as in `= 0`, or calculate it with `from`".into()));
                    s.stop = true;
                }
                self.op(NEW, format!("ALTER TABLE \"{name}\" ADD COLUMN {};", f.sql()));
                if let Some(l) = f.link(name) {
                    self.op(TIES, l + &f.index(name));
                }
                continue;
            };
            let old = &x.name;
            if old != c {
                let s = self.step(format!("rename {name}.{old} to {full}"));
                (s.quiet, s.stop) = (true, true);
                self.op(NAMES, format!("ALTER TABLE \"{name}\" RENAME COLUMN \"{old}\" TO \"{c}\";"));
            }
            let before = if let Kind::Ref(d) = &x.kind { Kind::Ref(renamed(d)) } else { x.kind.clone() };
            match (before.fits(&f.kind), f.kind.fits(&before)) {
                (Some(true), Some(true)) => {}
                (Some(wider), _) => {
                    let s = self.step(format!("{full} goes from {before} to {}", f.kind));
                    s.stop = !wider;
                    if let (false, Some(rule)) = (wider, f.kind.rule(old)) {
                        s.tests.push((format!("SELECT count(*) FROM \"{was}\" WHERE NOT ({rule})"), format!("records do not fit {}", f.kind)));
                    }
                    self.op(CHANGED, drop_constraints(name, c, 'c'));
                    if let Some(rule) = f.kind.rule(c) {
                        self.op(CHANGED, format!("ALTER TABLE \"{name}\" ADD CHECK ({rule});"));
                    }
                }
                (None, _) => {
                    let s = self.step(format!("{full} goes from {before} to {}", f.kind));
                    // The database checks the old name, and changes the new one.
                    let (Some((rule, _)), Some((_, value))) = (convert(&before, &f.kind, old), convert(&before, &f.kind, c)) else {
                        s.refused = Some("these types cannot be converted; add another field with a new name".into());
                        continue;
                    };
                    (s.quiet, s.stop) = (true, true);
                    s.tests.push((format!("SELECT count(*) FROM \"{was}\" WHERE NOT ({rule})"), format!("records do not fit {}", f.kind)));
                    self.op(CHANGED, drop_constraints(name, c, 'c'));
                    if before.sql() != f.kind.sql() {
                        self.op(CHANGED, format!("ALTER TABLE \"{name}\" ALTER COLUMN \"{c}\" DROP DEFAULT;"));
                        self.op(CHANGED, format!("ALTER TABLE \"{name}\" ALTER COLUMN \"{c}\" TYPE {} USING {value};", f.kind.sql()));
                        if let (true, Some(d)) = (x.default == f.default, &f.default) {
                            self.op(CHANGED, format!("ALTER TABLE \"{name}\" ALTER COLUMN \"{c}\" SET DEFAULT {d};"));
                        }
                    }
                    if let Some(rule) = f.kind.rule(c) {
                        self.op(CHANGED, format!("ALTER TABLE \"{name}\" ADD CHECK ({rule});"));
                    }
                }
            }
            if x.opt != f.opt {
                let s = self.step(format!("{full} {}", if f.opt { "can be none" } else { "is always needed" }));
                s.stop = true;
                if !f.opt {
                    s.tests.push((format!("SELECT count(*) FROM \"{was}\" WHERE \"{old}\" IS NULL"), "records do not have it".into()));
                }
                self.op(CHANGED, format!("ALTER TABLE \"{name}\" ALTER COLUMN \"{c}\" {} NOT NULL;", if f.opt { "DROP" } else { "SET" }));
            }
            if x.default != f.default {
                let s = self.step(format!("{full} {}", f.default.as_ref().map_or("has no default value".into(), |d| format!("is {d} by default"))));
                // It counted on the database to fill it.
                s.stop = f.default.is_none() && !f.opt;
                self.op(CHANGED, format!("ALTER TABLE \"{name}\" ALTER COLUMN \"{c}\" {};", f.default.as_ref().map_or("DROP DEFAULT".into(), |d| format!("SET DEFAULT {d}"))));
            }
            if x.cascade != f.cascade
                && let (Kind::Ref(to), Some(link)) = (&f.kind, f.link(name))
            {
                let s = self.step(format!("removing a {to} {} its {name}", if f.cascade { "also removes" } else { "no longer removes" }));
                s.stop = f.cascade;
                self.op(CHANGED, drop_constraints(name, c, 'f'));
                self.op(TIES, link);
            }
        }

        // What does not repeat. The names of these constraints reach the client, so they follow the fields.
        let new_name = |c: &String| t.fields.iter().find(|f| from(f).is_some_and(|x| x.name == *c)).map(|f| f.name.clone());
        let mut kept: Vec<Vec<String>> = vec![];
        let wanted = t.all_uniques();
        for u in o.all_uniques() {
            let now: Option<Vec<String>> = u.iter().map(new_name).collect();
            let still = now.filter(|n| wanted.contains(n));
            if still.is_none() {
                self.step(format!("{name} can repeat {}", u.join(", "))).stop = true;
            }
            if let Some(n) = &still
                && was == name
                && *n == u
            {
                kept.push(u);
                continue;
            }
            self.op(GONE, format!("ALTER TABLE \"{was}\" DROP CONSTRAINT {};", unique_name(was, &u)));
            if let Some(n) = still {
                self.op(TIES, format!("ALTER TABLE \"{name}\" ADD CONSTRAINT {} UNIQUE ({});", unique_name(name, &n), quoted(&n)));
                kept.push(n);
            }
        }
        for u in wanted.iter().filter(|u| !kept.contains(u)) {
            let fields: Vec<&Column> = u.iter().filter_map(|c| t.fields.iter().find(|f| f.name == *c)).collect();
            // A new field is none everywhere, which never repeats, or the same everywhere, which tells nothing apart.
            let never = fields.iter().any(|f| from(f).is_none() && f.default.is_none() && f.fill.is_none());
            let mut cols: Vec<String> = vec![];
            let mut source = format!("\"{was}\" t");
            let mut known = true;
            for f in &fields {
                if let Some(x) = from(f) {
                    cols.push(format!("t.\"{}\"", x.name));
                } else if let Some(sql) = filled(f) {
                    let n = cols.len();
                    cols.push(format!("x{n}.w"));
                    // Without what it needs, that has already been said.
                    known &= sql.is_ok();
                    write!(source, " JOIN {} x{n} ON x{n}.id = t.id", sql.unwrap_or_default()).ok();
                }
            }
            let s = self.step(format!("{name} cannot repeat {}", u.join(", ")));
            s.stop = true;
            if !never && known {
                let count = if cols.is_empty() {
                    format!("SELECT greatest(count(*) - 1, 0) FROM \"{was}\"")
                } else {
                    let present: Vec<_> = cols.iter().map(|c| format!("{c} IS NOT NULL")).collect();
                    let q = cols.join(", ");
                    format!("SELECT coalesce(sum(n - 1), 0)::bigint FROM (SELECT count(*) AS n FROM {source} WHERE {} GROUP BY {q} HAVING count(*) > 1) x", present.join(" AND "))
                };
                s.tests.push((count, "records repeat another".into()));
                // Postgres keeps what does not repeat in an index, and there a row has at most 2704 bytes.
                let size: Vec<_> = cols.iter().map(|c| format!("coalesce(octet_length({c}::text), 0) + 8")).collect();
                if !size.is_empty() {
                    s.tests.push((format!("SELECT count(*) FROM {source} WHERE {} > 2600", size.join(" + ")), "records have too long a text for `unique`".into()));
                }
            }
            self.op(TIES, format!("ALTER TABLE \"{name}\" ADD CONSTRAINT {} UNIQUE ({});", unique_name(name, u), quoted(u)));
        }

        for x in o.fields.iter().filter(|x| new_name(&x.name).is_none()) {
            let s = self.step(format!("remove {name}.{}", x.name));
            s.drop = Some((format!("{name}.{}", x.name), format!("SELECT count(\"{}\") FROM \"{was}\"", x.name)));
            (s.quiet, s.stop) = (true, true);
            self.op(GONE, format!("ALTER TABLE \"{was}\" DROP COLUMN \"{}\";", x.name));
        }
    }
}

// ---------- against a database ----------

const PATIENCE: Duration = Duration::from_secs(10);
/// How servers introduce themselves to the database.
pub(crate) const SERVER: &str = "imprint server";
pub(crate) const LOCK: &str = "SELECT pg_advisory_xact_lock(727274)";

/// What the database was made for. None: it is new.
pub(crate) async fn stored(c: &mut PgConnection, tables: &[Table]) -> Result<Option<Vec<Table>>, Fail> {
    let known: Option<String> = sqlx::query_scalar("SELECT definition FROM imprint_schema").fetch_optional(c).await?;
    let Some(known) = known else { return Ok(None) };
    match serde_json::from_str(&known) {
        Ok(t) => Ok(Some(t)),
        Err(_) if is_old(&known, tables) => Ok(Some(tables.to_vec())),
        Err(_) => Err("this database is from before Imprint had migrations, and the program has changed since; start it once with the program it was made with".into()),
    }
}

async fn remember(c: &mut PgConnection, tables: &[Table]) -> Result<(), Fail> {
    sqlx::query("INSERT INTO imprint_schema (definition) VALUES ($1) ON CONFLICT (only_one) DO UPDATE SET definition = $1")
        .bind(serde_json::to_string(tables)?)
        .execute(c)
        .await?;
    Ok(())
}

/// Before serving: creates what a new database needs, and refuses one that does not match.
pub(crate) async fn prepare(pool: &PgPool, system: &'static str, tables: &[Table]) -> Result<(), Fail> {
    let mut tx = pool.begin_with("BEGIN ISOLATION LEVEL READ COMMITTED").await?;
    sqlx::query(LOCK).execute(&mut *tx).await?;
    sqlx::raw_sql(system).execute(&mut *tx).await?;
    match stored(&mut tx, tables).await? {
        None => {
            sqlx::raw_sql(AssertSqlSafe(create(tables))).execute(&mut *tx).await?;
            remember(&mut tx, tables).await?;
        }
        Some(old) => {
            let plan = Plan::new(&old, tables);
            if !plan.steps.is_empty() {
                return Err(format!("the program and its database differ in {}; nothing was touched. See them with `imprint migrate <file>`", many(plan.steps.len(), "change")).into());
            }
            remember(&mut tx, tables).await?;
        }
    }
    tx.commit().await?;
    Ok(())
}

fn many(n: usize, what: &str) -> String {
    format!("{n} {what}{}", if n == 1 { "" } else { "s" })
}

/// Takes every table at once, so nobody can add a record that was not counted.
/// None: this database is new.
async fn take(c: &mut PgConnection, system: &'static str, tables: &[Table]) -> Result<Option<Vec<Table>>, Fail> {
    sqlx::raw_sql("SET LOCAL lock_timeout = '100ms'").execute(&mut *c).await?;
    sqlx::query(LOCK).execute(&mut *c).await?;
    sqlx::raw_sql(system).execute(&mut *c).await?;
    let old = stored(c, tables).await?;
    let mut names = vec!["imprint_outbox".to_string()];
    names.extend(old.iter().flatten().map(|t| t.name.clone()));
    sqlx::raw_sql(AssertSqlSafe(format!("LOCK TABLE {} IN ACCESS EXCLUSIVE MODE", quoted(&names)))).execute(&mut *c).await?;
    sqlx::raw_sql("SET LOCAL lock_timeout = '10s'").execute(c).await?;
    Ok(old)
}

fn in_the_way(e: &Fail) -> bool {
    let code = e.downcast_ref::<sqlx::Error>().and_then(|e| e.as_database_error()).and_then(|e| e.code());
    matches!(code.as_deref(), Some("55P03" | "40P01"))
}

/// `migrate [--apply] [--drop Data.field]...`. True if nothing is in the way.
pub(crate) async fn migrate(db: &str, system: &'static str, tables: &[Table], args: &[String]) -> Result<bool, Fail> {
    match run(db, system, tables, args).await {
        Err(e) if in_the_way(&e) => Err("the tables were busy all the time, so nothing was changed; try again later".into()),
        r => r,
    }
}

async fn run(db: &str, system: &'static str, tables: &[Table], args: &[String]) -> Result<bool, Fail> {
    let (mut apply, mut drops) = (false, BTreeSet::new());
    let mut args = args.iter();
    while let Some(a) = args.next() {
        match a.as_str() {
            "--apply" => apply = true,
            "--drop" => drop(drops.insert(args.next().ok_or("--drop needs what to remove, as in --drop Post.note")?.clone())),
            _ => return Err(format!("unknown option {a}; there is: --apply, --drop Data.field").into()),
        }
    }

    let mut c = PgConnection::connect(db).await?;
    let begin = if apply { "BEGIN ISOLATION LEVEL READ COMMITTED" } else { "BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY" };
    let mut tx = c.begin_with(begin).await?;
    if !apply {
        sqlx::raw_sql("SET LOCAL lock_timeout = '10s'").execute(&mut *tx).await?;
    }
    let old = if apply {
        // A server that is working holds some tables and wants others. Waiting for
        // it while holding any would block both, so let go of all and try again.
        let since = Instant::now();
        loop {
            match take(&mut tx, system, tables).await {
                Ok(old) => break old,
                Err(e) if in_the_way(&e) && since.elapsed() < PATIENCE => {
                    tx.rollback().await?;
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    tx = c.begin_with(begin).await?;
                }
                Err(e) => return Err(e),
            }
        }
    } else if sqlx::query_scalar::<_, bool>("SELECT to_regclass('imprint_schema') IS NOT NULL").fetch_one(&mut *tx).await? {
        stored(&mut tx, tables).await?
    } else {
        None
    };
    let Some(old) = old else {
        if !drops.is_empty() {
            return Err("this database is new: there is nothing to drop".into());
        }
        if apply {
            sqlx::raw_sql(AssertSqlSafe(create(tables))).execute(&mut *tx).await?;
            remember(&mut tx, tables).await?;
            tx.commit().await?;
            println!("this database was new: its tables are ready");
        } else {
            println!("this database is new: --apply creates its tables");
        }
        return Ok(true);
    };

    let plan = Plan::new(&old, tables);
    if let Some(d) = drops.iter().find(|d| !plan.steps.iter().any(|s| s.drop.as_ref().is_some_and(|(n, _)| n == *d))) {
        return Err(format!("--drop {d}: the program does not remove that").into());
    }
    if plan.steps.is_empty() {
        println!("the database already matches the program");
        if apply {
            remember(&mut tx, tables).await?;
            tx.commit().await?;
        }
        return Ok(true);
    }
    let quiet = plan.steps.iter().any(|s| s.quiet);

    let mut blocked = 0;
    let stop = |s: &Step| if s.stop { " [with the server stopped]" } else { "" };
    for s in &plan.steps {
        let mut problem = s.refused.clone();
        for (count, why) in &s.tests {
            let n: i64 = sqlx::query_scalar(AssertSqlSafe(count.clone())).fetch_one(&mut *tx).await?;
            if n > 0 {
                problem = Some(problem.map_or(String::new(), |p| p + "; ") + &format!("{n} {why}"));
            }
        }
        let mut lost = String::new();
        if let Some((name, count)) = &s.drop {
            let n: i64 = sqlx::query_scalar(AssertSqlSafe(count.clone())).fetch_one(&mut *tx).await?;
            lost = format!(" ({n} would be lost)");
            if !drops.contains(name) {
                problem = Some(format!("say so with --drop {name}"));
            }
        }
        blocked += usize::from(problem.is_some());
        match problem {
            Some(why) => println!("  no   {}{lost}{}: {why}", s.what, stop(s)),
            None => println!("  ok   {}{lost}{}", s.what, stop(s)),
        }
    }
    if quiet {
        let n: i64 = sqlx::query_scalar("SELECT count(*) FROM imprint_outbox WHERE done IS NULL AND (resume IS NOT NULL OR attempts < $1)").bind(crate::MAX_ATTEMPTS).fetch_one(&mut *tx).await?;
        if n > 0 {
            blocked += 1;
            println!("  no   {n} calls to services are still waiting, and may need what is renamed, converted or removed");
        }
    }
    // The plan can be seen at any time; only doing it needs this.
    if apply && plan.steps.iter().any(|s| s.stop) {
        let n: i64 = sqlx::query_scalar("SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() AND application_name = $1").bind(SERVER).fetch_one(&mut *tx).await?;
        if n > 0 {
            blocked += 1;
            println!("  no   a server is using this database, and it has to stop first");
        }
    }
    if blocked > 0 {
        println!("\nnothing was changed: {} in the way", many(blocked, "problem"));
        return Ok(false);
    }
    if !apply {
        println!("\nnothing was changed yet: --apply does it");
        return Ok(true);
    }
    for (_, sql) in &plan.ops {
        sqlx::raw_sql(AssertSqlSafe(sql.clone())).execute(&mut *tx).await?;
    }
    remember(&mut tx, tables).await?;
    tx.commit().await?;
    println!("\ndone: {}", many(plan.steps.len(), "change"));
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn col(name: &str, kind: Kind) -> Column {
        Column { name: name.into(), was: None, kind, opt: false, default: None, unique: false, cascade: false, fill: None }
    }
    fn table(name: &str, fields: Vec<Column>) -> Table {
        Table { name: name.into(), was: None, fields, uniques: vec![] }
    }
    fn steps(old: &[Table], new: &[Table]) -> Vec<String> {
        Plan::new(old, new).steps.iter().map(|s| s.what.clone()).collect()
    }

    #[test]
    fn what_does_not_reach_the_database_is_no_change() {
        let old = [table("A", vec![col("x", Kind::Bool), col("p", Kind::Secret(8, 200))]), table("B", vec![])];
        // Another order, another length for the next secrets, and names already changed.
        let mut a = table("A", vec![col("p", Kind::Secret(12, 100)), col("x", Kind::Bool)]);
        a.was = Some("Z".into());
        a.fields[1].was = Some("y".into());
        let new = [table("B", vec![]), a];
        let plan = Plan::new(&old, &new);
        assert!(plan.steps.is_empty() && plan.ops.is_empty(), "{plan:?}");
        let text = serde_json::to_string(&new).unwrap_or_default();
        let back: Vec<Table> = serde_json::from_str(&text).unwrap_or_default();
        assert!(back.len() == 2 && Plan::new(&back, &old).steps.is_empty());
    }

    #[test]
    fn an_old_database_is_known_in_any_order() {
        let user = table("User", vec![col("name", Kind::Text(0, 10))]);
        let post = table("Post", vec![col("author", Kind::Ref("User".into())), col("on", Kind::Bool)]);
        let old = create(&[user.clone(), post.clone()]);
        assert!(is_old(&old, &[post.clone(), user.clone()]) && is_old(&old, &[user.clone(), post.clone()]));
        assert!(!is_old(&old, &[user]) && !is_old(&old, &[post, table("User", vec![col("name", Kind::Text(0, 11))])]));
    }

    #[test]
    fn without_was_a_new_name_is_a_loss() {
        let old = [table("Post", vec![col("title", Kind::Text(1, 9))])];
        let mut new = [table("Post", vec![col("headline", Kind::Text(1, 9))])];
        assert_eq!(steps(&old, &new), ["add Post.headline", "remove Post.title"]);
        new[0].fields[0].was = Some("title".into());
        assert_eq!(steps(&old, &new), ["rename Post.title to Post.headline"]);
    }

    #[test]
    fn a_reference_follows_the_name_of_its_data() {
        let old = [table("Post", vec![]), table("Note", vec![col("post", Kind::Ref("Post".into()))])];
        let mut article = table("Article", vec![]);
        article.was = Some("Post".into());
        assert_eq!(steps(&old, &[article, table("Note", vec![col("post", Kind::Ref("Article".into()))])]), ["rename Post to Article"]);
    }

    #[test]
    fn only_what_narrows_looks_at_the_records() {
        let one = |k: Kind| [table("A", vec![col("x", k)])];
        let looks = |a: Kind, b: Kind| {
            let p = Plan::new(&one(a), &one(b));
            (p.steps.len(), p.steps.iter().any(|s| !s.tests.is_empty()), p.steps.iter().any(|s| s.refused.is_some()))
        };
        let choice = |o: &[&str]| Kind::Choice(o.iter().map(|s| s.to_string()).collect());
        assert_eq!(looks(Kind::Text(1, 5), Kind::Text(0, 9)), (1, false, false));
        assert_eq!(looks(Kind::Text(1, 5), Kind::Text(2, 9)), (1, true, false));
        assert_eq!(looks(choice(&["a", "b"]), choice(&["b", "a"])), (0, false, false));
        assert_eq!(looks(choice(&["a"]), choice(&["a", "b"])), (1, false, false));
        assert_eq!(looks(choice(&["a", "b"]), choice(&["a"])), (1, true, false));
        assert_eq!(looks(Kind::Text(1, 5), Kind::Int(1, 5)), (1, true, false));
        assert_eq!(looks(Kind::Int(1, 5), choice(&["a"])), (1, false, true));
        assert_eq!(looks(Kind::Text(1, 5), Kind::Secret(1, 5)), (1, false, true));
        assert_eq!(looks(Kind::Ref("A".into()), Kind::Ref("B".into())), (1, false, true));
    }
}
