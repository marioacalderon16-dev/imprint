use crate::lexer::{METHODS, Tok};
use crate::{Diag, Pos, Res};

#[derive(Debug, Clone, PartialEq)]
pub enum Base {
    Text(i64, i64),
    Int(i64, i64),
    Secret(i64, i64),
    Bool,
    Time,
    Choice(Vec<String>),
    Ref(String),
    /// `User.name`: the same type as that field.
    Same(String, String),
}

#[derive(Debug, Clone)]
pub struct Field {
    pub pos: Pos,
    pub name: String,
    pub base: Base,
    pub opt: bool,
    pub default: Option<Expr>,
    pub unique: bool,
    pub private: bool,
    pub cascade: bool,
    /// What the records of a database that does not have it will have in it.
    pub from: Option<Expr>,
    /// The name it had in databases made before.
    pub was: Option<String>,
}

#[derive(Debug)]
pub struct Data {
    pub pos: Pos,
    pub name: String,
    pub was: Option<String>,
    pub fields: Vec<Field>,
    pub uniques: Vec<(Pos, Vec<String>)>,
    pub conditions: Vec<Condition>,
}

/// `pending when status == "requested"`: a name for something its fields say.
#[derive(Debug)]
pub struct Condition {
    pub pos: Pos,
    pub name: String,
    pub is: Expr,
}

#[derive(Debug)]
pub struct Action {
    pub pos: Pos,
    pub name: String,
    pub params: Vec<Field>,
    pub reply: Option<Vec<Field>>,
}

#[derive(Debug)]
pub struct Service {
    pub pos: Pos,
    pub name: String,
    pub actions: Vec<Action>,
}

#[derive(Debug)]
pub struct Param {
    pub pos: Pos,
    pub name: String,
    pub opt: bool,
    pub base: Option<Base>,
    pub default: Option<Expr>,
}

