//! Checks a program, works out the footprint of each route and emits Rust.
//! The three happen in one pass: whatever the emitted code does is recorded
//! at the moment it is emitted, so the footprint cannot drift from the code.
use crate::parser::*;
use crate::{Diag, Pos, Res};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write;

#[derive(Debug, Clone, PartialEq)]
enum Ty {
    Int,
    Text,
    Bool,
    Time,
    /// `7 days`: only to move a Time.
    Span,
    /// How long it may be. Once hashed nobody can check it, so the type remembers.
    Secret(i64, i64),
    /// A Secret already saved: only its hash is left, and it is good for nothing but login.
    Saved,
    Token,
    Choice(Vec<String>),
    /// Text written in the program: it can also be an option of a Choice.
    Lit(String),
    /// The answer of a service.
    Reply(String, String),
    None,
    Ent(String),
    Ref(String),
    /// The flag says whether its size has a limit.
    List(String, bool),
    Opt(Box<Ty>),
}

impl std::fmt::Display for Ty {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Ty::Int => write!(f, "Int"),
            Ty::Text | Ty::Lit(_) => write!(f, "Text"),
            Ty::Choice(o) => write!(f, "Choice({})", o.join(", ")),
            Ty::Reply(s, a) => write!(f, "the answer of {s}.{a}"),
            Ty::Bool => write!(f, "Bool"),
            Ty::Time => write!(f, "Time"),
            Ty::Span => write!(f, "a length of time"),
            Ty::Secret(..) | Ty::Saved => write!(f, "Secret"),
            Ty::Token => write!(f, "Token"),
            Ty::None => write!(f, "none"),
            Ty::Ent(e) | Ty::Ref(e) => write!(f, "{e}"),
            Ty::List(e, _) => write!(f, "[{e}]"),
            Ty::Opt(t) => write!(f, "{t}?"),
        }
    }
}

struct Val {
    /// It may be none by its type, but the program has just checked that it is not.
    known: bool,
    code: String,
    ty: Ty,
}

type Touch = BTreeMap<String, BTreeSet<String>>;

#[derive(Debug, Default, Clone)]
pub struct Footprint {
    pub route: String,
    pub who: String,
    pub reads: Touch,
    pub writes: Touch,
    pub calls: BTreeSet<String>,
    pub affects: Vec<String>,
    /// Runs as if it were alone.
    pub serial: bool,
}

fn touch(t: &mut Touch, data: &str, field: &str) {
    let fields = t.entry(data.into()).or_default();
    if field == "*" {
        fields.clear();
    }
    if !fields.contains("*") {
        fields.insert(field.into());
    }
}

fn overlap(a: &Touch, b: &Touch) -> bool {
    a.iter().any(|(d, fa)| b.get(d).is_some_and(|fb| fa.contains("*") || fb.contains("*") || !fa.is_disjoint(fb)))
}

fn show(t: &Touch) -> String {
    let mut out = vec![];
    for (d, fs) in t {
        for f in fs {
            out.push(if f == "*" { d.clone() } else { format!("{d}.{f}") });
        }
    }
    out.join(", ")
}

impl std::fmt::Display for Footprint {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        writeln!(f, "{}  ({})", self.route, self.who)?;
        for (label, text) in [
            ("reads", show(&self.reads)),
            ("writes", show(&self.writes)),
            ("calls", self.calls.iter().cloned().collect::<Vec<_>>().join(", ")),
            ("affects", self.affects.join(", ")),
            ("isolated", if self.serial { "yes".into() } else { String::new() }),
        ] {
            if !text.is_empty() {
                writeln!(f, "  {label:<8} {text}")?;
            }
        }
        Ok(())
    }
}

pub struct Output {
    pub rust: String,
    pub footprints: Vec<Footprint>,
}

type Scope = HashMap<String, Ty>;

/// What a `where` becomes.
#[derive(Default)]
struct Join {
    on: String,
    to: String,
    /// There may be none.
    maybe: bool,
}

#[derive(Default)]
struct Filter {
    /// ` WHERE ...`, or nothing.
    cond: String,
    binds: Vec<String>,
    /// The references it follows: what each one is equal to, and its join.
    joins: Vec<Join>,
    /// It compared something that may be none: SQL then says neither yes nor no.
    unknown: bool,
    /// It follows some, so a column has to say whose it is.
    follows: bool,
}

impl Filter {
    fn bound(&self) -> String {
        self.binds.iter().map(|b| format!(".bind({b})")).collect()
    }
    fn joined(&self) -> String {
        let one = |(n, j): (usize, &Join)| format!(" {}JOIN \"{}\" j{n} ON j{n}.id = {}", if j.maybe { "LEFT " } else { "" }, j.to, j.on, n = n + 1);
        self.joins.iter().enumerate().map(one).collect()
    }
}

/// A field in a `where`, of the data asked for or of what it refers to, or
/// something calculated with fields.
struct Column {
    code: String,
    ty: Ty,
    /// The joined records it needs, when there may be none.
    of: BTreeSet<String>,
    /// A Time as a number of seconds, so that no sum is out of range.
    epoch: bool,
}

struct Ctx<'a> {
    prog: &'a Program,
    route: &'a Route,
    foot: Footprint,
    /// Data that decisions rest on without holding it locked.
    guards: BTreeSet<String>,
    /// Records this route changes or removes: they are locked when read.
    locked: BTreeSet<String>,
    /// Names given with `=`, the only ones that can be given again.
    lets: BTreeSet<String>,
    /// What runs when services answer: key, code, footprint.
    thens: Vec<(String, String, Footprint)>,
    n: usize,
    /// True while nobody is waiting for an answer.
    detached: bool,
    /// What was checked not to be none: `x`, or `x.field` of a record at hand.
    known: BTreeSet<String>,
    /// Inside a `where`, what is calculated without a value is none.
    lifts: bool,
    /// It calculates a field in the database, where there is no route and no one asking.
    fills: bool,
    /// It asks what time it is.
    moment: bool,
}

fn err<T>(pos: Pos, msg: impl Into<String>) -> Res<T> {
    Err(Diag::new(pos, msg))
}
/// Two things of the program that cannot both be there.
fn clash<T>(pos: Pos, other: Pos, msg: String) -> Res<T> {
    Err(Diag { other: Some(other), ..Diag::new(pos, msg) })
}

/// Reads the record an id points to. If finding the id takes a query too, that one goes first.
fn load(data: &str, id: &str, lock: bool) -> String {
    if id.contains("&mut *c") {
        format!("({{ let id = {id}; load::<{data}>(&mut *c, id, {lock}).await? }})")
    } else {
        format!("load::<{data}>(&mut *c, {id}, {lock}).await?")
    }
}

/// `me` is always who is asking.
fn not_me(pos: Pos, name: &str) -> Res<()> {
    if name == "me" { err(pos, "`me` is always who is asking; pick another name") } else { Ok(()) }
}

fn place(code: &str) -> &str {
    code.strip_suffix(".clone()").unwrap_or(code)
}

fn list_names<'a>(names: impl Iterator<Item = &'a String>) -> String {
    names.cloned().collect::<Vec<_>>().join(", ")
}

impl Program {
    fn get(&self, pos: Pos, name: &str) -> Res<&Data> {
        match self.data.iter().find(|d| d.name == name) {
            Some(d) => Ok(d),
            None => err(pos, format!("there is no data called {name}; there is: {}", list_names(self.data.iter().map(|d| &d.name)))),
        }
    }
    fn resolve(&self, pos: Pos, base: &Base) -> Res<Base> {
        if let Base::Same(d, f) = base {
            let field = self.field(pos, d, f)?;
            if matches!(field.base, Base::Same(..)) {
                return err(pos, format!("{d}.{f} borrows its type from another field; name that one"));
            }
            return Ok(field.base.clone());
        }
        if let Base::Ref(d) = base {
            self.get(pos, d)?;
        }
        Ok(base.clone())
    }
    fn field(&self, pos: Pos, data: &str, name: &str) -> Res<&Field> {
        let d = self.get(pos, data)?;
        match d.fields.iter().find(|f| f.name == name) {
            Some(f) => Ok(f),
            None if name == "id" || name == "created" => err(pos, format!("Imprint sets {name} by itself; it can be read, but not used here")),
            None => err(pos, format!("{data} has no field {name}; it has: id, created, {}", list_names(d.fields.iter().map(|f| &f.name)))),
        }
    }
    fn service(&self, pos: Pos, svc: &str, act: &str) -> Res<&Action> {
        let Some(service) = self.services.iter().find(|x| x.name == svc) else {
            return err(pos, format!("there is no service called {svc}"));
        };
        match service.actions.iter().find(|a| a.name == act) {
            Some(a) => Ok(a),
            None => err(pos, format!("{svc} has no {act}; it has: {}", list_names(service.actions.iter().map(|a| &a.name)))),
        }
    }
    fn field_ty(&self, pos: Pos, data: &str, name: &str) -> Res<Ty> {
        match name {
            "id" => return Ok(Ty::Int),
            "created" => return Ok(Ty::Time),
            _ => {}
        }
        let f = self.field(pos, data, name)?;
        let t = base_ty(&self.resolve(f.pos, &f.base)?);
        Ok(if f.opt { Ty::Opt(Box::new(t)) } else { t })
    }
}

fn base_ty(b: &Base) -> Ty {
    match b {
        Base::Text(..) => Ty::Text,
        Base::Int(..) => Ty::Int,
        Base::Secret(a, b) => Ty::Secret(*a, *b),
        Base::Bool => Ty::Bool,
        Base::Time => Ty::Time,
        Base::Choice(o) => Ty::Choice(o.clone()),
        Base::Ref(d) => Ty::Ref(d.clone()),
        Base::Same(..) => Ty::None,
    }
}

fn rust_ty(t: &Ty) -> String {
    match t {
        Ty::Int | Ty::Ref(_) | Ty::Span => "i64".into(),
        Ty::Bool => "bool".into(),
        Ty::Time => "chrono::DateTime<chrono::Utc>".into(),
        Ty::Opt(t) => format!("Option<{}>", rust_ty(t)),
        Ty::Ent(d) => d.clone(),
        _ => "String".into(),
    }
}

/// The length of a Secret, even one that may be none.
fn secret(t: &Ty) -> Option<(i64, i64)> {
    match t {
        Ty::Secret(a, b) => Some((*a, *b)),
        Ty::Opt(t) => secret(t),
        _ => None,
    }
}

fn saved(t: &Ty) -> bool {
    matches!(t, Ty::Saved) || matches!(t, Ty::Opt(t) if saved(t))
}

/// What a Secret becomes when it is read from a record.
fn as_saved(t: Ty) -> Ty {
    match t {
        Ty::Secret(..) => Ty::Saved,
        Ty::Opt(t) => Ty::Opt(Box::new(as_saved(*t))),
        t => t,
    }
}

/// A type without its `?`.
fn plain(t: &Ty) -> &Ty {
    if let Ty::Opt(t) = t { t } else { t }
}

/// What an operation gives, in a route and in a `where` alike.
fn calc(e: &Expr, l: &Ty, r: &Ty) -> Res<Ty> {
    let Kind::Bin(op, a, b) = &e.kind else { return err(e.pos, "this is not an operation") };
    let (l, r) = (plain(l), plain(r));
    let needs = |t: &Ty, want: &Ty, pos: Pos| coerce(Val { known: false, code: String::new(), ty: t.clone() }, want, pos).map(drop);
    let text = |t: &Ty| matches!(t, Ty::Text | Ty::Lit(_));
    if *op == "+" && (text(l) || text(r)) {
        for (t, pos) in [(l, a.pos), (r, b.pos)] {
            if !matches!(t, Ty::Text | Ty::Lit(_) | Ty::Choice(_) | Ty::Int) {
                needs(t, &Ty::Text, pos)?;
            }
        }
        return Ok(Ty::Text);
    }
    if matches!(*op, "/" | "%") && matches!(b.kind, Kind::Int(0)) {
        return err(b.pos, "this divides by zero");
    }
    let sum = matches!(*op, "+" | "-");
    match (l, r) {
        (Ty::Time, Ty::Time) if sum => err(e.pos, "two times cannot be added or subtracted; compare one with the other, as in `a < b - 1 hour`"),
        (_, Ty::Time) if *op == "-" => err(e.pos, "only a length of time can be taken from a Time, as in `now - 7 days`"),
        (Ty::Time, by) | (by, Ty::Time) if sum => {
            let pos = if *l == Ty::Time { b.pos } else { a.pos };
            if *by == Ty::Int {
                return err(pos, "how much is this? A Time needs seconds, minutes, hours or days, as in `7 days` or `n * 1 day`");
            }
            needs(by, &Ty::Span, pos)?;
            Ok(Ty::Time)
        }
        (Ty::Span, Ty::Span) if *op == "*" => err(e.pos, "two lengths of time cannot be multiplied"),
        (Ty::Span, _) | (_, Ty::Span) if matches!(*op, "/" | "%") => err(e.pos, "a length of time cannot be divided"),
        (Ty::Span, _) | (_, Ty::Span) => {
            let other = |t: &Ty| if sum || *t == Ty::Span { Ty::Span } else { Ty::Int };
            needs(l, &other(l), a.pos)?;
            needs(r, &other(r), b.pos)?;
            Ok(Ty::Span)
        }
        _ => {
            needs(l, &Ty::Int, a.pos)?;
            needs(r, &Ty::Int, b.pos)?;
            Ok(Ty::Int)
        }
    }
}

