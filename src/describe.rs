//! What a program declares and what each route touches, as JSON for other tools.
use crate::compile::{Footprint, Touch};
use crate::parser::*;
use std::fmt::Write;

/// Goes up when a tool that understood the previous one would no longer understand this.
const FORMAT: i64 = 1;

/// A parameter with its type already found.
pub struct Input {
    pub name: String,
    pub base: Base,
    pub required: bool,
    pub default: Option<Expr>,
}

/// What is needed to call a route.
pub struct Call {
    /// In lower case.
    pub method: String,
    pub path: String,
    pub who: String,
    pub inputs: Vec<Input>,
    /// Answers a session.
    pub token: bool,
}

/// A route, and its footprint followed by those of the answers it waits for.
pub struct Described<'a> {
    pub route: &'a Route,
    /// The records of the path: how each is called, and its data.
    pub ids: Vec<(String, String)>,
    pub inputs: Vec<Input>,
    pub per_page: Option<i64>,
    pub foots: &'a [Footprint],
}

pub fn text(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if c < ' ' => {
                write!(out, "\\u{:04x}", c as u32).ok();
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn list(items: impl IntoIterator<Item = String>) -> String {
    format!("[{}]", items.into_iter().collect::<Vec<_>>().join(","))
}

fn texts<'a>(items: impl IntoIterator<Item = &'a String>) -> String {
    list(items.into_iter().map(|s| text(s)))
}

fn object<'a>(pairs: impl IntoIterator<Item = (&'a str, String)>) -> String {
    let pairs: Vec<_> = pairs.into_iter().map(|(k, v)| format!("{}:{v}", text(k))).collect();
    format!("{{{}}}", pairs.join(","))
}

/// A list with an element in each line, so that two versions can be compared.
fn lines(items: impl IntoIterator<Item = String>) -> String {
    let items: Vec<_> = items.into_iter().map(|i| format!("\n    {i}")).collect();
    if items.is_empty() { "[]".into() } else { format!("[{}\n  ]", items.join(",")) }
}

/// The type, with its limits if it has any.
fn kind(base: &Base) -> String {
    let sized = |is: &str, a: &i64, b: &i64| {
        let mut out = vec![("is", text(is))];
        out.extend((*a != i64::MIN).then(|| ("min", a.to_string())));
        out.extend((*b != i64::MAX).then(|| ("max", b.to_string())));
        object(out)
    };
    match base {
        Base::Text(a, b) => sized("Text", a, b),
        Base::Int(a, b) => sized("Int", a, b),
        Base::Secret(a, b) => sized("Secret", a, b),
        Base::Bool => object([("is", text("Bool"))]),
        Base::Time => object([("is", text("Time"))]),
        Base::Choice(o) => object([("is", text("Choice")), ("options", texts(o))]),
        Base::Ref(d) => object([("is", text("Ref")), ("data", text(d))]),
        Base::Same(d, f) => object([("is", text("Same")), ("data", text(d)), ("field", text(f))]),
    }
}

/// A default. A Time only has `now`, and how many seconds it is moved.
fn value(e: &Expr) -> String {
    match &e.kind {
        Kind::Int(n) => n.to_string(),
        Kind::Str(s) => text(s),
        Kind::Bool(b) => b.to_string(),
        Kind::Now => object([("now", "0".into())]),
        Kind::Bin(op, _, by) if let Kind::Span(n) = by.kind => object([("now", if *op == "-" { -n } else { n }.to_string())]),
        _ => "null".into(),
    }
}

fn touched(t: &Touch) -> String {
    object(t.iter().map(|(d, fields)| (d.as_str(), texts(fields))))
}

fn footprint(f: &Footprint) -> Vec<(&'static str, String)> {
    vec![
        ("reads", touched(&f.reads)),
        ("writes", touched(&f.writes)),
        ("calls", texts(&f.calls)),
        ("affects", texts(&f.affects)),
        ("isolated", f.serial.to_string()),
    ]
}

/// A field of some data or service, with its type already found.
fn field(f: &Field, base: &Base) -> Vec<(&'static str, String)> {
    let mut out = vec![("name", text(&f.name)), ("type", kind(base)), ("optional", f.opt.to_string())];
    out.extend(f.default.as_ref().map(|d| ("default", value(d))));
    out
}

fn data(d: &Data, base: &dyn Fn(&Field) -> Base) -> String {
    let fields = d.fields.iter().map(|f| {
        let mut out = field(f, &base(f));
        out.extend([("unique", f.unique.to_string()), ("private", f.private.to_string())]);
        object(out)
    });
    object([
        ("name", text(&d.name)),
        ("fields", list(fields)),
        ("unique", list(d.uniques.iter().map(|(_, names)| texts(names)))),
        ("conditions", texts(d.conditions.iter().map(|c| &c.name))),
    ])
}

fn service(s: &Service, base: &dyn Fn(&Field) -> Base) -> String {
    let fields = |fs: &[Field]| list(fs.iter().map(|f| object(field(f, &base(f)))));
    let actions = s.actions.iter().map(|a| object([("name", text(&a.name)), ("params", fields(&a.params)), ("reply", a.reply.as_ref().map_or("null".into(), |r| fields(r)))]));
    object([("name", text(&s.name)), ("actions", list(actions))])
}

fn route(d: &Described, prog: &Program) -> String {
    let r = d.route;
    let with = || texts(r.with.iter().map(|(_, f)| f));
    let known = |name: &String| prog.data.iter().any(|d| d.name == *name);
    let returns = match &r.ret {
        Ret::Nothing => "null".into(),
        Ret::Many(of) => {
            let mut out = vec![("is", text("List")), ("data", text(of)), ("with", with())];
            out.extend(d.per_page.map(|n| ("perPage", n.to_string())));
            object(out)
        }
        Ret::One(of) if known(of) => object([("is", text("Record")), ("data", text(of)), ("with", with())]),
        // Token, or a value on its own.
        Ret::One(of) => object([("is", text(of))]),
    };
    let params = d.inputs.iter().map(|p| {
        let mut out = vec![("name", text(&p.name)), ("type", kind(&p.base)), ("required", p.required.to_string())];
        out.extend(p.default.as_ref().map(|d| ("default", value(d))));
        object(out)
    });
    let mut out = vec![
        ("route", text(&d.foots[0].route)),
        ("method", text(&r.method.to_uppercase())),
        ("path", text(&r.path)),
        ("who", text(&d.foots[0].who)),
        ("ids", list(d.ids.iter().map(|(name, of)| object([("name", text(name)), ("data", text(of))])))),
        ("params", list(params)),
        ("returns", returns),
    ];
    out.extend(footprint(&d.foots[0]));
    let answers = d.foots[1..].iter().map(|f| {
        let mut out = vec![("route", text(&f.route))];
        out.extend(footprint(f));
        object(out)
    });
    out.push(("answers", list(answers)));
    object(out)
}

pub fn describe(prog: &Program, base: &dyn Fn(&Field) -> Base, routes: &[Described]) -> String {
    format!(
        "{{\n  \"format\": {FORMAT},\n  \"data\": {},\n  \"services\": {},\n  \"routes\": {}\n}}",
        lines(prog.data.iter().map(|d| data(d, base))),
        lines(prog.services.iter().map(|s| service(s, base))),
        lines(routes.iter().map(|r| route(r, prog)))
    )
}