#[derive(Debug)]
pub enum Who {
    Public,
    By(Expr),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Ret {
    Nothing,
    One(String),
    Many(String),
}

#[derive(Debug)]
pub struct Route {
    pub pos: Pos,
    pub method: String,
    pub path: String,
    pub params: Vec<Param>,
    pub who: Who,
    pub ret: Ret,
    /// Fields whose record is answered in place of its id.
    pub with: Vec<(Pos, String)>,
    pub body: Vec<Stmt>,
}

#[derive(Debug, Clone)]
pub struct Arg {
    pub pos: Pos,
    pub name: String,
    pub value: Expr,
}

#[derive(Debug, Clone)]
pub struct Expr {
    pub pos: Pos,
    pub kind: Kind,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Pick {
    Many,
    One,
    Count,
    Any,
}

#[derive(Debug, Clone)]
pub struct Query {
    pub data: String,
    pub pick: Pick,
    pub filter: Option<Box<Expr>>,
    pub newest: bool,
    /// It says in which order, even if it is the usual one.
    pub ordered: bool,
    /// `pinned first`: the field whose yes goes before its no.
    pub first: Option<(Pos, String)>,
    pub per_page: Option<i64>,
    pub otherwise: Option<Else>,
}

#[derive(Debug, Clone)]
pub enum Kind {
    Int(i64),
    Str(String),
    Bool(bool),
    None,
    Now,
    /// `7 days`, in seconds.
    Span(i64),
    Var(String),
    /// `.title` inside a `where`
    Own(String),
    Field(Box<Expr>, String),
    Bin(&'static str, Box<Expr>, Box<Expr>),
    Not(Box<Expr>),
    Add(String, Vec<Arg>),
    Login(String, Vec<Arg>),
    Change(String, Option<Vec<Arg>>),
    Query(Query),
}

#[derive(Debug, Clone)]
pub struct Else {
    pub kind: String,
    pub message: Option<String>,
}

#[derive(Debug)]
pub struct Stmt {
    pub pos: Pos,
    pub kind: StmtKind,
}

#[derive(Debug)]
pub enum StmtKind {
    Let(String, Expr),
    Need(Expr, Else),
    Remove(Expr),
    Later(String, String, Vec<Arg>, Option<Then>),
    For(String, Expr, Vec<Stmt>),
    If(Expr, Vec<Stmt>, Vec<Stmt>),
    Logout,
    Expr(Expr),
}

/// What to do once a service answers.
#[derive(Debug)]
pub struct Then {
    pub name: String,
    pub yes: Vec<Stmt>,
    pub no: Vec<Stmt>,
}

#[derive(Debug, Default)]
pub struct Program {
    pub data: Vec<Data>,
    pub services: Vec<Service>,
    pub routes: Vec<Route>,
}

pub struct Parser {
    toks: Vec<(Tok, Pos)>,
    at: usize,
    /// Reading a `where`, not inside brackets.
    filtering: bool,
}

/// Adds a file to the program, and gives the files it uses.
pub fn parse(toks: Vec<(Tok, Pos)>, out: &mut Program) -> Res<Vec<(Pos, String)>> {
    let mut p = Parser { toks, at: 0, filtering: false };
    let mut uses = vec![];
    while p.word("use") {
        let pos = p.pos();
        let Tok::Str(path) = p.next() else { return Err(Diag::new(pos, "expected a file, such as use \"users.imp\"")) };
        if path.is_empty() || path.starts_with('/') || path.contains('\\') {
            return Err(Diag::new(pos, "this path starts at the folder of this file and is written with `/`, such as \"orders/cart.imp\""));
        }
        uses.push((pos, path));
        p.end_line()?;
    }
    while *p.peek() != Tok::Eof {
        let pos = p.pos();
        if p.word("data") {
            out.data.push(p.data(pos)?);
        } else if p.is_word("use") {
            return Err(Diag::new(pos, "`use` goes at the beginning of the file, before everything else"));
        } else if p.word("service") {
            out.services.push(p.service(pos)?);
        } else {
            out.routes.push(p.route(pos)?);
        }
    }
    Ok(uses)
}

fn upper(s: &str) -> bool {
    s.starts_with(|c: char| c.is_ascii_uppercase())
}

impl Parser {
    fn peek(&self) -> &Tok {
        &self.toks[self.at].0
    }
    fn ahead(&self, n: usize) -> &Tok {
        &self.toks[(self.at + n).min(self.toks.len() - 1)].0
    }
    fn pos(&self) -> Pos {
        self.toks[self.at].1
    }
    fn next(&mut self) -> Tok {
        let t = self.toks[self.at].0.clone();
        if self.at + 1 < self.toks.len() {
            self.at += 1;
        }
        t
    }
    fn fail<T>(&self, wanted: &str) -> Res<T> {
        Err(Diag::new(self.pos(), format!("expected {wanted}, found {}", self.peek())))
    }
    fn is_word(&self, w: &str) -> bool {
        matches!(self.peek(), Tok::Word(x) if x == w)
    }
    fn word(&mut self, w: &str) -> bool {
        let hit = self.is_word(w);
        if hit {
            self.next();
        }
        hit
    }
    fn sym(&mut self, s: &str) -> bool {
        let hit = matches!(self.peek(), Tok::Sym(x) if *x == s);
        if hit {
            self.next();
        }
        hit
    }
    fn need_sym(&mut self, s: &str) -> Res<()> {
        if self.sym(s) { Ok(()) } else { self.fail(&format!("`{s}`")) }
    }
    fn name(&mut self, what: &str) -> Res<String> {
        match self.peek().clone() {
            Tok::Word(w) => {
                self.next();
                Ok(w)
            }
            _ => self.fail(what),
        }
    }
    fn data_name(&mut self) -> Res<String> {
        match self.peek() {
            Tok::Word(w) if upper(w) => self.name(""),
            _ => self.fail("a data name, which starts with a capital letter"),
        }
    }
    fn low_name(&mut self, what: &str) -> Res<String> {
        match self.peek() {
            Tok::Word(w) if !upper(w) => self.name(""),
            _ => self.fail(&format!("{what}, which starts with a lowercase letter")),
        }
    }
    fn end_line(&mut self) -> Res<()> {
        if *self.peek() == Tok::Newline {
            self.next();
            return Ok(());
        }
        self.fail("the end of the line")
    }