/// The value itself, if it is known to be there.
fn sure(v: Val) -> Val {
    match v.ty {
        Ty::Opt(t) if v.known => Val { known: false, code: format!("given({})?", v.code), ty: *t },
        ty => Val { ty, ..v },
    }
}

/// The data a name is a record of, even if it may be none.
fn record(t: &Ty) -> Option<&String> {
    match t {
        Ty::Ent(d) => Some(d),
        Ty::Opt(t) => record(t),
        _ => None,
    }
}

/// What a condition calls the things it can check.
fn key(e: &Expr, s: &Scope) -> Option<String> {
    match &e.kind {
        Kind::Var(n) if s.contains_key(n) => Some(n.clone()),
        // Only what is already read: going to the database again could find something else.
        Kind::Field(of, f) => match &of.kind {
            Kind::Var(n) if matches!(s.get(n), Some(Ty::Reply(..))) || s.get(n).and_then(record).is_some() => Some(format!("{n}.{f}")),
            _ => None,
        },
        _ => None,
    }
}

/// What is not none when a condition gives `yes`.
fn learn(e: &Expr, yes: bool, s: &Scope, out: &mut BTreeSet<String>) {
    match &e.kind {
        Kind::Not(a) => learn(a, !yes, s, out),
        Kind::Bin("&&", a, b) if yes => {
            learn(a, yes, s, out);
            learn(b, yes, s, out);
        }
        Kind::Bin("||", a, b) if !yes => {
            learn(a, yes, s, out);
            learn(b, yes, s, out);
        }
        Kind::Bin(op @ ("==" | "!="), a, b) if (*op == "!=") == yes => match (&a.kind, &b.kind) {
            (Kind::None, _) => out.extend(key(b, s)),
            (_, Kind::None) => out.extend(key(a, s)),
            _ => {}
        },
        _ => {}
    }
}

/// The names a block gives a value to, and the records it changes, as `x.`.
fn altered(body: &[Stmt], out: &mut BTreeSet<String>) {
    for s in body {
        match &s.kind {
            StmtKind::Let(n, e) => {
                out.insert(n.clone());
                changed(e, out);
            }
            StmtKind::Need(e, _) | StmtKind::Remove(e) | StmtKind::Expr(e) => changed(e, out),
            StmtKind::For(_, e, b) => {
                changed(e, out);
                altered(b, out);
            }
            StmtKind::If(e, a, b) => {
                changed(e, out);
                altered(a, out);
                altered(b, out);
            }
            // What follows an answer happens later, on records read again.
            StmtKind::Later(_, _, args, _) => args.iter().for_each(|a| changed(&a.value, out)),
            StmtKind::Logout => {}
        }
    }
}

/// The names of the records an expression changes, as `x.`: they are still there.
fn changed(e: &Expr, out: &mut BTreeSet<String>) {
    deep(e, &mut |e| {
        if let Kind::Change(n, _) = &e.kind {
            out.insert(format!("{n}."));
        }
    });
}

/// Converts a value to the type a place wants, or says why it cannot.
fn coerce(v: Val, want: &Ty, pos: Pos) -> Res<String> {
    if let (Some((a, b)), Some((c, d))) = (secret(&v.ty), secret(want))
        && (a < c || b > d)
    {
        return err(pos, format!("this Secret can have {a}..{b} characters, and {c}..{d} are needed here"));
    }
    match (&v.ty, want) {
        (a, b) if a == b => Ok(v.code),
        (a, _) if saved(a) => err(pos, "a saved Secret cannot be read, sent or copied; use login to check one"),
        (Ty::Secret(..), Ty::Secret(..)) => Ok(v.code),
        (Ty::Opt(a), Ty::Opt(b)) if secret(a).is_some() && secret(b).is_some() => Ok(v.code),
        (Ty::Lit(_), Ty::Text) => Ok(v.code),
        (Ty::Lit(s), Ty::Choice(o)) if o.contains(s) => Ok(v.code),
        (Ty::Lit(s), Ty::Choice(o)) => err(pos, format!("{s:?} is not an option; there is: {}", o.join(", "))),
        (Ty::Ent(a), Ty::Ref(b)) if a == b => Ok(format!("{}.id", place(&v.code))),
        (Ty::Opt(a), Ty::Opt(b)) if matches!((&**a, &**b), (Ty::Ent(a), Ty::Ref(b)) if a == b) => Ok(format!("{}.as_ref().map(|x| x.id)", place(&v.code))),
        (Ty::None, Ty::Opt(t)) => Ok(format!("None::<{}>", rust_ty(t))),
        (Ty::Opt(_), _) if v.known && !matches!(want, Ty::Opt(_)) => coerce(sure(v), want, pos),
        (Ty::Opt(_), _) if !matches!(want, Ty::Opt(_)) => err(pos, format!("this may be none, and {want} is needed here")),
        (t, Ty::Opt(inner)) if !matches!(t, Ty::Opt(_)) => Ok(format!("Some({})", coerce(v, inner, pos)?)),
        (Ty::Secret(..), _) => err(pos, "a Secret can only be saved or used to log in, never read or sent"),
        (a, b) => err(pos, format!("this is {a}, and {b} is needed here")),
    }
}

/// What is read of a record, by name.
fn columns(d: &Data) -> String {
    columns_of(d, "")
}

fn columns_of(d: &Data, whose: &str) -> String {
    let mut out = format!("{whose}id, {whose}created");
    for f in &d.fields {
        write!(out, ", {whose}\"{}\"", f.name).ok();
    }
    out
}

fn hash_some(code: &str) -> String {
    format!("match {code} {{ Some(x) => Some(hash_secret(x).await?), None => None }}")
}

fn unify(l: Val, r: Val, pos: Pos) -> Res<(String, String, Ty)> {
    let base = |t: &Ty| match t {
        Ty::Ent(e) => Ty::Ref(e.clone()),
        Ty::Opt(t) if matches!(**t, Ty::Ent(_)) => Ty::Opt(Box::new(Ty::Ref(t.to_string()))),
        t => t.clone(),
    };
    let (a, b) = (base(&l.ty), base(&r.ty));
    let want = match (&a, &b) {
        (Ty::None, _) | (_, Ty::None) if matches!(a, Ty::Opt(_)) || matches!(b, Ty::Opt(_)) => if a == Ty::None { b.clone() } else { a.clone() },
        _ if secret(&a).or(secret(&b)).is_some() || saved(&a) || saved(&b) => return err(pos, "a Secret cannot be compared; use login"),
        (Ty::None, _) | (_, Ty::None) => return err(pos, "this is never none, so the comparison is pointless"),
        (Ty::Lit(_), Ty::Lit(_)) => Ty::Text,
        (Ty::Opt(_), _) => a.clone(),
        (_, Ty::Opt(_)) | (Ty::Lit(_), _) => b.clone(),
        _ => a.clone(),
    };
    if *plain(&want) == Ty::Span {
        return err(pos, "two lengths of time cannot be compared");
    }
    let lit = matches!(a, Ty::Lit(_)) || matches!(b, Ty::Lit(_));
    if a != b && !lit && !matches!(want, Ty::Opt(_)) {
        return err(pos, format!("cannot compare {a} with {b}"));
    }
    Ok((coerce(l, &want, pos)?, coerce(r, &want, pos)?, want))
}

fn owns(e: &Expr, dotted_only: bool, is_field: &dyn Fn(&str) -> bool) -> bool {
    match &e.kind {
        Kind::Own(_) => true,
        Kind::Var(n) => !dotted_only && is_field(n),
        Kind::Field(e, _) | Kind::Not(e) => owns(e, dotted_only, is_field),
        Kind::Bin(_, a, b) => owns(a, dotted_only, is_field) || owns(b, dotted_only, is_field),
        _ => false,
    }
}

/// A condition on records that may not be there: without them it is a no,
/// never the unknown of SQL, so that `not` turns it into a yes.
fn there(of: &BTreeSet<String>, cond: String) -> String {
    let mut out = String::new();
    for j in of {
        write!(out, "{j}.id IS NOT NULL AND ").ok();
    }
    if out.is_empty() { cond } else { format!("({out}{cond})") }
}

/// A `where` that goes from a field into other data.
fn follows(e: &Expr, is_field: &dyn Fn(&str) -> bool) -> bool {
    match &e.kind {
        Kind::Field(..) => owns(e, false, is_field),
        Kind::Not(a) => follows(a, is_field),
        Kind::Bin(_, a, b) => follows(a, is_field) || follows(b, is_field),
        _ => false,
    }
}

fn uses_now(e: &Expr) -> bool {
    matches!(&e.kind, Kind::Now | Kind::Bin(..))
}

fn literal(e: &Expr, base: &Base) -> Res<(String, String)> {
    let within = |n: i64, a: i64, b: i64| if n < a || n > b { err(e.pos, "this default is out of the field's range") } else { Ok(()) };
    match (&e.kind, base) {
        (Kind::Int(n), Base::Int(a, b)) => {
            within(*n, *a, *b)?;
            Ok((n.to_string(), n.to_string()))
        }
        (Kind::Bool(b), Base::Bool) => Ok((b.to_string(), b.to_string())),
        (Kind::Now, Base::Time) => Ok(("moment".into(), "now()".into())),
        (Kind::Bin(op @ ("+" | "-"), from, by), Base::Time) if let (Kind::Now, Kind::Span(n)) = (&from.kind, &by.kind) => {
            let n = *n;
            // A thousand years.
            within(n, -31_536_000_000, 31_536_000_000)?;
            let n = if *op == "-" { -n } else { n };
            Ok((format!("(moment + chrono::Duration::seconds({n}))"), format!("(now() + interval '{n} seconds')")))
        }
        (Kind::Str(s), Base::Text(a, b)) => {
            within(s.chars().count() as i64, *a, *b)?;
            Ok((format!("{s:?}.to_string()"), format!("'{}'", s.replace('\'', "''"))))
        }
        (Kind::Str(s), Base::Choice(o)) if o.contains(s) => Ok((format!("{s:?}.to_string()"), format!("'{s}'"))),
        _ => err(e.pos, format!("this default does not fit {}", base_ty(base))),
    }
}

impl<'a> Ctx<'a> {
    fn new(prog: &'a Program, r: &'a Route, n: usize) -> Self {
        Ctx { prog, route: r, guards: BTreeSet::new(), locked: BTreeSet::new(), lets: BTreeSet::new(), thens: vec![], n, detached: false, known: BTreeSet::new(), lifts: false, fills: false, moment: false, foot: Footprint { route: format!("{} {}", r.method.to_uppercase(), r.path), ..Default::default() } }
    }
}

impl Column {
    fn seconds(&self) -> String {
        if self.epoch { self.code.clone() } else { format!("extract(epoch from {})", self.code) }
    }
}