    fn range(&mut self, top: i64, low: i64) -> Res<(i64, i64)> {
        if !self.sym("(") {
            return Ok((low, top));
        }
        let pos = self.pos();
        let Tok::Int(a) = self.next() else { return Err(Diag::new(pos, "expected a range such as (1..120)")) };
        self.need_sym("..")?;
        let Tok::Int(b) = self.next() else { return Err(Diag::new(pos, "expected a range such as (1..120)")) };
        self.need_sym(")")?;
        if a > b {
            return Err(Diag::new(pos, "this range is empty"));
        }
        Ok((a, b))
    }

    fn base(&mut self) -> Res<Base> {
        let name = self.name("a type")?;
        Ok(match name.as_str() {
            "Text" => {
                let (a, b) = self.range(10_000, 0)?;
                Base::Text(a, b)
            }
            "Secret" => {
                let (a, b) = self.range(200, 8)?;
                Base::Secret(a, b)
            }
            "Int" => {
                let (a, b) = self.range(i64::MAX, i64::MIN)?;
                Base::Int(a, b)
            }
            "Choice" => {
                self.need_sym("(")?;
                let mut options = vec![];
                while !self.sym(")") {
                    options.push(self.name("an option")?);
                    self.sym(",");
                }
                if options.is_empty() {
                    return self.fail("at least one option before this");
                }
                Base::Choice(options)
            }
            "Bool" => Base::Bool,
            "Time" => Base::Time,
            _ if self.sym(".") => Base::Same(name, self.name("a field name")?),
            _ => Base::Ref(name),
        })
    }

    fn field(&mut self) -> Res<Field> {
        let pos = self.pos();
        let name = self.low_name("a field name")?;
        self.need_sym(":")?;
        let base = self.base()?;
        let opt = self.sym("?");
        let mut f = Field { pos, name, base, opt, default: None, unique: false, private: false, cascade: false, from: None, was: None };
        loop {
            let pos = self.pos();
            if self.sym("=") {
                if f.default.is_some() {
                    return Err(Diag::new(pos, format!("{} has two default values", f.name)));
                }
                f.default = Some(self.default()?);
            } else if self.names_condition() && !self.is_word("was") && !self.is_word("from") {
                return Ok(f);
            } else if !matches!(self.ahead(1), Tok::Sym("(" | ":")) && self.word("unique") {
                f.unique = true;
            } else if *self.ahead(1) != Tok::Sym(":") && self.word("private") {
                f.private = true;
            } else if *self.ahead(1) != Tok::Sym(":") && self.word("cascade") {
                f.cascade = true;
            } else if *self.ahead(1) != Tok::Sym(":") && self.word("from") {
                if f.from.is_some() {
                    return Err(Diag::new(pos, format!("{} is calculated twice", f.name)));
                }
                // After a word, `-3` looks like a subtraction; not after this one.
                if let (Tok::Sym("-"), Tok::Int(n)) = (self.peek().clone(), self.ahead(1).clone())
                    && self.toks[self.at + 1].1.col == self.pos().col + 1
                {
                    self.next();
                    self.toks[self.at].0 = Tok::Int(-n);
                }
                f.from = Some(self.expr()?);
            } else if *self.ahead(1) != Tok::Sym(":") && self.word("was") {
                if f.was.is_some() {
                    return Err(Diag::new(pos, format!("{} can only have had one name before", f.name)));
                }
                f.was = Some(self.low_name("the name it had")?);
            } else {
                return Ok(f);
            }
        }
    }

    /// `pending when ...`, and not a word before a field called `when`.
    fn names_condition(&self) -> bool {
        matches!(self.peek(), Tok::Word(_)) && *self.ahead(1) == Tok::Word("when".into()) && *self.ahead(2) != Tok::Sym(":")
    }