impl Ctx<'_> {
    fn read(&mut self, d: &str, f: &str) {
        touch(&mut self.foot.reads, d, f);
    }
    fn write(&mut self, d: &str, f: &str) {
        touch(&mut self.foot.writes, d, f);
    }

    /// A default, for a value that was not given.
    fn default(&mut self, def: &Expr, base: &Base) -> Res<String> {
        self.moment |= uses_now(def);
        Ok(literal(def, base)?.0)
    }

    /// From here on, what this condition being `yes` says. If it changes
    /// a record itself, what it checked of it may no longer be so.
    fn given(&mut self, e: &Expr, yes: bool, s: &Scope) {
        let (mut names, mut new) = (BTreeSet::new(), BTreeSet::new());
        changed(e, &mut names);
        learn(e, yes, s, &mut new);
        self.known.extend(new.into_iter().filter(|k| !names.iter().any(|n| k.starts_with(n))));
    }
    /// This name has another value now or, as `x.`, the fields of this record.
    fn forget(&mut self, n: &str) {
        let of = format!("{}.", n.trim_end_matches('.'));
        self.known.retain(|k| k != n && !k.starts_with(&of));
    }

    fn bool(&mut self, e: &Expr, s: &Scope) -> Res<String> {
        let v = self.expr(e, s)?;
        coerce(v, &Ty::Bool, e.pos)
    }

    fn expr(&mut self, e: &Expr, s: &Scope) -> Res<Val> {
        let known = !self.known.is_empty() && key(e, s).is_some_and(|k| self.known.contains(&k));
        let val = |code: String, ty: Ty| Ok(Val { known, code, ty });
        match &e.kind {
            Kind::Int(n) => val(format!("{n}i64"), Ty::Int),
            Kind::Str(t) => val(format!("{t:?}.to_string()"), Ty::Lit(t.clone())),
            Kind::Bool(b) => val(b.to_string(), Ty::Bool),
            Kind::None => val("None".into(), Ty::None),
            Kind::Now => {
                self.moment = true;
                val("moment".into(), Ty::Time)
            }
            Kind::Span(n) => val(format!("{n}i64"), Ty::Span),
            Kind::Own(n) => err(e.pos, format!("`.{n}` only makes sense inside a `where`")),
            Kind::Var(n) => match s.get(n) {
                Some(t) => val(format!("v_{n}.clone()"), t.clone()),
                None if n == "me" && matches!(self.route.who, Who::By(_)) => err(e.pos, "`by` says who `me` is, so it cannot use it"),
                None if n == "me" => err(e.pos, "a public route does not know who `me` is; use `by`"),
                None => err(e.pos, format!("nothing here is called {n}")),
            },
            Kind::Field(inner, name) => {
                let v = sure(self.expr(inner, s)?);
                if let Ty::Reply(svc, act) = &v.ty {
                    let fields = self.prog.service(e.pos, svc, act)?.reply.as_deref().unwrap_or_default();
                    let Some(f) = fields.iter().find(|f| f.name == *name) else {
                        return err(e.pos, format!("the answer of {svc}.{act} has no {name}; it has: {}", list_names(fields.iter().map(|f| &f.name))));
                    };
                    let t = base_ty(&self.prog.resolve(f.pos, &f.base)?);
                    return val(format!("a_{name}.clone()"), if f.opt { Ty::Opt(Box::new(t)) } else { t });
                }
                if matches!(&inner.kind, Kind::Var(m) if m == "me") && name != "id" && !self.locked.contains("me")
                    && let Ty::Ent(d) = &v.ty
                {
                    self.guards.insert(d.clone());
                }
                if name == "length" && matches!(v.ty, Ty::Text | Ty::Lit(_)) {
                    return val(format!("({}.chars().count() as i64)", v.code), Ty::Int);
                }
                if name == "length" && self.lifts && v.ty == Ty::Opt(Box::new(Ty::Text)) {
                    return val(format!("{}.map(|t| t.chars().count() as i64)", v.code), Ty::Opt(Box::new(Ty::Int)));
                }
                let (data, base) = match &v.ty {
                    Ty::Ent(d) => (d.clone(), place(&v.code).to_string()),
                    Ty::Ref(d) => {
                        self.read(d, "*");
                        self.guards.insert(d.clone());
                        (d.clone(), load(d, &v.code, false))
                    }
                    Ty::Opt(_) => return err(e.pos, "this may be none, so it has no fields; first check it is `!= none`"),
                    t => return err(e.pos, format!("{t} has no fields")),
                };
                let ty = as_saved(self.prog.field_ty(e.pos, &data, name)?);
                if matches!(&inner.kind, Kind::Var(m) if m == "me") {
                    self.read(&data, name);
                }
                let column = if name == "id" || name == "created" { name.clone() } else { format!("f_{name}") };
                val(format!("{base}.{column}.clone()"), ty)
            }
            Kind::Not(x) => val(format!("!({})", self.bool(x, s)?), Ty::Bool),
            Kind::Bin(op @ ("&&" | "||"), a, b) => {
                let l = self.bool(a, s)?;
                let before = self.known.clone();
                // The second is only looked at if the first left it open.
                self.given(a, *op == "&&", s);
                let r = self.bool(b, s)?;
                self.known.retain(|k| before.contains(k));
                val(format!("({l} {op} {r})"), Ty::Bool)
            }
            Kind::Bin("has", a, b) => {
                let (l, r) = (self.expr(a, s)?, self.expr(b, s)?);
                let (l, r) = (coerce(l, &Ty::Text, a.pos)?, coerce(r, &Ty::Text, b.pos)?);
                val(format!("has(&{l}, &{r})"), Ty::Bool)
            }
            Kind::Bin(op @ ("+" | "-" | "*" | "/" | "%"), a, b) => {
                let (l, r) = (sure(self.expr(a, s)?), sure(self.expr(b, s)?));
                let ty = calc(e, &l.ty, &r.ty)?;
                let first = *plain(&l.ty) == Ty::Time;
                // Each side as what it is, now that they are known to fit.
                let side = |v: Val, pos: Pos| {
                    let want = if ty == Ty::Text && matches!(v.ty, Ty::Opt(_)) { Ty::Text } else { plain(&v.ty).clone() };
                    coerce(v, &want, pos)
                };
                let opt = |v: &Val| matches!(v.ty, Ty::Opt(_));
                let lifted = self.lifts && (opt(&l) || opt(&r));
                let (l, r, from) = if lifted {
                    let mut from = Vec::new();
                    let mut open = |v: Val, name: &str, pos: Pos| {
                        from.push(match v.ty {
                            Ty::Opt(_) => v.code,
                            _ => format!("Some({})", side(v, pos)?),
                        });
                        Ok::<_, Diag>(name.to_string())
                    };
                    let (l, r) = (open(l, "l", a.pos)?, open(r, "r", b.pos)?);
                    (l, r, from.join(", "))
                } else {
                    (side(l, a.pos)?, side(r, b.pos)?, String::new())
                };
                let code = match (&ty, *op) {
                    (Ty::Text, _) => format!("joined(format!(\"{{}}{{}}\", {l}, {r}))?"),
                    (Ty::Time, "-") => format!("shift({l}, minus(0i64, {r})?)?"),
                    (Ty::Time, _) if first => format!("shift({l}, {r})?"),
                    // What is written first happens first.
                    (Ty::Time, _) => format!("{{ let by = {l}; shift({r}, by)? }}"),
                    (_, op) => {
                        let f = match op {
                            "+" => "plus",
                            "-" => "minus",
                            "*" => "times",
                            "/" => "over",
                            _ => "rest",
                        };
                        format!("{f}({l}, {r})?")
                    }
                };
                if lifted {
                    return val(format!("match ({from}) {{ (Some(l), Some(r)) => Some({code}), _ => None }}"), Ty::Opt(Box::new(ty)));
                }
                val(code, ty)
            }
            Kind::Bin(op, a, b) => {
                let (mut l, mut r) = (self.expr(a, s)?, self.expr(b, s)?);
                if !matches!(*op, "==" | "!=") {
                    (l, r) = (sure(l), sure(r));
                }
                let (l, r, t) = unify(l, r, e.pos)?;
                self.ordered(op, &t, e.pos)?;
                val(format!("({l} {op} {r})"), Ty::Bool)
            }
            Kind::Add(d, args) => self.add(e.pos, d, args, s),
            Kind::Change(v, args) => self.change(e.pos, v, args.as_deref(), s),
            Kind::Login(d, args) => self.login(e.pos, d, args, s),
            Kind::Query(q) => self.query(e.pos, q, s, false),
        }
    }

    fn ordered(&self, op: &str, t: &Ty, pos: Pos) -> Res<()> {
        if matches!(op, "==" | "!=") || matches!(t, Ty::Int | Ty::Time | Ty::Text) {
            return Ok(());
        }
        err(pos, format!("{t} has no order, so `{op}` does not apply"))
    }

    /// Turns a value into what its column stores.
    fn store(&self, v: Val, want: &Ty, pos: Pos) -> Res<String> {
        let code = coerce(v, want, pos)?;
        Ok(match (secret(want), want) {
            (None, _) => code,
            (_, Ty::Opt(_)) => hash_some(&code),
            _ => format!("hash_secret({code}).await?"),
        })
    }

    fn add(&mut self, pos: Pos, data: &str, args: &[Arg], s: &Scope) -> Res<Val> {
        let d = self.prog.get(pos, data)?;
        let (mut cols, mut binds) = (vec![], String::new());
        let mut seen = BTreeSet::new();
        for a in args {
            let f = self.prog.field(a.pos, data, &a.name)?;
            if !seen.insert(&a.name) {
                return err(a.pos, format!("{} is given twice", a.name));
            }
            let want = self.prog.field_ty(a.pos, data, &a.name)?;
            let mut v = self.expr(&a.value, s)?;
            // A parameter left out falls back to the field's default.
            // If the field can be none, `none` is also something to say.
            let left_out = matches!(&a.value.kind, Kind::Var(v) if self.route.params.iter().any(|p| p.opt && p.name == *v));
            if let (Ty::Opt(inner), true, Some(def)) = (v.ty.clone(), !f.opt || left_out, &f.default) {
                let rust = self.default(def, &self.prog.resolve(f.pos, &f.base)?)?;
                v = Val { known: false, code: format!("{}.unwrap_or_else(|| {rust})", v.code), ty: *inner };
            }
            let code = self.store(v, &want, a.pos)?;
            cols.push(format!("\"{}\"", a.name));
            write!(binds, ".bind({code})").ok();
        }
        // The database has its own clock, and `now` is one for the whole route.
        for f in d.fields.iter().filter(|f| !seen.contains(&f.name)) {
            if let Some(def) = f.default.as_ref().filter(|e| uses_now(e)) {
                let rust = self.default(def, &Base::Time)?;
                cols.push(format!("\"{}\"", f.name));
                write!(binds, ".bind({rust})").ok();
            }
        }
        let lacking: Vec<_> = d.fields.iter().filter(|f| !f.opt && f.default.is_none() && !seen.contains(&f.name)).map(|f| f.name.clone()).collect();
        if !lacking.is_empty() {
            return err(pos, format!("a new {data} also needs: {}", lacking.join(", ")));
        }
        self.write(data, "*");
        let sql = if cols.is_empty() {
            format!("INSERT INTO \"{data}\" DEFAULT VALUES RETURNING {}", columns(d))
        } else {
            let marks: Vec<_> = (1..=cols.len()).map(|i| format!("${i}")).collect();
            format!("INSERT INTO \"{data}\" ({}) VALUES ({}) RETURNING {}", cols.join(", "), marks.join(", "), columns(d))
        };
        Ok(Val { known: false, code: format!("{data}::from_row(&sqlx::query({sql:?}){binds}.fetch_one(&mut *c).await?)?"), ty: Ty::Ent(data.into()) })
    }

    fn change(&mut self, pos: Pos, var: &str, args: Option<&[Arg]>, s: &Scope) -> Res<Val> {
        let Some(data) = s.get(var).and_then(record).cloned() else {
            return err(pos, format!("change needs the name of a record, and {var} is not one"));
        };
        let opt = matches!(s.get(var), Some(Ty::Opt(_)));
        if opt && !self.known.contains(var) {
            return err(pos, format!("{var} may be none; first check it is `!= none`"));
        }
        let d = self.prog.get(pos, &data)?;
        let auto: Vec<Arg>;
        let args = match args {
            Some(a) => a,
            None => {
                // `change post` alone applies the parameters named like its fields.
                auto = self
                    .route
                    .params
                    .iter()
                    .filter(|p| d.fields.iter().any(|f| f.name == p.name))
                    .map(|p| Arg { pos, name: p.name.clone(), value: Expr { pos, kind: Kind::Var(p.name.clone()) } })
                    .collect();
                &auto
            }
        };
        if args.is_empty() {
            return err(pos, format!("change {var} to what? No parameter is named like a field of {data}"));
        }
        let (mut sets, mut binds) = (vec![], String::new());
        for (i, a) in args.iter().enumerate() {
            if args[..i].iter().any(|b| b.name == a.name) {
                return err(a.pos, format!("{} is given twice", a.name));
            }
            // `id` and `created` can be read, but they are not declared.
            self.prog.field(a.pos, &data, &a.name)?;
            let want = self.prog.field_ty(a.pos, &data, &a.name)?;
            let v = self.expr(&a.value, s)?;
            let n = i + 1;
            let from_param = matches!(&a.value.kind, Kind::Var(v) if self.route.params.iter().any(|p| p.opt && p.name == *v));
            let code = if let (true, Ty::Opt(inner)) = (from_param, v.ty.clone()) {
                // Left out by the client: keep what is there.
                sets.push(format!("\"{0}\" = COALESCE(${n}, \"{0}\")", a.name));
                let plain = if let Ty::Opt(t) = &want { (**t).clone() } else { want.clone() };
                let record = matches!(*inner, Ty::Ent(_));
                coerce(Val { known: false, code: String::new(), ty: *inner }, &plain, a.pos)?;
                if record {
                    coerce(v, &Ty::Opt(Box::new(plain)), a.pos)?
                } else if secret(&plain).is_some() {
                    hash_some(&v.code)
                } else {
                    v.code
                }
            } else {
                sets.push(format!("\"{}\" = ${n}", a.name));
                self.store(v, &want, a.pos)?
            };
            write!(binds, ".bind({code})").ok();
            self.write(&data, &a.name);
        }
        let sql = format!("UPDATE \"{data}\" SET {} WHERE id = ${} RETURNING {}", sets.join(", "), args.len() + 1, columns(d));
        self.forget(&format!("{var}."));
        let code = if opt {
            format!("{{ let new = {data}::from_row(&sqlx::query({sql:?}){binds}.bind(given(v_{var}.clone())?.id).fetch_one(&mut *c).await?)?; v_{var} = Some(new.clone()); new }}")
        } else {
            format!("{{ v_{var} = {data}::from_row(&sqlx::query({sql:?}){binds}.bind(v_{var}.id).fetch_one(&mut *c).await?)?; v_{var}.clone() }}")
        };
        Ok(Val { known: false, code, ty: Ty::Ent(data) })
    }

    fn login(&mut self, pos: Pos, data: &str, args: &[Arg], s: &Scope) -> Res<Val> {
        let (mut key, mut secret) = (None, None);
        for a in args {
            let f = self.prog.field(a.pos, data, &a.name)?;
            let want = self.prog.field_ty(a.pos, data, &a.name)?;
            let v = self.expr(&a.value, s)?;
            // Any length can be tried: only the right one opens.
            let want = if let (Ty::Secret(..), Ty::Secret(..)) = (&want, &v.ty) { v.ty.clone() } else { want };
            let code = coerce(v, &want, a.pos)?;
            let place = match want {
                Ty::Secret(..) => &mut secret,
                Ty::Text if f.unique => &mut key,
                _ => return err(a.pos, "login takes a unique Text field and a Secret one"),
            };
            if place.replace((a.name.clone(), code)).is_some() {
                return err(a.pos, "login takes one unique Text field and one Secret, and this is one more");
            }
        }
        let (Some((k, kc)), Some((p, pc))) = (key, secret) else {
            return err(pos, "login takes a unique Text field and a Secret one");
        };
        self.read(data, &k);
        self.read(data, &p);
        self.write("sessions", "*");
        let sql = format!("SELECT id, \"{p}\" FROM \"{data}\" WHERE \"{k}\" = $1");
        Ok(Val { known: false, code: format!("{{ let key = {kc}; let secret = {pc}; login(&mut *c, {data:?}, {sql:?}, key, secret).await? }}"), ty: Ty::Token })
    }

    fn filter(&mut self, q: &Query, s: &Scope) -> Res<Filter> {
        let mut f = Filter::default();
        let Some(e) = &q.filter else { return Ok(f) };
        let dotted = owns(e, true, &|_| false);
        if !dotted {
            self.unambiguous(e, &q.data, s)?;
        }
        f.follows = follows(e, &|n| !s.contains_key(n) && self.prog.field_ty(e.pos, &q.data, n).is_ok());
        let (cond, ty) = self.sql(e, &q.data, s, &mut f)?;
        if ty != Ty::Bool {
            return err(e.pos, format!("a `where` needs a yes or no, and this is {ty}"));
        }
        f.cond = format!(" WHERE {cond}");
        if f.follows {
            self.guards.insert(q.data.clone());
        }
        Ok(f)
    }

    fn unambiguous(&self, e: &Expr, data: &str, s: &Scope) -> Res<()> {
        match &e.kind {
            Kind::Var(n) if s.contains_key(n) && self.prog.field_ty(e.pos, data, n).is_ok() => {
                err(e.pos, format!("{n} is both a field of {data} and a name in this route; write the field as .{n}"))
            }
            Kind::Field(a, _) | Kind::Not(a) => self.unambiguous(a, data, s),
            Kind::Bin(_, a, b) => {
                self.unambiguous(a, data, s)?;
                self.unambiguous(b, data, s)
            }
            _ => Ok(()),
        }
    }

    /// The column a name refers to, if it is one.
    fn column(&mut self, e: &Expr, data: &str, s: &Scope, f: &mut Filter) -> Res<Option<Column>> {
        let name = match &e.kind {
            Kind::Own(n) => n,
            Kind::Var(n) => {
                let is_field = self.prog.field_ty(e.pos, data, n).is_ok();
                if s.contains_key(n) {
                    return Ok(None);
                }
                if !is_field && self.fills {
                    self.prog.field(e.pos, data, n)?;
                }
                if !is_field {
                    return err(e.pos, format!("{n} is neither a field of {data} nor a name in this route"));
                }
                n
            }
            Kind::Field(from, name) => {
                let prog = self.prog;
                if !self.fills && !owns(from, false, &|n| !s.contains_key(n) && prog.field_ty(e.pos, data, n).is_ok()) {
                    return Ok(None);
                }
                let found = if self.fills { Some(self.operand(from, data, s, f)?) } else { self.column(from, data, s, f)? };
                let Some(from) = found else {
                    return err(e.pos, "this is not supported inside a `where` yet");
                };
                if name == "length" && matches!(plain(&from.ty), Ty::Text | Ty::Lit(_)) {
                    let ty = if matches!(from.ty, Ty::Opt(_)) { Ty::Opt(Box::new(Ty::Int)) } else { Ty::Int };
                    return Ok(Some(Column { code: format!("char_length({})", from.code), ty, ..from }));
                }
                let (to, opt) = match &from.ty {
                    Ty::Ref(d) => (d, false),
                    Ty::Opt(t) => match &**t {
                        Ty::Ref(d) => (d, true),
                        t => return err(e.pos, format!("{t} has no fields")),
                    },
                    t => return err(e.pos, format!("{t} has no fields")),
                };
                let ty = prog.field_ty(e.pos, to, name)?;
                self.read(to, name);
                self.guards.insert(to.clone());
                let maybe = opt || !from.of.is_empty();
                let at = f.joins.iter().position(|j| j.on == from.code).unwrap_or_else(|| {
                    f.joins.push(Join { on: from.code.clone(), to: to.clone(), maybe });
                    f.joins.len() - 1
                });
                let whose = format!("j{}", at + 1);
                return Ok(Some(Column { code: format!("{whose}.\"{name}\""), ty, of: maybe.then_some(whose).into_iter().collect(), epoch: false }));
            }
            Kind::Bin(op @ ("+" | "-" | "*" | "/" | "%"), a, b) => {
                let prog = self.prog;
                let is_field = |n: &str| !s.contains_key(n) && prog.field_ty(e.pos, data, n).is_ok();
                if !self.fills && !owns(e, false, &is_field) {
                    return Ok(None);
                }
                let l = self.operand(a, data, s, f)?;
                let r = self.operand(b, data, s, f)?;
                let ty = calc(e, &l.ty, &r.ty)?;
                // Without a value, or divided by zero, it is none.
                let zero = matches!(*op, "/" | "%") && !matches!(b.kind, Kind::Int(_));
                let opt = zero || [&l.ty, &r.ty].iter().any(|t| matches!(t, Ty::Opt(_)));
                let side = |c: &Column| match (&ty, plain(&c.ty)) {
                    (Ty::Text, Ty::Int) => format!("{}::text", c.code),
                    (Ty::Text, _) => c.code.clone(),
                    (_, Ty::Time) => c.seconds(),
                    // A numeric has no limit, so no record can make the query fail.
                    _ => format!("{}::numeric", c.code),
                };
                let (lc, rc) = (side(&l), side(&r));
                let code = match *op {
                    "+" if ty == Ty::Text => format!("({lc} || {rc})"),
                    "/" | "%" => format!("{}({lc}, {})", if *op == "/" { "div" } else { "mod" }, if zero { format!("NULLIF({rc}, 0)") } else { rc }),
                    op => format!("({lc} {op} {rc})"),
                };
                let epoch = ty == Ty::Time;
                return Ok(Some(Column { code, ty: if opt { Ty::Opt(Box::new(ty)) } else { ty }, of: l.of.into_iter().chain(r.of).collect(), epoch }));
            }
            _ => return Ok(None),
        };
        let ty = self.prog.field_ty(e.pos, data, name)?;
        self.read(data, name);
        let whose = if f.follows { format!("\"{data}\".") } else { String::new() };
        Ok(Some(Column { code: format!("{whose}\"{name}\""), ty, of: BTreeSet::new(), epoch: false }))
    }

    /// One side of an operation with fields: another field, or a value of the route.
    fn operand(&mut self, e: &Expr, data: &str, s: &Scope, f: &mut Filter) -> Res<Column> {
        if let Some(c) = self.column(e, data, s, f)? {
            return Ok(c);
        }
        let v = sure(self.value(e, s)?);
        let code = match e.kind {
            Kind::Int(n) | Kind::Span(n) => format!("({n})"),
            _ => self.bind(e, v.code, f)?,
        };
        Ok(Column { code, ty: v.ty, of: BTreeSet::new(), epoch: false })
    }

    /// A value that does not come from a field, for the database.
    fn bind(&self, e: &Expr, code: String, f: &mut Filter) -> Res<String> {
        if !self.fills {
            f.binds.push(code);
            return Ok(format!("${}", f.binds.len()));
        }
        match &e.kind {
            Kind::Int(n) | Kind::Span(n) => Ok(format!("({n})")),
            Kind::Bool(b) => Ok(b.to_string()),
            Kind::Str(t) => Ok(format!("'{}'::text", t.replace('\'', "''"))),
            _ => err(e.pos, "`from` only knows the fields of each record and what is written here"),
        }
    }

    fn sql(&mut self, e: &Expr, data: &str, s: &Scope, f: &mut Filter) -> Res<(String, Ty)> {
        if let Some(c) = self.column(e, data, s, f)? {
            return Ok((there(&c.of, c.code), c.ty));
        }
        let prog = self.prog;
        let is_field = |n: &str| !s.contains_key(n) && prog.field_ty(e.pos, data, n).is_ok();
        // What is joined by `and`, `or` and `not` is always taken one by one:
        // it cannot matter whether a part mentions a field.
        // In `from` everything is for the database to do.
        let alone = match &e.kind {
            Kind::Not(_) | Kind::Bin("&&" | "||", ..) => false,
            Kind::Bin(..) => !self.fills,
            _ => true,
        };
        if alone && !owns(e, false, &is_field) {
            let v = match self.maybe(e, s)? {
                Some(v) => v,
                None => self.value(e, s)?,
            };
            let code = coerce(v, &Ty::Bool, e.pos)?;
            return Ok((self.bind(e, code, f)?, Ty::Bool));
        }
        match &e.kind {
            Kind::Not(x) => {
                let before = std::mem::take(&mut f.unknown);
                let (c, t) = self.sql(x, data, s, f)?;
                self.yes_no(&t, x.pos)?;
                // Only `not` tells a no from an unknown, and here it is a no.
                let c = if f.unknown { format!("COALESCE({c}, false)") } else { c };
                f.unknown = before;
                Ok((format!("(NOT {c})"), Ty::Bool))
            }
            Kind::Bin(op @ ("&&" | "||"), a, b) => {
                let (l, lt) = self.sql(a, data, s, f)?;
                let (r, rt) = self.sql(b, data, s, f)?;
                self.yes_no(&lt, a.pos)?;
                self.yes_no(&rt, b.pos)?;
                Ok((format!("({l} {} {r})", if *op == "&&" { "AND" } else { "OR" }), Ty::Bool))
            }
            Kind::Bin(op, a, b) => {
                let mut side = |e: &Expr| match e.kind {
                    Kind::None => Ok(None),
                    _ if self.fills => self.operand(e, data, s, f).map(Some),
                    _ => self.column(e, data, s, f),
                };
                let (left, right) = (side(a)?, side(b)?);
                let of: BTreeSet<String> = [&left, &right].into_iter().flatten().flat_map(|c| c.of.clone()).collect();
                let (l, r, ty) = match (left, right) {
                    (Some(l), Some(r)) => {
                        let (_, _, t) = unify(Val { known: false, code: String::new(), ty: l.ty.clone() }, Val { known: false, code: String::new(), ty: r.ty.clone() }, e.pos)?;
                        if l.epoch || r.epoch { (l.seconds(), r.seconds(), t) } else { (l.code, r.code, t) }
                    }
                    (Some(Column { code: col, ty: ct, epoch, .. }), None) | (None, Some(Column { code: col, ty: ct, epoch, .. })) => {
                        let first = owns(a, false, &is_field);
                        let other = if first { b } else { a };
                        if owns(other, false, &is_field) {
                            return err(other.pos, "a `where` compares fields and values, not the result of another comparison");
                        }
                        let v = self.value(other, s)?;
                        if v.ty == Ty::None {
                            if *plain(&ct) == Ty::Span {
                                return err(e.pos, "a length of time cannot be compared; compare what it is calculated from");
                            }
                            if !matches!(ct, Ty::Opt(_)) {
                                return err(e.pos, "this field is never none");
                            }
                            return match *op {
                                "==" => Ok((there(&of, format!("({col} IS NULL)")), Ty::Bool)),
                                "!=" => Ok((there(&of, format!("({col} IS NOT NULL)")), Ty::Bool)),
                                _ => err(e.pos, "none can only be compared with == or !="),
                            };
                        }
                        let (_, code, t) = unify(Val { known: false, code: col.clone(), ty: ct }, v, e.pos)?;
                        let mark = self.bind(other, code, f)?;
                        let mark = if epoch { format!("extract(epoch from {mark})") } else { mark };
                        if first { (col, mark, t) } else { (mark, col, t) }
                    }
                    (None, None) => return err(e.pos, "a `where` compares fields and values, not the result of another comparison"),
                };
                let plain = plain(&ty).clone();
                let opt = matches!(ty, Ty::Opt(_));
                f.unknown |= opt && !matches!(*op, "==" | "!=");
                Ok((
                    there(&of, match *op {
                        "has" if plain == Ty::Text => format!("(position(lower({r}) in lower({l})) > 0)"),
                        "has" => return err(e.pos, "`has` searches inside Text"),
                        "==" if opt => format!("({l} IS NOT DISTINCT FROM {r})"),
                        "!=" if opt => format!("({l} IS DISTINCT FROM {r})"),
                        "==" => format!("({l} = {r})"),
                        "!=" => format!("({l} <> {r})"),
                        op => {
                            self.ordered(op, &plain, e.pos)?;
                            format!("({l} {op} {r})")
                        }
                    }),
                    Ty::Bool,
                ))
            }
            _ => err(e.pos, "this is not supported inside a `where` yet"),
        }
    }

    /// A value of the route, inside a `where`.
    fn value(&mut self, e: &Expr, s: &Scope) -> Res<Val> {
        if self.fills && !matches!(e.kind, Kind::Int(_) | Kind::Span(_) | Kind::Str(_) | Kind::Bool(_) | Kind::None) {
            return err(e.pos, "`from` only knows the fields of each record and what is written here");
        }
        let before = std::mem::replace(&mut self.lifts, true);
        let v = self.expr(e, s);
        self.lifts = before;
        v
    }

    /// Compares, inside a `where`, two values of the route of which some may be none.
    fn maybe(&mut self, e: &Expr, s: &Scope) -> Res<Option<Val>> {
        let Kind::Bin(op @ ("<" | "<=" | ">" | ">=" | "has"), a, b) = &e.kind else { return Ok(None) };
        let (l, r) = (sure(self.value(a, s)?), sure(self.value(b, s)?));
        if !matches!(l.ty, Ty::Opt(_)) && !matches!(r.ty, Ty::Opt(_)) {
            return Ok(None);
        }
        let side = |v: Val, name: &str| match v.ty {
            Ty::Opt(t) => (v.code, Val { known: false, code: format!("{name}.clone()"), ty: *t }),
            ty => (format!("Some({})", v.code), Val { known: false, code: format!("{name}.clone()"), ty }),
        };
        let ((lc, l), (rc, r)) = (side(l, "l"), side(r, "r"));
        let cond = if *op == "has" {
            format!("has(&{}, &{})", coerce(l, &Ty::Text, a.pos)?, coerce(r, &Ty::Text, b.pos)?)
        } else {
            let (l, r, t) = unify(l, r, e.pos)?;
            self.ordered(op, &t, e.pos)?;
            format!("{l} {op} {r}")
        };
        Ok(Some(Val { known: false, code: format!("match ({lc}, {rc}) {{ (Some(l), Some(r)) => {cond}, _ => false }}"), ty: Ty::Bool }))
    }

    fn yes_no(&self, t: &Ty, pos: Pos) -> Res<()> {
        if *t == Ty::Bool { Ok(()) } else { err(pos, format!("a yes or no is needed here, and this is {t}")) }
    }

    fn query(&mut self, pos: Pos, q: &Query, s: &Scope, lock: bool) -> Res<Val> {
        let data = &q.data;
        let d = self.prog.get(pos, data)?;
        let f = self.filter(q, s)?;
        let (bound, cond) = (f.bound(), format!("{}{}", f.joined(), f.cond));
        let whose = if f.follows { format!("\"{data}\".") } else { String::new() };
        let all = columns_of(d, &whose);
        let hold = match (lock, f.follows) {
            (false, _) => String::new(),
            (true, false) => " FOR UPDATE".into(),
            // What it refers to is only looked at.
            (true, true) => format!(" FOR UPDATE OF \"{data}\""),
        };
        self.guards.insert(data.clone());
        match q.pick {
            Pick::Many | Pick::One => self.read(data, "*"),
            // Even without a filter, how many there are depends on their existence.
            _ => self.read(data, "id"),
        }
        Ok(match q.pick {
            Pick::Count => {
                let sql = format!("SELECT count(*) FROM \"{data}\"{cond}");
                Val { known: false, code: format!("sqlx::query_scalar::<_, i64>({sql:?}){bound}.fetch_one(&mut *c).await?"), ty: Ty::Int }
            }
            Pick::Any => {
                let sql = format!("SELECT EXISTS (SELECT 1 FROM \"{data}\"{cond})");
                Val { known: false, code: format!("sqlx::query_scalar::<_, bool>({sql:?}){bound}.fetch_one(&mut *c).await?"), ty: Ty::Bool }
            }
            Pick::One => {
                let sql = format!("SELECT {all} FROM \"{data}\"{cond} ORDER BY {whose}id{} LIMIT 1{hold}", if q.newest { " DESC" } else { "" });
                let Some(o) = &q.otherwise else { return err(pos, "one needs an `else`") };
                self.waited_for(pos)?;
                let no = self.otherwise(o, data);
                Val {
                    known: false, code: format!("match sqlx::query({sql:?}){bound}.fetch_optional(&mut *c).await? {{ Some(r) => {data}::from_row(&r)?, None => return Err({no}) }}"),
                    ty: Ty::Ent(data.clone()),
                }
            }
            Pick::Many => {
                let mut sql = format!("SELECT {all} FROM \"{data}\"{cond} ORDER BY {whose}id{}", if q.newest { " DESC" } else { "" });
                let mut bound = bound;
                if let Some(n) = q.per_page {
                    if s.get("page") != Some(&Ty::Int) {
                        return err(pos, "`per page` needs the route to take a `page` parameter");
                    }
                    let good = match self.route.params.iter().find(|p| p.name == "page").map(|p| &p.base) {
                        Some(None) => true,
                        Some(Some(b)) => matches!(self.prog.resolve(pos, b)?, Base::Int(a, b) if a >= 1 && b <= LAST_PAGE),
                        None => false,
                    };
                    if !good {
                        return err(pos, format!("`page` must be a parameter without a type, or an Int within 1..{LAST_PAGE}"));
                    }
                    write!(sql, " LIMIT {n} OFFSET ${}", f.binds.len() + 1).ok();
                    write!(bound, ".bind((v_page - 1) * {n})").ok();
                }
                sql.push_str(&hold);
                Val { known: false, code: format!("rows::<{data}>(sqlx::query({sql:?}){bound}.fetch_all(&mut *c).await?)?"), ty: Ty::List(data.clone(), q.per_page.is_some()) }
            }
        })
    }

    fn otherwise(&self, o: &Else, what: &str) -> String {
        match (o.kind.as_str(), &o.message) {
            ("missing", None) => format!("Error::missing({what:?})"),
            ("missing", Some(m)) => format!("Error::new(404, \"missing\", {m:?})"),
            (k, m) => format!("Error::{k}({:?})", m.clone().unwrap_or_default()),
        }
    }

    fn waited_for(&self, pos: Pos) -> Res<()> {
        if !self.detached {
            return Ok(());
        }
        err(pos, "nobody is waiting for an answer here, so nothing can be refused; use `if`")
    }

    /// The value of a line that gives a name, locked if it will change.
    fn named(&mut self, n: &str, e: &Expr, s: &Scope) -> Res<Val> {
        let lock = self.locked.contains(n);
        let v = match &e.kind {
            Kind::Query(q) => self.query(e.pos, q, s, lock && matches!(q.pick, Pick::One | Pick::Many))?,
            _ => self.expr(e, s)?,
        };
        Ok(match v.ty {
            Ty::Lit(_) => Val { ty: Ty::Text, ..v },
            // Naming what a field points to loads it.
            Ty::Ref(d) => {
                self.read(&d, "*");
                if !lock {
                    self.guards.insert(d.clone());
                }
                Val { known: false, code: load(&d, &v.code, lock), ty: Ty::Ent(d) }
            }
            Ty::Opt(t) if matches!(*t, Ty::Ref(_)) => {
                let d = t.to_string();
                self.read(&d, "*");
                if !lock {
                    self.guards.insert(d.clone());
                }
                Val { known: v.known, code: format!("{{ let id = {}; load_some::<{d}>(&mut *c, id, {lock}).await? }}", v.code), ty: Ty::Opt(Box::new(Ty::Ent(d))) }
            }
            ty => Val { ty, ..v },
        })
    }

    /// Asking who `me` is only reads its id; using the record reads all of it.
    fn whole_me(&mut self, e: &Expr, v: &Val) {
        if let (Kind::Var(n) | Kind::Change(n, _), Ty::Ent(d)) = (&e.kind, &v.ty)
            && n == "me"
        {
            self.read(d, "*");
        }
    }

    fn removed(&mut self, data: &str) {
        let mut todo = vec![data.to_string()];
        let mut done = BTreeSet::new();
        while let Some(d) = todo.pop() {
            if !done.insert(d.clone()) {
                continue;
            }
            self.write(&d, "*");
            for other in &self.prog.data {
                if other.fields.iter().any(|f| f.cascade && matches!(self.prog.resolve(f.pos, &f.base), Ok(Base::Ref(to)) if to == d)) {
                    todo.push(other.name.clone());
                }
            }
        }
    }

    /// Emits a block. Returns the value of its last line when `tail` is set.
    fn block(&mut self, body: &[Stmt], s: &mut Scope, out: &mut String, tail: bool) -> Res<Option<Val>> {
        for (i, st) in body.iter().enumerate() {
            match &st.kind {
                StmtKind::Let(n, e) => {
                    not_me(st.pos, n)?;
                    let v = self.named(n, e, s)?;
                    // A name that is never none can take what is known to be there.
                    let v = if matches!(s.get(n), Some(t) if !matches!(t, Ty::Opt(_))) { sure(v) } else { v };
                    self.whole_me(e, &v);
                    self.forget(n);
                    if v.known && matches!(v.ty, Ty::Opt(_)) {
                        self.known.insert(n.clone());
                    }
                    if v.ty == Ty::None {
                        return err(st.pos, "none alone has no type");
                    }
                    if matches!(v.ty, Ty::Reply(..)) {
                        return err(st.pos, format!("{n} would be a whole answer; take one of its fields"));
                    }
                    if let Some(old) = s.get(n) {
                        if !self.lets.contains(n) {
                            return err(st.pos, format!("{n} already has a value; pick another name"));
                        }
                        if *old != v.ty {
                            return err(st.pos, format!("{n} is {old}, and this is {}", v.ty));
                        }
                        writeln!(out, "    v_{n} = {};", v.code).ok();
                        continue;
                    }
                    self.lets.insert(n.clone());
                    writeln!(out, "    let mut v_{n} = {};", v.code).ok();
                    s.insert(n.clone(), v.ty);
                }
                StmtKind::Need(e, o) => {
                    self.waited_for(st.pos)?;
                    let cond = self.bool(e, s)?;
                    let no = self.otherwise(o, "record");
                    writeln!(out, "    if !({cond}) {{ return Err({no}); }}").ok();
                    self.given(e, true, s);
                }
                StmtKind::Remove(e) => match &e.kind {
                    Kind::Query(q) if q.pick == Pick::Many => {
                        if q.filter.is_none() || q.per_page.is_some() || q.ordered {
                            return err(st.pos, format!("say which {} to remove with a `where`, and nothing else", q.data));
                        }
                        self.prog.get(e.pos, &q.data)?;
                        let f = self.filter(q, s)?;
                        let (bound, d) = (f.bound(), &q.data);
                        let sql = if f.follows {
                            format!("DELETE FROM \"{d}\" WHERE id IN (SELECT \"{d}\".id FROM \"{d}\"{}{})", f.joined(), f.cond)
                        } else {
                            format!("DELETE FROM \"{d}\"{}", f.cond)
                        };
                        self.removed(&q.data);
                        writeln!(out, "    sqlx::query({sql:?}){bound}.execute(&mut *c).await?;").ok();
                    }
                    _ => {
                        let v = sure(self.expr(e, s)?);
                        let Ty::Ent(d) = &v.ty else {
                            return err(e.pos, format!("only records can be removed, and this is {}", v.ty));
                        };
                        self.removed(d);
                        let sql = format!("DELETE FROM \"{d}\" WHERE id = $1");
                        writeln!(out, "    sqlx::query({sql:?}).bind({}.id).execute(&mut *c).await?;", place(&v.code)).ok();
                    }
                },
                StmtKind::Later(svc, act, args, then) => self.later(st.pos, svc, act, (args, then.as_ref()), s, out)?,
                StmtKind::For(n, e, body) => {
                    not_me(st.pos, n)?;
                    if s.contains_key(n) {
                        return err(st.pos, format!("{n} already has a value; pick another name"));
                    }
                    let v = self.named(n, e, s)?;
                    let Ty::List(d, _) = v.ty else {
                        return err(e.pos, format!("for goes over a list, and this is {}", v.ty));
                    };
                    writeln!(out, "    for mut v_{n} in {} {{", v.code).ok();
                    let mut inner = s.clone();
                    inner.insert(n.clone(), Ty::Ent(d));
                    // The second time around, what the first one did is done.
                    let mut names = BTreeSet::new();
                    altered(body, &mut names);
                    names.iter().for_each(|n| self.forget(n));
                    let before = self.known.clone();
                    self.block(body, &mut inner, out, false)?;
                    self.known = before;
                    out.push_str("    }\n");
                }
                StmtKind::If(e, yes, no) => {
                    let cond = self.bool(e, s)?;
                    writeln!(out, "    if {cond} {{").ok();
                    let before = self.known.clone();
                    self.given(e, true, s);
                    self.block(yes, &mut s.clone(), out, false)?;
                    let after = std::mem::replace(&mut self.known, before.clone());
                    out.push_str("    } else {\n");
                    self.given(e, false, s);
                    self.block(no, &mut s.clone(), out, false)?;
                    self.known.retain(|k| before.contains(k) && after.contains(k));
                    out.push_str("    }\n");
                }
                StmtKind::Logout => {
                    if matches!(self.route.who, Who::Public) || self.detached {
                        return err(st.pos, "only a route with `by` can log out");
                    }
                    self.write("sessions", "*");
                    out.push_str("    logout(&mut *c, &headers).await?;\n");
                }
                StmtKind::Expr(e) => {
                    let v = self.expr(e, s)?;
                    if tail && i + 1 == body.len() {
                        self.whole_me(e, &v);
                        let v = sure(v);
                        // What a field points to is answered whole.
                        if let (Ty::Ref(d), Ret::One(_)) = (&v.ty, &self.route.ret) {
                            self.read(d, "*");
                            self.guards.insert(d.clone());
                            return Ok(Some(Val { known: false, code: load(d, &v.code, false), ty: Ty::Ent(d.clone()) }));
                        }
                        return Ok(Some(v));
                    }
                    if !matches!(e.kind, Kind::Add(..) | Kind::Change(..)) {
                        return err(st.pos, "this value is computed and then ignored");
                    }
                    writeln!(out, "    let _ = {};", v.code).ok();
                }
            }
        }
        Ok(None)
    }

    fn later(&mut self, pos: Pos, svc: &str, act: &str, (args, then): (&[Arg], Option<&Then>), s: &Scope, out: &mut String) -> Res<()> {
        let prog = self.prog;
        let action = prog.service(pos, svc, act)?;
        let mut body = String::new();
        for p in &action.params {
            let Some(a) = args.iter().find(|a| a.name == p.name) else {
                return err(pos, format!("{svc}.{act} also needs {}", p.name));
            };
            let t = base_ty(&prog.resolve(p.pos, &p.base)?);
            let want = if p.opt { Ty::Opt(Box::new(t)) } else { t };
            let v = self.expr(&a.value, s)?;
            let code = coerce(v, &want, a.pos)?;
            writeln!(body, "        p.insert({:?}.into(), json!({code}));", p.name).ok();
        }
        if let Some(a) = args.iter().find(|a| !action.params.iter().any(|p| p.name == a.name)) {
            return err(a.pos, format!("{svc}.{act} does not take {}", a.name));
        }
        self.foot.calls.insert(format!("{svc}.{act}"));
        let then = match then {
            Some(t) => self.then(pos, action, svc, t, s)?,
            None => "None".into(),
        };
        writeln!(out, "    {{\n        let mut p = serde_json::Map::new();\n{body}        let then: Then = {then};\n        later(&mut *c, {svc:?}, {act:?}, p.into(), then).await?;\n    }}").ok();
        Ok(())
    }

    /// Compiles what follows an answer into a function of its own. It may run
    /// days later, so plain values are saved and records are read again.
    fn then(&mut self, pos: Pos, action: &Action, svc: &str, t: &Then, s: &Scope) -> Res<String> {
        let Some(reply) = &action.reply else {
            return err(pos, format!("{svc}.{} declares no answer; add `-> (...)` to the service", action.name));
        };
        not_me(pos, &t.name)?;
        if s.contains_key(&t.name) {
            return err(pos, format!("{} already has a value; pick another name", t.name));
        }
        let mut names = BTreeSet::new();
        for block in [&t.yes, &t.no] {
            walk(block, &mut |e| {
                if let Kind::Var(n) | Kind::Change(n, _) = &e.kind {
                    names.insert(n.clone());
                }
                // `change post` alone uses the parameters named like its fields.
                if let Kind::Change(n, None) = &e.kind {
                    let of = s.get(n).and_then(record);
                    let fields = self.prog.data.iter().filter(|d| of.is_none_or(|x| *x == d.name)).flat_map(|d| &d.fields);
                    names.extend(fields.map(|f| &f.name).filter(|f| self.route.params.iter().any(|p| p.name == **f)).filter(|f| of.is_some() || s.get(*f).is_none_or(|t| secret(t).is_none())).cloned());
                }
            });
        }
        let (mut save, mut open, mut scope) = (String::new(), String::new(), Scope::new());
        let outer = std::mem::take(&mut self.foot);
        for n in &names {
            let Some(ty) = s.get(n) else { continue };
            match ty {
                Ty::Ent(d) => {
                    let lock = self.locked.contains(n);
                    self.read(d, "*");
                    if !lock {
                        self.guards.insert(d.clone());
                    }
                    write!(save, "{n:?}: v_{n}.id, ").ok();
                    writeln!(open, "    let mut v_{n} = load::<{d}>(&mut *c, captured(state, {n:?})?, {lock}).await?;").ok();
                }
                Ty::Opt(t) if matches!(**t, Ty::Ent(_)) => {
                    let lock = self.locked.contains(n);
                    self.read(&t.to_string(), "*");
                    if !lock {
                        self.guards.insert(t.to_string());
                    }
                    write!(save, "{n:?}: v_{n}.as_ref().map(|x| x.id), ").ok();
                    writeln!(open, "    let mut v_{n} = load_some::<{t}>(&mut *c, captured(state, {n:?})?, {lock}).await?;").ok();
                }
                _ if secret(ty).is_some() || saved(ty) || matches!(ty, Ty::Token | Ty::List(..) | Ty::Reply(..)) => {
                    return err(pos, format!("{n} is {ty} and cannot be kept until the answer arrives"));
                }
                _ => {
                    write!(save, "{n:?}: v_{n}.clone(), ").ok();
                    writeln!(open, "    let mut v_{n}: {} = captured(state, {n:?})?;", rust_ty(ty)).ok();
                }
            }
            scope.insert(n.clone(), ty.clone());
        }
        let id = self.thens.len();
        self.thens.push(Default::default());

        let (mut read, mut unpack) = (String::new(), String::new());
        for f in reply {
            let base = self.prog.resolve(f.pos, &f.base)?;
            // Not `v_`: that is for the names the program gives.
            writeln!(read, "        let a_{} = {};", f.name, read_input(&base, &f.name, !f.opt)).ok();
            if !f.opt {
                writeln!(unpack, "        let a_{0} = given(a_{0})?;", f.name).ok();
            }
        }
        if !reply.is_empty() {
            read = format!("        let mut input = Input::reply(reply)?;\n{read}        input.finish()?;\n");
        }
        let was = std::mem::replace(&mut self.detached, true);
        // By then, what is known now may not be so.
        let known = std::mem::take(&mut self.known);
        let moment = std::mem::take(&mut self.moment);
        let (mut yes, mut no) = (String::new(), String::new());
        let mut with_reply = scope.clone();
        with_reply.insert(t.name.clone(), Ty::Reply(svc.into(), action.name.clone()));
        self.block(&t.yes, &mut with_reply, &mut yes, false)?;
        self.known.clear();
        self.block(&t.no, &mut scope, &mut no, false)?;
        self.known = known;
        self.detached = was;
        if std::mem::replace(&mut self.moment, moment) {
            open.insert_str(0, MOMENT);
        }

        let mut foot = std::mem::replace(&mut self.foot, outer);
        foot.route = format!("{} > {svc}.{} answers", self.route_name(), action.name);
        foot.who = "once, when it does".into();
        let code = format!(
            "(c: &mut PgConnection, state: &Value, reply: Option<&Value>) -> Result<()> {{\n{open}    if let Some(reply) = reply {{\n{read}{unpack}{yes}    }} else {{\n{no}    }}\n    Ok(())\n}}\n\n"
        );
        // Named by what it does: an answer that arrives after the program
        // changed can never run something else.
        let key = format!("{svc}.{} {:016x}", action.name, digest(&code));
        self.thens[id] = (key.clone(), format!("/// {key}\nasync fn r{}_then{id}{code}", self.n), foot);
        Ok(format!("Some(({key:?}, json!({{{save}}})))"))
    }

    fn route_name(&self) -> String {
        format!("{} {}", self.route.method.to_uppercase(), self.route.path)
    }
}

/// FNV-1a: the same text gives the same number with any version of Rust.
fn digest(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3))
}

/// An expression and those inside it.
fn deep<'a>(e: &'a Expr, f: &mut dyn FnMut(&'a Expr)) {
    f(e);
    match &e.kind {
        Kind::Field(a, _) | Kind::Not(a) => deep(a, f),
        Kind::Bin(_, a, b) => {
            deep(a, f);
            deep(b, f);
        }
        Kind::Add(_, args) | Kind::Login(_, args) | Kind::Change(_, Some(args)) => args.iter().for_each(|a| deep(&a.value, f)),
        Kind::Query(q) => q.filter.iter().for_each(|e| deep(e, f)),
        _ => {}
    }
}

/// Every expression of a block, to find where a parameter is used.
fn walk<'a>(body: &'a [Stmt], f: &mut dyn FnMut(&'a Expr)) {
    for s in body {
        match &s.kind {
            StmtKind::Let(_, e) | StmtKind::Need(e, _) | StmtKind::Remove(e) | StmtKind::Expr(e) => deep(e, f),
            StmtKind::Later(_, _, args, then) => {
                args.iter().for_each(|a| deep(&a.value, f));
                if let Some(t) = then {
                    walk(&t.yes, f);
                    walk(&t.no, f);
                }
            }
            StmtKind::For(_, e, b) => {
                deep(e, f);
                walk(b, f);
            }
            StmtKind::If(e, a, b) => {
                deep(e, f);
                walk(a, f);
                walk(b, f);
            }
            StmtKind::Logout => {}
        }
    }
}