    fn data(&mut self, pos: Pos) -> Res<Data> {
        let name = self.data_name()?;
        let was = if self.word("was") { Some(self.data_name()?) } else { None };
        let mut d = Data { pos, name, was, fields: vec![], uniques: vec![], conditions: vec![] };
        self.need_sym("{")?;
        while !self.sym("}") {
            let pos = self.pos();
            if self.is_word("unique") && *self.ahead(1) == Tok::Sym("(") {
                self.at += 2;
                let mut names = vec![];
                while !self.sym(")") {
                    names.push(self.name("a field name")?);
                    self.sym(",");
                }
                d.uniques.push((pos, names));
            } else if self.names_condition() {
                let name = self.low_name("a condition name")?;
                self.next();
                d.conditions.push(Condition { pos, name, is: self.expr()? });
            } else {
                d.fields.push(self.field()?);
            }
            self.sym(",");
        }
        self.end_line()?;
        Ok(d)
    }

    fn fields(&mut self) -> Res<Vec<Field>> {
        self.need_sym("(")?;
        let mut out = vec![];
        while !self.sym(")") {
            out.push(self.field()?);
            self.sym(",");
        }
        Ok(out)
    }

    fn service(&mut self, pos: Pos) -> Res<Service> {
        let name = self.low_name("a service name")?;
        let mut actions = vec![];
        self.need_sym("{")?;
        while !self.sym("}") {
            let pos = self.pos();
            let name = self.low_name("an action name")?;
            let params = self.fields()?;
            let reply = if self.sym("->") { Some(self.fields()?) } else { None };
            actions.push(Action { pos, name, params, reply });
            self.sym(",");
        }
        self.end_line()?;
        Ok(Service { pos, name, actions })
    }

    fn route(&mut self, pos: Pos) -> Res<Route> {
        let method = match self.peek() {
            Tok::Word(w) if METHODS.contains(&w.as_str()) => self.name("")?,
            _ => return self.fail("data, service, get, post, patch or delete"),
        };
        let Tok::Path(path) = self.peek().clone() else { return self.fail("a path such as /posts") };
        self.next();
        let mut params = vec![];
        if self.sym("(") {
            while !self.sym(")") {
                let pos = self.pos();
                let name = self.low_name("a parameter name")?;
                let opt = self.sym("?");
                let base = if self.sym(":") { Some(self.base()?) } else { None };
                let default = if self.sym("=") { Some(self.default()?) } else { None };
                params.push(Param { pos, name, opt, base, default });
                self.sym(",");
            }
        }
        let who = if self.word("public") {
            Who::Public
        } else if self.word("by") {
            Who::By(self.by()?)
        } else {
            return Err(Diag::new(pos, format!("who can use {method} {path}? Add `public`, or `by` and who")));
        };
        let mut with = vec![];
        let ret = if !self.sym("->") {
            Ret::Nothing
        } else if self.sym("[") {
            let n = self.name("a type")?;
            with = self.with()?;
            self.need_sym("]")?;
            Ret::Many(n)
        } else {
            let n = self.name("a type")?;
            with = self.with()?;
            Ret::One(n)
        };
        let body = self.block()?;
        Ok(Route { pos, method, path, params, who, ret, with, body })
    }

    fn with(&mut self) -> Res<Vec<(Pos, String)>> {
        let mut out = vec![];
        if self.word("with") {
            loop {
                out.push((self.pos(), self.name("a field name")?));
                if !self.sym(",") {
                    break;
                }
            }
        }
        Ok(out)
    }

    fn by(&mut self) -> Res<Expr> {
        let pos = self.pos();
        if let Tok::Word(w) = self.peek()
            && upper(w)
        {
            return Ok(Expr { pos, kind: Kind::Var(self.name("")?) });
        }
        self.atom()
    }

    fn block(&mut self) -> Res<Vec<Stmt>> {
        self.end_line()?;
        if *self.peek() != Tok::Indent {
            return self.fail("an indented block");
        }
        self.next();
        let mut out = vec![];
        while *self.peek() != Tok::Dedent {
            out.push(self.stmt()?);
        }
        self.next();
        Ok(out)
    }