/// The names of the records a block removes.
fn removes(body: &[Stmt], out: &mut BTreeSet<String>) {
    for s in body {
        match &s.kind {
            StmtKind::Remove(Expr { kind: Kind::Var(v), .. }) => drop(out.insert(v.clone())),
            StmtKind::For(_, _, b) => removes(b, out),
            StmtKind::If(_, a, b) | StmtKind::Later(_, _, _, Some(Then { yes: a, no: b, .. })) => {
                removes(a, out);
                removes(b, out);
            }
            _ => {}
        }
    }
}

fn read_input(base: &Base, name: &str, required: bool) -> String {
    match base {
        Base::Text(a, b) | Base::Secret(a, b) => format!("input.text({name:?}, {required}, {a}, {b})"),
        Base::Int(a, b) => format!("input.int({name:?}, {required}, {a}, {b})"),
        Base::Ref(_) => format!("input.int({name:?}, {required}, 1, i64::MAX)"),
        Base::Bool => format!("input.bool({name:?}, {required})"),
        Base::Choice(o) => format!("input.choice({name:?}, {required}, &{o:?})"),
        _ => format!("input.time({name:?}, {required})"),
    }
}

struct Handler {
    code: String,
    pattern: String,
    foot: Footprint,
    guards: BTreeSet<String>,
    thens: Vec<(String, String, Footprint)>,
}

const MOMENT: &str = "    let moment = this_moment();\n";
const LAST_PAGE: i64 = 1_000_000;

/// Stands where the isolation goes until every route is known.
const ISOLATION: &str = "/*isolation*/";

fn route(prog: &Program, r: &Route, n: usize) -> Res<Handler> {
    let mut locked = BTreeSet::new();
    removes(&r.body, &mut locked);
    let mut cx = Ctx::new(prog, r, n);
    let mut scope = Scope::new();

    // Path: each {name} is a record, called like its data.
    let (mut pattern, mut in_path) = (String::new(), vec![]);
    for part in r.path.split('/').skip(1) {
        if let Some(v) = part.strip_prefix('{').and_then(|p| p.strip_suffix('}')) {
            let Some(d) = prog.data.iter().find(|d| d.name.eq_ignore_ascii_case(v)) else {
                return err(r.pos, format!("{{{v}}} in the path must be named like some data"));
            };
            if v.starts_with(|c: char| c.is_ascii_uppercase()) || in_path.iter().any(|(x, _)| *x == v) {
                return err(r.pos, format!("{{{v}}} must be lowercase and appear once"));
            }
            if v == "me" {
                return err(r.pos, "{me} cannot be in a path: `me` is always who is asking");
            }
            write!(pattern, "/{{p{}}}", in_path.len()).ok();
            in_path.push((v, d.name.clone()));
        } else if part.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c)) {
            write!(pattern, "/{part}").ok();
        } else {
            return err(r.pos, format!("`{part}` is not valid in a path"));
        }
    }

    // Where to look up the type of a parameter that does not say it.
    let mut hints: Vec<String> = vec![];
    if let Ret::One(d) | Ret::Many(d) = &r.ret {
        hints.push(d.clone());
    }
    walk(&r.body, &mut |e| match &e.kind {
        Kind::Add(d, _) | Kind::Login(d, _) => hints.push(d.clone()),
        Kind::Change(v, _) => {
            locked.insert(v.clone());
            hints.extend(in_path.iter().filter(|(x, _)| x == v).map(|(_, d)| d.clone()));
        }
        _ => {}
    });
    cx.locked = locked;

    let (mut input, mut unpack) = (String::new(), String::new());
    for p in &r.params {
        if p.name == "me" || scope.contains_key(&p.name) || in_path.iter().any(|(v, _)| *v == p.name) {
            return err(p.pos, format!("{} is already taken here", p.name));
        }
        let paging = p.name == "page" && p.base.is_none();
        let base = match &p.base {
            Some(b) => prog.resolve(p.pos, b)?,
            None if paging && p.default.is_some() => return err(p.pos, "`page` already starts at 1; to change that, write its type too"),
            None if paging => Base::Int(1, LAST_PAGE),
            None => {
                let found = hints.iter().find_map(|d| prog.data.iter().find(|x| x.name == *d)?.fields.iter().find(|f| f.name == p.name));
                match found {
                    Some(f) => prog.resolve(f.pos, &f.base)?,
                    None => return err(p.pos, format!("what type is {0}? Write it, as in {0}: Text", p.name)),
                }
            }
        };
        let required = !p.opt && p.default.is_none() && !paging;
        let read = read_input(&base, &p.name, required);
        writeln!(input, "    let mut v_{} = {read};", p.name).ok();
        let mut ty = base_ty(&base);
        let v = &p.name;
        if paging {
            writeln!(unpack, "    let v_page = v_page.unwrap_or(1);").ok();
        } else if let Some(d) = &p.default {
            writeln!(unpack, "    let v_{v} = v_{v}.unwrap_or_else(|| {});", cx.default(d, &base)?).ok();
        } else if p.opt {
            if let Ty::Ref(d) = &ty {
                cx.read(d, "*");
                let lock = cx.locked.contains(v);
                if !lock {
                    cx.guards.insert(d.clone());
                }
                writeln!(unpack, "    let mut v_{v} = load_some::<{d}>(&mut *c, v_{v}, {lock}).await?;").ok();
                ty = Ty::Ent(d.clone());
            }
            ty = Ty::Opt(Box::new(ty));
        } else if let Ty::Ref(d) = ty {
            cx.read(&d, "*");
            let lock = cx.locked.contains(v);
            if !lock {
                cx.guards.insert(d.clone());
            }
            writeln!(unpack, "    let mut v_{v} = load::<{d}>(&mut *c, given(v_{v})?, {lock}).await?;").ok();
            ty = Ty::Ent(d);
        } else {
            writeln!(unpack, "    let v_{v} = given(v_{v})?;").ok();
        }
        scope.insert(p.name.clone(), ty);
    }

    // Who: identity first, then records, then ownership. Input is judged last,
    // so a stranger learns nothing about what a route accepts.
    let (mut auth, mut owner) = (String::new(), String::new());
    let mut loads = String::new();
    let mut known = Scope::new();
    for (i, (v, d)) in in_path.iter().enumerate() {
        cx.read(d, "*");
        let lock = cx.locked.contains(*v);
        if !lock {
            cx.guards.insert(d.clone());
        }
        writeln!(loads, "    let mut v_{v} = load::<{d}>(&mut *c, path_id(&path, \"p{i}\", {d:?})?, {lock}).await?;").ok();
        known.insert(v.to_string(), Ty::Ent(d.clone()));
    }
    match &r.who {
        Who::Public => cx.foot.who = "public".into(),
        Who::By(e) => {
            let (kind, text) = match &e.kind {
                Kind::Var(d) if d.starts_with(|c: char| c.is_ascii_uppercase()) => (d.clone(), d.clone()),
                _ => {
                    let mut root = e;
                    while let Kind::Field(inner, _) = &root.kind {
                        root = inner;
                    }
                    if let Kind::Var(n) = &root.kind
                        && r.params.iter().any(|p| p.name == *n)
                    {
                        return err(e.pos, format!("`by` is settled before the input is read, so it cannot use {n}; put it in the path"));
                    }
                    let v = cx.expr(e, &known)?;
                    let d = match &v.ty {
                        Ty::Ref(d) | Ty::Ent(d) => d.clone(),
                        t => return err(e.pos, format!("`by` needs someone, and this is {t}")),
                    };
                    let id = coerce(v, &Ty::Ref(d.clone()), e.pos)?;
                    writeln!(owner, "    if v_me.id != {id} {{ return Err(Error::forbidden(\"this is not yours\")); }}").ok();
                    (d, path_text(e))
                }
            };
            prog.get(e.pos, &kind)?;
            cx.foot.who = format!("by {text}");
            cx.read(&kind, "id");
            cx.read("sessions", "*");
            writeln!(auth, "    let mut v_me = authenticate::<{kind}>(&mut *c, &headers, {}).await?;", cx.locked.contains("me")).ok();
            scope.insert("me".into(), Ty::Ent(kind));
        }
    }
    scope.extend(known);

    let mut body = String::new();
    let tail = cx.block(&r.body, &mut scope, &mut body, r.ret != Ret::Nothing)?;
    let end = r.body.last().map_or(r.pos, |s| s.pos);
    let answer = match (&r.ret, tail) {
        (Ret::Nothing, _) => "no_content()".to_string(),
        (_, None) => return err(end, "the last line must be the value this route answers"),
        (ret, Some(v)) => {
            let made = matches!(r.body.last(), Some(Stmt { kind: StmtKind::Expr(e), .. }) if {
                let mut add = matches!(e.kind, Kind::Add(..));
                if let Kind::Var(x) = &e.kind {
                    add = r.body.iter().any(|s| matches!(&s.kind, StmtKind::Let(n, Expr { kind: Kind::Add(..), .. }) if n == x));
                }
                add
            });
            let status = if made && r.method == "post" { 201 } else { 200 };
            let code = match (ret, &v.ty) {
                (Ret::Many(a), Ty::List(b, true)) if a == b => "list(&out)",
                (Ret::Many(a), Ty::List(b, false)) if a == b => return err(end, "this list has no limit; end it with, for example, `, 20 per page`"),
                (Ret::One(a), Ty::Ent(b)) if a == b => "out.json()",
                (Ret::One(a), Ty::Token) if a == "Token" => "json!({\"token\": out})",
                (Ret::One(a), t @ (Ty::Int | Ty::Text | Ty::Lit(_) | Ty::Bool | Ty::Time)) if *a == t.to_string() => "json!({\"value\": out})",
                (ret, t) => {
                    let want = match ret {
                        Ret::Many(d) => format!("[{d}]"),
                        Ret::One(d) => d.clone(),
                        Ret::Nothing => String::new(),
                    };
                    return err(end, format!("this route promises {want}, and this is {t}"));
                }
            };
            writeln!(body, "    let out = {};\n    let mut out = {code};", v.code).ok();
            for (pos, f) in &r.with {
                let (Ret::One(d) | Ret::Many(d)) = ret else { continue };
                let field = prog.field(*pos, d, f)?;
                let Base::Ref(to) = &prog.resolve(field.pos, &field.base)? else {
                    return err(*pos, format!("`with` is for fields that point to other data, and {d}.{f} does not"));
                };
                if field.private {
                    return err(*pos, format!("{d}.{f} is private"));
                }
                cx.read(to, "*");
                writeln!(body, "    embed::<{to}>(&mut *c, &mut out, {f:?}).await?;").ok();
            }
            format!("respond({status}, out)")
        }
    };
    let mutates = !cx.foot.writes.is_empty() || !cx.foot.calls.is_empty();
    if r.method == "get" && mutates {
        return err(r.pos, format!("a get must not change anything, and this one touches {}", if cx.foot.writes.is_empty() { list_names(cx.foot.calls.iter()) } else { show(&cx.foot.writes) }));
    }

    let query = matches!(r.method.as_str(), "get" | "delete");
    let (extract, arg, kind, source) = if query {
        ("Query(sent): Query<HashMap<String, String>>", "sent", "&HashMap<String, String>", "Input::query(sent.clone())")
    } else {
        ("sent: Bytes", "sent", "&[u8]", "Input::body(sent)?")
    };
    let title = &cx.foot.route;
    let moment = if cx.moment { MOMENT } else { "" };
    let run = format!("r{n}_run(&mut tx, &path, &headers, &{arg}).await");
    let shell = if mutates {
        format!("    let mut tries = 0;\n    loop {{\n        let mut tx = begin(&pool, {ISOLATION}).await?;\n        let r = {run};\n        if let Some(r) = finish(tx, r, &mut tries).await {{\n            return r;\n        }}\n    }}\n")
    } else {
        // Several queries must see the same moment: what was allowed is what is answered.
        // Knowing who asks already takes two.
        let queries: usize = [&auth, &loads, &owner, &unpack, &body].iter().map(|s| s.matches("&mut *c").count()).sum();
        let open = if queries > 1 || !matches!(r.who, Who::Public) { "snapshot(&pool)" } else { "pool.acquire()" };
        format!("    let mut tx = {open}.await?;\n    {run}\n")
    };
    let code = format!(
        "/// {title}\nasync fn r{n}(State(pool): State<PgPool>, Path(path): Path<HashMap<String, String>>, headers: HeaderMap, {extract}) -> Result<Response> {{\n{shell}}}\n\nasync fn r{n}_run(c: &mut PgConnection, path: &HashMap<String, String>, headers: &HeaderMap, sent: {kind}) -> Result<Response> {{\n{moment}{auth}{loads}{owner}    let mut input = {source};\n{input}    input.finish()?;\n{unpack}{body}    Ok({answer})\n}}\n\n"
    );
    Ok(Handler { code, pattern, foot: cx.foot, guards: if mutates { cx.guards } else { BTreeSet::new() }, thens: cx.thens })
}