    fn otherwise(&mut self) -> Res<Else> {
        if !self.word("else") {
            return self.fail("`else` and what to answer: missing, conflict or forbidden");
        }
        let pos = self.pos();
        let kind = self.name("missing, conflict or forbidden")?;
        let message = match self.peek().clone() {
            Tok::Str(s) => {
                self.next();
                Some(s)
            }
            _ => None,
        };
        match kind.as_str() {
            "missing" => {}
            "conflict" | "forbidden" if message.is_some() => {}
            "conflict" | "forbidden" => return Err(Diag::new(pos, format!("{kind} needs a message, such as {kind} \"already published\""))),
            _ => return Err(Diag::new(pos, "expected missing, conflict or forbidden")),
        }
        Ok(Else { kind, message })
    }

    fn stmt(&mut self) -> Res<Stmt> {
        let pos = self.pos();
        if let (Tok::Word(w), Tok::Sym("=")) = (self.peek().clone(), self.ahead(1)) {
            self.low_name("a name")?;
            self.next();
            let e = self.expr()?;
            self.end_line()?;
            return Ok(Stmt { pos, kind: StmtKind::Let(w, e) });
        }
        let kind = if self.word("need") {
            let e = self.expr()?;
            StmtKind::Need(e, self.otherwise()?)
        } else if self.word("remove") {
            StmtKind::Remove(self.expr()?)
        } else if self.word("logout") {
            StmtKind::Logout
        } else if self.word("later") {
            let s = self.name("a service name")?;
            self.need_sym(".")?;
            let a = self.name("an action name")?;
            let args = self.args()?;
            if !self.word("as") {
                self.end_line()?;
                return Ok(Stmt { pos, kind: StmtKind::Later(s, a, args, None) });
            }
            let name = self.low_name("a name for the answer")?;
            let yes = self.block()?;
            if !self.word("else") {
                return Err(Diag::new(pos, format!("what happens if {s}.{a} refuses? Add an `else` after this block")));
            }
            let no = self.block()?;
            return Ok(Stmt { pos, kind: StmtKind::Later(s, a, args, Some(Then { name, yes, no })) });
        } else if self.word("for") {
            let v = self.low_name("a name")?;
            if !self.word("in") {
                return self.fail("`in`");
            }
            let e = self.expr()?;
            return Ok(Stmt { pos, kind: StmtKind::For(v, e, self.block()?) });
        } else if self.word("if") {
            let e = self.expr()?;
            let yes = self.block()?;
            let no = if self.word("else") { self.block()? } else { vec![] };
            return Ok(Stmt { pos, kind: StmtKind::If(e, yes, no) });
        } else {
            StmtKind::Expr(self.expr()?)
        };
        self.end_line()?;
        Ok(Stmt { pos, kind })
    }

    fn args(&mut self) -> Res<Vec<Arg>> {
        self.need_sym("(")?;
        let filtering = std::mem::replace(&mut self.filtering, false);
        let mut out = vec![];
        while !self.sym(")") {
            let pos = self.pos();
            let name = self.name("an argument name")?;
            // `title` alone means `title: title`.
            let value = if self.sym(":") { self.expr()? } else { Expr { pos, kind: Kind::Var(name.clone()) } };
            out.push(Arg { pos, name, value });
            if !self.sym(",") && *self.peek() != Tok::Sym(")") {
                return self.fail("`,` or `)`");
            }
        }
        self.filtering = filtering;
        Ok(out)
    }

    fn expr(&mut self) -> Res<Expr> {
        let mut l = self.and()?;
        while self.goes_on("or") {
            let pos = self.pos();
            self.next();
            l = Expr { pos, kind: Kind::Bin("||", Box::new(l), Box::new(self.and()?)) };
        }
        Ok(l)
    }
    /// A word that joins two values, and not the name of the next field.
    fn goes_on(&self, w: &str) -> bool {
        self.is_word(w) && *self.ahead(1) != Tok::Sym(":")
    }
    fn and(&mut self) -> Res<Expr> {
        let mut l = self.not()?;
        while self.goes_on("and") {
            let pos = self.pos();
            self.next();
            l = Expr { pos, kind: Kind::Bin("&&", Box::new(l), Box::new(self.not()?)) };
        }
        Ok(l)
    }
    fn not(&mut self) -> Res<Expr> {
        let pos = self.pos();
        if self.word("not") {
            return Ok(Expr { pos, kind: Kind::Not(Box::new(self.not()?)) });
        }
        let l = self.sum()?;
        let pos = self.pos();
        let op = match self.peek() {
            Tok::Sym(s @ ("==" | "!=" | "<" | ">" | "<=" | ">=")) => *s,
            Tok::Word(w) if w == "has" && self.goes_on("has") => "has",
            _ => return Ok(l),
        };
        self.next();
        Ok(Expr { pos, kind: Kind::Bin(op, Box::new(l), Box::new(self.sum()?)) })
    }

    fn sum(&mut self) -> Res<Expr> {
        let mut l = self.product()?;
        while let Tok::Sym(op @ ("+" | "-")) = *self.peek() {
            let pos = self.pos();
            self.next();
            l = Expr { pos, kind: Kind::Bin(op, Box::new(l), Box::new(self.product()?)) };
        }
        Ok(l)
    }
    fn product(&mut self) -> Res<Expr> {
        let mut l = self.atom()?;
        while let Tok::Sym(op @ ("*" | "/" | "%")) = *self.peek() {
            let pos = self.pos();
            self.next();
            l = Expr { pos, kind: Kind::Bin(op, Box::new(l), Box::new(self.atom()?)) };
        }
        Ok(l)
    }

    /// How many seconds the unit that follows a number has.
    fn unit(&mut self) -> Option<i64> {
        let Tok::Word(w) = self.peek() else { return None };
        if *self.ahead(1) == Tok::Sym(":") {
            return None;
        }
        let n = match w.strip_suffix('s').unwrap_or(w) {
            "second" => 1,
            "minute" => 60,
            "hour" => 3600,
            "day" => 86400,
            _ => return None,
        };
        self.next();
        Some(n)
    }

    /// A value written in the program, or `now` and how long before or after.
    fn default(&mut self) -> Res<Expr> {
        // A field called `days` may come right after a number.
        if let Tok::Int(n) = *self.peek() {
            let pos = self.pos();
            self.next();
            return Ok(Expr { pos, kind: Kind::Int(n) });
        }
        let e = self.atom()?;
        if let (Kind::Now, Tok::Sym(op @ ("+" | "-"))) = (&e.kind, self.peek().clone()) {
            let pos = self.pos();
            self.next();
            return Ok(Expr { pos, kind: Kind::Bin(op, Box::new(e), Box::new(self.atom()?)) });
        }
        Ok(e)
    }

    fn atom(&mut self) -> Res<Expr> {
        let pos = self.pos();
        let kind = match self.next() {
            Tok::Int(n) => match self.unit() {
                Some(unit) => match n.checked_mul(unit) {
                    Some(s) => Kind::Span(s),
                    None => return Err(Diag::new(pos, "this is too long")),
                },
                None => Kind::Int(n),
            },
            Tok::Str(s) => Kind::Str(s),
            Tok::Sym("(") => {
                let filtering = std::mem::replace(&mut self.filtering, false);
                let e = self.expr()?;
                self.need_sym(")")?;
                self.filtering = filtering;
                e.kind
            }
            Tok::Sym(".") => Kind::Own(self.name("a field name")?),
            Tok::Word(w) => {
                let then_data = matches!(self.peek(), Tok::Word(n) if upper(n));
                match w.as_str() {
                    "true" => Kind::Bool(true),
                    "false" => Kind::Bool(false),
                    "none" => Kind::None,
                    "now" => Kind::Now,
                    "add" if then_data => Kind::Add(self.data_name()?, self.args()?),
                    "login" if then_data => Kind::Login(self.data_name()?, self.args()?),
                    "one" if then_data => return self.query(pos, Pick::One),
                    "count" if then_data => return self.query(pos, Pick::Count),
                    "any" if then_data => return self.query(pos, Pick::Any),
                    "change" if matches!(self.peek(), Tok::Word(_)) => {
                        let v = self.name("")?;
                        let args = if *self.peek() == Tok::Sym("(") { Some(self.args()?) } else { None };
                        Kind::Change(v, args)
                    }
                    _ if upper(&w) => {
                        self.at -= 1;
                        return self.query(pos, Pick::Many);
                    }
                    _ => Kind::Var(w),
                }
            }
            t => return Err(Diag::new(pos, format!("expected a value, found {t}"))),
        };
        let mut e = Expr { pos, kind };
        while matches!(self.peek(), Tok::Sym(".")) {
            self.next();
            let pos = self.pos();
            e = Expr { pos, kind: Kind::Field(Box::new(e), self.name("a field name")?) };
        }
        Ok(e)
    }