fn path_text(e: &Expr) -> String {
    match &e.kind {
        Kind::Var(n) => n.clone(),
        Kind::Field(a, f) => format!("{}.{f}", path_text(a)),
        _ => "…".into(),
    }
}

fn check_data(prog: &Program) -> Res<()> {
    check_was(prog.data.iter().map(|d| (d.pos, &d.name, &d.was)))?;
    let mut names = BTreeMap::new();
    for d in &prog.data {
        if ["Text", "Int", "Bool", "Time", "Secret", "Token", "Choice", "Error", "Input", "Entity", "Then", "Resume", "Resumed", "Later", "Valid", "Option", "Some", "None", "Ok", "Err", "Result", "String", "Vec", "Box", "Value", "Row", "Router", "Path", "Query", "State", "HashMap", "HeaderMap", "Bytes", "Response", "PgPool", "PgRow", "PgConnection"].contains(&d.name.as_str()) {
            return err(d.pos, format!("the name {} is already taken", d.name));
        }
        if let Some(other) = names.insert(d.name.to_lowercase(), d.pos) {
            return clash(d.pos, other, format!("the name {} is already taken", d.name));
        }
        // Postgres names after a table what it makes for it.
        let end = d.name.trim_end_matches(|c: char| c.is_ascii_digit());
        if ["_pkey", "_seq", "_idx"].iter().any(|s| end.ends_with(s)) {
            return err(d.pos, "a data name cannot end in _pkey, _seq or _idx: the database uses those");
        }
        if d.name.len() > 40 {
            return err(d.pos, "this name is too long");
        }
        check_was(d.fields.iter().map(|f| (f.pos, &f.name, &f.was)))?;
        let mut fields = BTreeSet::from(["id", "created"]);
        for f in &d.fields {
            not_me(f.pos, &f.name)?;
            if !fields.insert(&f.name) {
                return err(f.pos, format!("{} already has {}", d.name, f.name));
            }
            if f.name.len() > 40 {
                return err(f.pos, "this name is too long");
            }
            if ["tableoid", "xmin", "xmax", "cmin", "cmax", "ctid"].contains(&f.name.as_str()) {
                return err(f.pos, format!("a field cannot be called {}: the database uses that name", f.name));
            }
            let base = prog.resolve(f.pos, &f.base)?;
            if let Some(def) = &f.default {
                literal(def, &base)?;
            }
            if let Some(e) = &f.from {
                if f.was.is_some() {
                    return err(e.pos, format!("{} either was another field or is calculated from others", f.name));
                }
                fill(prog, d, f)?;
            }
            if f.cascade && !matches!(base, Base::Ref(_)) {
                return err(f.pos, "cascade is for fields that point to other data");
            }
            if f.unique && matches!(base, Base::Secret(..)) {
                return err(f.pos, "a Secret cannot be unique: that would reveal who shares it");
            }
        }
        // Postgres keeps 63 letters of a name.
        let short = |cols: &str| format!("unique:{}:{cols}", d.name).chars().take(63).collect::<String>();
        let mut together: BTreeSet<String> = d.fields.iter().filter(|f| f.unique).map(|f| short(&f.name)).collect();
        for (pos, u) in &d.uniques {
            if u.is_empty() {
                return err(*pos, "unique needs the fields that cannot repeat together");
            }
            if let Some(f) = u.iter().enumerate().find_map(|(i, f)| u[..i].contains(f).then_some(f)) {
                return err(*pos, format!("{f} is given twice"));
            }
            if !together.insert(short(&u.join(","))) {
                return err(*pos, format!("{} is already unique in {}, or its name is too long to tell from another", u.join(", "), d.name));
            }
            for f in u {
                prog.field(*pos, &d.name, f)?;
            }
        }
    }
    let mut seen = BTreeMap::new();
    for s in &prog.services {
        if let Some(other) = seen.insert(&s.name, s.pos) {
            return clash(s.pos, other, format!("the service {} is declared twice", s.name));
        }
        for a in &s.actions {
            if s.actions.iter().filter(|b| b.name == a.name).count() > 1 {
                return err(a.pos, format!("{}.{} is declared twice", s.name, a.name));
            }
            for p in a.params.iter().chain(a.reply.iter().flatten()) {
                if p.was.is_some() {
                    return err(p.pos, "only data remembers what it was called");
                }
                if p.from.is_some() {
                    return err(p.pos, "only the fields of a data are calculated with `from`");
                }
                if matches!(prog.resolve(p.pos, &p.base)?, Base::Secret(..)) {
                    return err(p.pos, "a Secret cannot travel to or from a service");
                }
            }
        }
    }
    Ok(())
}