    fn query(&mut self, pos: Pos, pick: Pick) -> Res<Expr> {
        let mut q = Query { data: self.data_name()?, pick, filter: None, newest: false, ordered: false, first: None, per_page: None, otherwise: None };
        // `count` and `any` have no order or pages: inside a `where`, what
        // follows them is for the query that is being filtered.
        let theirs = self.filtering && matches!(pick, Pick::Count | Pick::Any);
        if self.word("where") {
            let filtering = std::mem::replace(&mut self.filtering, true);
            q.filter = Some(Box::new(self.expr()?));
            self.filtering = filtering;
        }
        while !theirs && *self.peek() == Tok::Sym(",") {
            match self.ahead(1).clone() {
                Tok::Word(w) if (w == "newest" || w == "oldest") && *self.ahead(2) == Tok::Word("first".into()) => {
                    if !matches!(pick, Pick::Many | Pick::One) {
                        return Err(Diag::new(self.pos(), format!("`{w} first` changes nothing here: this only looks at how many there are")));
                    }
                    if std::mem::replace(&mut q.ordered, true) {
                        return Err(Diag::new(self.pos(), "the order is given twice"));
                    }
                    q.newest = w == "newest";
                    self.at += 3;
                }
                Tok::Word(w) if !upper(&w) && *self.ahead(2) == Tok::Word("first".into()) => {
                    self.next();
                    let pos = self.pos();
                    if !matches!(pick, Pick::Many | Pick::One) {
                        return Err(Diag::new(pos, format!("`{w} first` changes nothing here: this only looks at how many there are")));
                    }
                    if let Some((_, before)) = &q.first {
                        return Err(Diag::new(pos, if *before == w { "the order is given twice".into() } else { format!("only one field can go first, and {before} already does") }));
                    }
                    q.first = Some((pos, w));
                    self.at += 2;
                }
                Tok::Int(n) if *self.ahead(2) == Tok::Word("per".into()) => {
                    if pick != Pick::Many {
                        return Err(Diag::new(self.pos(), "only a list has pages"));
                    }
                    if q.per_page.is_some() {
                        return Err(Diag::new(self.pos(), "the size of the page is given twice"));
                    }
                    if !(1..=1000).contains(&n) {
                        return Err(Diag::new(self.pos(), "a page has between 1 and 1000 items"));
                    }
                    self.at += 3;
                    if !self.word("page") {
                        return self.fail("`page`");
                    }
                    q.per_page = Some(n);
                }
                _ => {
                    // `author.admin first` or `.pinned first`
                    let path = (1..).take_while(|n| matches!(self.ahead(*n), Tok::Word(_) | Tok::Sym("."))).last().unwrap_or(0);
                    if path > 1 && *self.ahead(path) == Tok::Word("first".into()) && (1..path).any(|n| *self.ahead(n) == Tok::Sym(".")) {
                        self.next();
                        return Err(Diag::new(self.pos(), format!("only a field of {} itself can go first, by its name alone", q.data)));
                    }
                    break;
                }
            }
        }
        if pick == Pick::One {
            q.otherwise = Some(self.otherwise()?);
        }
        Ok(Expr { pos, kind: Kind::Query(q) })
    }
}