/// The tables, as the runtime wants them. It knows how to make them and how to change them.
/// How a migration calculates a new field for the records there are.
fn fill(prog: &Program, d: &Data, f: &Field) -> Res<String> {
    let Some(e) = &f.from else { return Ok("None".into()) };
    let base = prog.resolve(f.pos, &f.base)?;
    if matches!(base, Base::Secret(..)) {
        return err(e.pos, "a Secret cannot be calculated");
    }
    let nowhere = Route { pos: e.pos, method: "get".into(), path: String::new(), params: vec![], who: Who::Public, ret: Ret::Nothing, with: vec![], body: vec![] };
    let mut cx = Ctx { fills: true, ..Ctx::new(prog, &nowhere, 0) };
    let (none, mut q) = (Scope::default(), Filter { follows: true, ..Default::default() });
    let v = if let Kind::Not(_) | Kind::Bin("&&" | "||" | "==" | "!=" | "<" | "<=" | ">" | ">=" | "has", ..) = &e.kind {
        // Not knowing is a no, as in a `where`.
        let (code, ty) = cx.sql(e, &d.name, &none, &mut q)?;
        Column { code: format!("COALESCE({code}, false)"), ty, of: BTreeSet::new(), epoch: false }
    } else {
        cx.operand(e, &d.name, &none, &mut q)?
    };
    let want = base_ty(&base);
    // Whether it is an option is something each record says.
    if !matches!((plain(&v.ty), &want), (Ty::Text | Ty::Choice(_), Ty::Choice(_))) {
        coerce(Val { known: false, code: String::new(), ty: plain(&v.ty).clone() }, &want, e.pos)?;
    }
    if cx.foot.reads.get(&d.name).is_some_and(|r| r.contains(&f.name)) {
        return err(e.pos, format!("{} cannot be calculated from itself", f.name));
    }
    let joins: Vec<String> = q.joins.iter().enumerate().map(|(n, j)| format!("({}, {:?}.into(), {:?}.into())", j.maybe, j.to, format!("j{}.id = {}", n + 1, j.on))).collect();
    let uses: Vec<String> = cx.foot.reads.iter().flat_map(|(d, fs)| fs.iter().map(move |f| format!("({d:?}.into(), {f:?}.into())"))).collect();
    Ok(format!("Some(schema::Fill {{ value: {:?}.into(), epoch: {}, joins: vec![{}], uses: vec![{}] }})", v.code, v.epoch, joins.join(", "), uses.join(", ")))
}

fn schema(prog: &Program) -> Res<String> {
    let old = |w: &Option<String>| w.as_ref().map_or("None".to_string(), |w| format!("Some({w:?}.into())"));
    let list = |names: &[String]| format!("vec![{}]", names.iter().map(|n| format!("{n:?}.into()")).collect::<Vec<_>>().join(", "));
    let mut out = String::from("fn tables() -> Vec<schema::Table> {\n    use schema::{Column, Kind, Table};\n    vec![\n");
    for d in &prog.data {
        writeln!(out, "        Table {{ name: {:?}.into(), was: {}, uniques: vec![{}], fields: vec![", d.name, old(&d.was), d.uniques.iter().map(|(_, u)| list(u)).collect::<Vec<_>>().join(", ")).ok();
        for f in &d.fields {
            let base = prog.resolve(f.pos, &f.base)?;
            let kind = match &base {
                Base::Text(a, b) => format!("Text({a}, {b})"),
                Base::Int(a, b) => format!("Int({a}, {b})"),
                Base::Secret(a, b) => format!("Secret({a}, {b})"),
                Base::Bool => "Bool".into(),
                Base::Choice(o) => format!("Choice({})", list(o)),
                Base::Ref(to) => format!("Ref({to:?}.into())"),
                _ => "Time".into(),
            };
            let default = f.default.as_ref().map(|e| literal(e, &base)).transpose()?.map(|(_, sql)| sql);
            writeln!(
                out,
                "            Column {{ name: {:?}.into(), was: {}, kind: Kind::{kind}, opt: {}, default: {}, unique: {}, cascade: {}, fill: {} }},",
                f.name, old(&f.was), f.opt, old(&default), f.unique, f.cascade, fill(prog, d, f)?
            )
            .ok();
        }
        out.push_str("        ] },\n");
    }
    out.push_str("    ]\n}\n\n");
    Ok(out)
}

/// `was` names what a database may still have, so nothing declared can be called like that.
fn check_was<'a>(items: impl Iterator<Item = (Pos, &'a String, &'a Option<String>)> + Clone) -> Res<()> {
    let mut seen = BTreeMap::new();
    for (pos, _, was) in items.clone() {
        let Some(w) = was else { continue };
        let still = format!("{w} is still declared, so nothing else was {w}");
        if w == "id" || w == "created" {
            return err(pos, still);
        }
        if let Some((other, ..)) = items.clone().find(|(_, name, _)| *name == w) {
            return clash(pos, other, still);
        }
        if let Some(other) = seen.insert(w, pos) {
            return clash(pos, other, format!("two things say they were {w}"));
        }
    }
    Ok(())
}

fn entity(prog: &Program, d: &Data) -> Res<String> {
    let n = &d.name;
    let (mut fields, mut read, mut json) = (String::new(), String::new(), String::new());
    for f in &d.fields {
        let ty = prog.field_ty(f.pos, n, &f.name)?;
        writeln!(fields, "    f_{}: {},", f.name, rust_ty(&ty)).ok();
        writeln!(read, "            f_{0}: row.try_get({0:?})?,", f.name).ok();
        let secret = matches!(prog.resolve(f.pos, &f.base)?, Base::Secret(..));
        if !f.private && !secret {
            write!(json, ", {0:?}: self.f_{0}", f.name).ok();
        }
    }
    Ok(format!(
        "#[derive(Clone)]\nstruct {n} {{\n    id: i64,\n    created: chrono::DateTime<chrono::Utc>,\n{fields}}}\n\nimpl Entity for {n} {{\n    const NAME: &'static str = {n:?};\n    const COLUMNS: &'static str = {:?};\n    fn from_row(row: &PgRow) -> std::result::Result<Self, sqlx::Error> {{\n        Ok({n} {{\n            id: row.try_get(\"id\")?,\n            created: row.try_get(\"created\")?,\n{read}        }})\n    }}\n    fn json(&self) -> Value {{\n        json!({{\"id\": self.id, \"created\": self.created{json}}})\n    }}\n}}\n\n",
        columns(d)
    ))
}

const HEADER: &str = "// Generated by Imprint. Edit the .imp file, not this one.
#![allow(unused, clippy::all)]
use imprint_rt::axum::{Router, body::Bytes, extract::{Path, Query, State}, http::HeaderMap, response::Response, routing};
use imprint_rt::serde_json::{Value, json};
use imprint_rt::sqlx::{Row, postgres::{PgConnection, PgPool, PgRow}};
use imprint_rt::*;
use std::collections::HashMap;

";

pub fn compile(prog: &Program) -> Res<Output> {
    check_data(prog)?;
    let mut rust = HEADER.to_string();
    rust.push_str(&schema(prog)?);
    for d in &prog.data {
        rust.push_str(&entity(prog, d)?);
    }
    let (mut table, mut resume, mut footprints) = (String::new(), String::new(), vec![]);
    let mut keys = BTreeSet::new();
    let mut taken = BTreeMap::new();
    let mut handlers = vec![];
    for (n, r) in prog.routes.iter().enumerate() {
        let h = route(prog, r, n)?;
        if let Some(other) = taken.insert((r.method.clone(), h.pattern.clone()), r.pos) {
            return clash(r.pos, other, format!("{} is declared twice", h.foot.route));
        }
        handlers.push(h);
    }
    // Postgres only protects a decision if both sides ask for it: whoever
    // decides on some data, and whoever changes that data.
    let guarded: BTreeSet<String> = handlers.iter().flat_map(|h| h.guards.iter().cloned()).collect();
    for (n, (h, r)) in handlers.into_iter().zip(&prog.routes).enumerate() {
        let mut foot = h.foot;
        let serial = !h.guards.is_empty() || foot.writes.keys().any(|d| guarded.contains(d));
        rust.push_str(&h.code.replace(ISOLATION, &serial.to_string()));
        writeln!(table, "        .route({:?}, routing::{}(r{n}))", h.pattern, r.method).ok();
        foot.serial = serial && !(foot.writes.is_empty() && foot.calls.is_empty());
        footprints.push(foot);
        for (i, (key, code, mut foot)) in h.thens.into_iter().enumerate() {
            rust.push_str(&code);
            // Two that do the same share their name, and either will do.
            if keys.insert(key.clone()) {
                writeln!(resume, "            {key:?} => r{n}_then{i}(c, state, reply).await,").ok();
            }
            foot.serial = true;
            footprints.push(foot);
        }
    }
    writeln!(
        rust,
        "fn resume<'a>(c: &'a mut PgConnection, key: &'a str, state: &'a Value, reply: Option<&'a Value>) -> Resumed<'a> {{\n    Box::pin(async move {{\n        match key {{\n{resume}            _ => Err(Error::internal(format!(\"this program no longer has {{key}}\"))),\n        }}\n    }})\n}}\n"
    )
    .ok();
    let mut valid = String::new();
    for (s, a) in prog.services.iter().flat_map(|s| s.actions.iter().map(move |a| (s, a))) {
        let Some(reply) = a.reply.as_ref().filter(|r| !r.is_empty()) else { continue };
        writeln!(valid, "        ({:?}, {:?}) => {{\n            let mut input = Input::reply(reply)?;", s.name, a.name).ok();
        for f in reply {
            writeln!(valid, "            {};", read_input(&prog.resolve(f.pos, &f.base)?, &f.name, !f.opt)).ok();
        }
        valid.push_str("            input.finish()\n        }\n");
    }
    writeln!(rust, "fn valid(service: &str, action: &str, reply: &Value) -> Result<()> {{\n    match (service, action) {{\n{valid}        _ => Ok(()),\n    }}\n}}\n").ok();
    // Which reads can show something different after each write.
    let gets: Vec<Footprint> = footprints.iter().filter(|f| f.writes.is_empty() && f.calls.is_empty()).cloned().collect();
    for f in &mut footprints {
        // Every login touches the sessions every `by` reads: saying so each time would tell nothing.
        let mut writes = f.writes.clone();
        writes.remove("sessions");
        f.affects = gets.iter().filter(|g| overlap(&writes, &g.reads)).map(|g| g.route.clone()).collect();
        // Moving a route to another place changes nothing.
        f.affects.sort();
    }
    // Whoever runs the server asks here whether it works, unless the program answers that itself.
    if !footprints.iter().any(|f| f.route == "GET /health") {
        table.push_str("        .route(\"/health\", routing::get(health))\n");
    }
    let services: Vec<_> = prog.services.iter().map(|s| format!("{:?}", s.name)).collect();
    writeln!(
        rust,
        "#[tokio::main(crate = \"imprint_rt::tokio\")]\nasync fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {{\n    serve(tables(), &[{}], Later {{ resume, valid, keys: &{:?} }}, |pool| Router::new()\n{table}        .with_state(pool)).await\n}}",
        services.join(", "),
        keys.iter().collect::<Vec<_>>()
    )
    .ok();
    Ok(Output { rust, footprints })
}
