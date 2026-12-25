//! `imprint console`: the server of a program while it is being written. It starts again
//! when the program changes, and its routes are called from here.
use crate::compile::Output;
use crate::describe::{self, Call};
use crate::parser::Base;
use crate::{File, build, explain, server};
use rustyline::error::ReadlineError;
use rustyline::{DefaultEditor, ExternalPrinter};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const HELP: &str = "get /notes page=2             call a route; the same with post, put, patch and delete
post /notes text=\"two words\"  each parameter as its type asks
patch /notes/1 text:=null     with := the value is sent as written, in JSON
as                            who is signed in; a login signs in by itself
as ana                        go on as someone else, or `as public` without a session
routes                        what can be called
trace                         what each route reads, writes, calls and affects
check                         look for mistakes again
migrate                       how the database would change; --apply changes it
restart                       start the server again
quit                          stop the server and leave";

/// How often the files are looked at.
const PAUSE: Duration = Duration::from_millis(300);

enum Said {
    Text(String),
    /// Answers when all that was said before is on the screen.
    Shown(Sender<()>),
}

/// Whatever is said goes through a thread of its own. While someone types, printing may
/// have to wait for them, and nobody who holds the console can wait.
#[derive(Clone)]
pub struct Voice(Sender<Said>);

impl Voice {
    pub fn new(mut print: impl FnMut(String) + Send + 'static) -> Self {
        let (tx, rx) = channel();
        thread::spawn(move || {
            for said in rx {
                match said {
                    Said::Text(t) => print(t),
                    Said::Shown(tell) => drop(tell.send(())),
                }
            }
        });
        Voice(tx)
    }

    pub fn say(&self, text: impl Into<String>) {
        self.0.send(Said::Text(text.into())).ok();
    }

    /// Waits until it is on the screen, but not for ever: it may be waiting for the next prompt.
    fn finish(&self) {
        let (tell, told) = channel();
        self.0.send(Said::Shown(tell)).ok();
        told.recv_timeout(Duration::from_millis(500)).ok();
    }
}

/// The program as its files are now.
#[derive(Clone)]
pub struct Look {
    srcs: Vec<(PathBuf, String)>,
    result: Result<Arc<Output>, String>,
}

impl Look {
    fn at(file: &Path) -> Self {
        let src = match std::fs::read_to_string(file) {
            Ok(s) => s,
            Err(e) => return Look { srcs: vec![], result: Err(format!("{}: {e}", file.display())) },
        };
        let mut files = vec![File { name: file.into(), src }];
        let result = build(&mut files);
        let result = result.map_err(|d| explain(&d, &files)).map(|mut o| {
            for w in &mut o.warnings {
                w.msg = explain(w, &files);
            }
            Arc::new(o)
        });
        Look { srcs: files.into_iter().map(|f| (f.name, f.src)).collect(), result }
    }

    /// A file that cannot be read changes the mistake, not the sources.
    fn same(&self, other: &Look) -> bool {
        self.srcs == other.srcs && self.result.as_ref().err() == other.result.as_ref().err()
    }
}

pub struct Session {
    pub name: String,
    /// The path of its login.
    from: String,
    token: String,
}

pub type Shared = Arc<Mutex<Console>>;

pub struct Console {
    file: PathBuf,
    voice: Voice,
    /// The last one without mistakes.
    pub program: Option<Arc<Output>>,
    /// Compiled from `program`, unless that failed.
    server: Option<PathBuf>,
    pub running: Option<(Child, String)>,
    /// What the database needs before this program can start.
    pub plan: Option<String>,
    pub sessions: Vec<Session>,
    pub me: Option<usize>,
}

impl Console {
    fn update(&mut self, look: Look) {
        let new = match look.result {
            Ok(o) => o,
            Err(e) => {
                let still = if self.running.is_some() { "\n\nthe server goes on with the program as it was" } else { "" };
                return self.voice.say(e + still);
            }
        };
        for w in &new.warnings {
            self.voice.say(format!("warning: {}\n", w.msg));
        }
        self.voice.say(format!("{} routes, no mistakes found", new.routes));
        let same = self.program.as_ref().is_some_and(|old| old.rust == new.rust);
        self.program = Some(new);
        if !same {
            self.restart();
        }
    }

    pub fn check(&mut self) {
        self.update(Look::at(&self.file));
    }

    pub fn restart(&mut self) {
        let Some(program) = &self.program else {
            return self.voice.say("the program has mistakes: there is nothing to start");
        };
        self.voice.say("compiling...");
        self.server = None;
        self.plan = None;
        // The previous one works until this one is ready.
        let made = server(&self.file, &program.rust, false);
        self.stop();
        match made {
            Ok(path) => {
                self.server = Some(path);
                self.start();
            }
            Err(e) => self.voice.say(e),
        }
    }

    fn start(&mut self) {
        let Some(path) = &self.server else { return };
        let mut child = match Command::new(path).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn() {
            Ok(c) => c,
            Err(e) => return self.voice.say(e.to_string()),
        };
        let (stdout, stderr) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
        let voice = self.voice.clone();
        let complaints = thread::spawn(move || {
            let mut outdated = false;
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                // As `prepare` says it in the runtime.
                outdated |= line.contains("the program and its database differ");
                voice.say(line);
            }
            outdated
        });
        let (ready, address) = channel();
        let voice = self.voice.clone();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if let Some(a) = line.strip_prefix("listening on http://") {
                    ready.send(a.to_string()).ok();
                }
                voice.say(line);
            }
        });
        // Without an address, it has stopped.
        if let Ok(a) = address.recv() {
            self.running = Some((child, a));
            self.plan = None;
            return;
        }
        child.wait().ok();
        if complaints.join().unwrap_or(false) {
            self.voice.say("");
            self.migrate(&[]);
        }
    }

    pub fn stop(&mut self) {
        let Some((mut child, _)) = self.running.take() else { return };
        // Asked to, it ends what it has under way, and takes 8 seconds at most.
        let asked = Command::new("kill").arg(child.id().to_string()).stderr(Stdio::null()).status().is_ok_and(|s| s.success());
        let since = Instant::now();
        while asked && since.elapsed() < Duration::from_secs(10) {
            if !matches!(child.try_wait(), Ok(None)) {
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
        child.kill().ok();
        child.wait().ok();
    }

    pub fn migrate(&mut self, args: &[String]) {
        let Some(path) = &self.server else {
            return self.voice.say("there is no server to migrate with: the program has mistakes or did not compile");
        };
        let done = match Command::new(path).arg("migrate").args(args).stdin(Stdio::null()).output() {
            Ok(o) => o,
            Err(e) => return self.voice.say(e.to_string()),
        };
        let text = [done.stdout, done.stderr].map(|t| String::from_utf8_lossy(&t).into_owned()).concat();
        self.voice.say(text.trim_end());
        if self.running.is_none() {
            self.plan = Some(text.trim_end().into());
        }
        if done.status.success() && args.iter().any(|a| a == "--apply") && self.running.is_none() {
            self.start();
        }
    }

    /// What the server says of its database, a list of values for each line.
    #[cfg_attr(not(feature = "window"), allow(dead_code))]
    pub fn data(&self, args: &[&str]) -> Result<Vec<Vec<Option<String>>>, String> {
        let path = self.server.as_ref().ok_or("there is no server to look at the database with: the program has mistakes or did not compile")?;
        let done = Command::new(path).arg("data").args(args).stdin(Stdio::null()).output().map_err(|e| e.to_string())?;
        if !done.status.success() {
            return Err(String::from_utf8_lossy(&done.stderr).trim_end().into());
        }
        Ok(String::from_utf8_lossy(&done.stdout).lines().map(|l| l.split('\t').map(value).collect()).collect())
    }

    /// Empties the database or deletes it. `name` is the one that was on the screen.
    #[cfg_attr(not(feature = "window"), allow(dead_code))]
    pub fn clear(&mut self, name: &str, delete: bool) {
        self.stop();
        let done = self.data(&[if delete { "delete" } else { "empty" }, name]);
        match &done {
            Ok(_) => {
                self.sessions.clear();
                self.me = None;
                self.plan = None;
                self.voice.say(if delete { format!("{name} was deleted; to have it again, create it with `createdb {name}` and restart") } else { format!("{name} was emptied") });
            }
            Err(e) => self.voice.say(e.as_str()),
        }
        if done.is_err() || !delete {
            self.start();
        }
    }

    /// The status and the body of the answer.
    pub fn call(&mut self, method: &str, path: &str, args: &[String]) -> Result<(String, String), String> {
        let Some((_, address)) = &self.running else {
            return Err("the server is not running".into());
        };
        let calls = self.program.as_ref().map_or(&[][..], |p| &p.calls);
        let route = find(calls, method, path).ok_or(format!("there is no {method} {path}: `routes` shows what there is"))?;
        let args = args.iter().map(|a| Arg::read(a, route)).collect::<Result<Vec<_>, _>>()?;
        let token = self.me.map(|n| self.sessions[n].token.as_str());
        let (status, body) = send(address, &request(route, path, &args, token)).map_err(|e| format!("the server does not answer: {e}"))?;
        if !route.token || !status.starts_with('2') {
            return Ok((status, body));
        }
        let Some(token) = body.split("\"token\":\"").nth(1).and_then(|t| t.split('"').next()) else { return Ok((status, body)) };
        // Called as the first text of the login, which is who they are.
        let texts = route.inputs.iter().filter(|i| matches!(i.base, Base::Text(..)));
        let mut name = texts.filter_map(|i| args.iter().find(|a| a.name == i.name)).map(|a| a.value.clone()).next().unwrap_or("someone".into());
        let from = &route.path;
        // The same name can be another account in another login.
        if self.sessions.iter().any(|s| s.name == name && s.from != *from) {
            name = format!("{name} {from}");
        }
        self.sessions.retain(|s| s.name != name);
        self.sessions.push(Session { name, from: from.clone(), token: token.into() });
        self.me = Some(self.sessions.len() - 1);
        Ok((status, body))
    }

    pub fn turn_into(&mut self, name: &str) -> Result<(), String> {
        let names = || self.sessions.iter().map(|s| s.name.as_str()).chain(["public"]).collect::<Vec<_>>().join(", ");
        match name {
            "" => self.voice.say(names()),
            "public" => self.me = None,
            _ => self.me = Some(self.sessions.iter().position(|s| s.name == name).ok_or(format!("nobody has signed in as {name}; there is: {}", names()))?),
        }
        Ok(())
    }

    /// False to leave.
    fn obey(&mut self, line: &str) -> Result<bool, String> {
        let words = words(line)?;
        let Some((command, rest)) = words.split_first() else { return Ok(true) };
        let command = command.to_lowercase();
        match (command.as_str(), rest) {
            ("get" | "post" | "put" | "patch" | "delete", [path, args @ ..]) => {
                let before = self.me;
                let (status, body) = self.call(&command, path, args)?;
                self.voice.say(format!("{status}\n{}", spread(&body)).trim_end());
                if let Some(n) = self.me.filter(|_| self.me != before) {
                    self.voice.say(format!("signed in as {}", self.sessions[n].name));
                }
            }
            ("as", _) => self.turn_into(&rest.join(" "))?,
            ("migrate", _) => self.migrate(rest),
            ("routes", []) => self.voice.say(self.program.iter().flat_map(|p| &p.calls).map(shown).collect::<Vec<_>>().join("\n")),
            ("trace", []) => self.voice.say(self.program.iter().flat_map(|p| &p.footprints).map(|f| f.to_string()).collect::<Vec<_>>().join("\n").trim_end()),
            ("check", []) => self.check(),
            ("restart", []) => self.restart(),
            ("help", _) => self.voice.say(HELP),
            ("quit" | "exit", []) => return Ok(false),
            _ => return Err(format!("this is not understood: {line}\n`help` shows what can be written")),
        }
        Ok(true)
    }
}

pub fn shown(c: &Call) -> String {
    let inputs: Vec<_> = c.inputs.iter().map(|i| format!("{}{}", i.name, if i.required { "" } else { "?" })).collect();
    let inputs = if inputs.is_empty() { String::new() } else { format!("({})", inputs.join(", ")) };
    format!("{:<6} {}{inputs}  {}", c.method, c.path, c.who)
}

/// Splits what was written. Quotes keep spaces, and can start in the middle of a word.
pub fn words(line: &str) -> Result<Vec<String>, String> {
    let (mut out, mut word, mut quote) = (vec![], None::<String>, None);
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (None, c) if c.is_whitespace() => out.extend(word.take()),
            (None, '"' | '\'') => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            (Some(q), c) if c == q => quote = None,
            (Some('"'), '\\') => word.get_or_insert_default().push(match chars.next() {
                Some('n') => '\n',
                Some(c) => c,
                None => '\\',
            }),
            (_, c) => word.get_or_insert_default().push(c),
        }
    }
    if let Some(q) = quote {
        return Err(format!("a {q} is not closed"));
    }
    out.extend(word);
    Ok(out)
}

/// The route of a path. Like the server, a fixed part goes before one with a record.
pub fn find<'a>(calls: &'a [Call], method: &str, path: &str) -> Option<&'a Call> {
    let parts: Vec<_> = path.split('?').next().unwrap_or("").split('/').collect();
    let fits = |c: &&Call| {
        let of: Vec<_> = c.path.split('/').collect();
        c.method == method && of.len() == parts.len() && of.iter().zip(&parts).all(|(a, b)| a == b || a.starts_with('{') && !b.is_empty())
    };
    calls.iter().filter(fits).min_by_key(|c| c.path.split('/').map(|p| p.starts_with('{')).collect::<Vec<_>>())
}

pub struct Arg {
    pub name: String,
    pub value: String,
    /// The value in JSON.
    pub json: String,
}

impl Arg {
    pub fn read(text: &str, route: &Call) -> Result<Self, String> {
        let (name, value) = text.split_once('=').ok_or(format!("`{text}` has no value: write name=value"))?;
        if let Some(name) = name.strip_suffix(':') {
            return Ok(Arg { name: name.into(), value: value.into(), json: value.into() });
        }
        // What does not look like its type goes as text, and the server says what it wants.
        let plain = match route.inputs.iter().find(|i| i.name == name).map(|i| &i.base) {
            Some(Base::Int(..) | Base::Ref(_)) => value.parse::<i64>().ok().map(|n| n.to_string()),
            Some(Base::Bool) => value.parse::<bool>().ok().map(|b| b.to_string()),
            _ => None,
        };
        Ok(Arg { name: name.into(), value: value.into(), json: plain.unwrap_or_else(|| describe::text(value)) })
    }
}

/// `keep` are the marks that stay as they are.
pub fn escape(text: &str, keep: &str) -> String {
    let keeps = |b: u8| b.is_ascii_alphanumeric() || keep.as_bytes().contains(&b);
    text.bytes().map(|b| if keeps(b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

pub fn request(route: &Call, path: &str, args: &[Arg], token: Option<&str>) -> String {
    // Already an address: only what cannot be in one is changed.
    let mut path = escape(path, "-._~/?&=%+:@,;!$'()*");
    let mut body = String::new();
    if matches!(route.method.as_str(), "get" | "delete") {
        for a in args {
            path.push(if path.contains('?') { '&' } else { '?' });
            path += &format!("{}={}", escape(&a.name, "-._~"), escape(&a.value, "-._~"));
        }
    } else if !args.is_empty() {
        let fields: Vec<_> = args.iter().map(|a| format!("{}:{}", describe::text(&a.name), a.json)).collect();
        body = format!("{{{}}}", fields.join(","));
    }
    let token = token.map_or(String::new(), |t| format!("Authorization: Bearer {t}\r\n"));
    // In 1.0 the answer comes whole and ends when the connection does.
    format!("{} {path} HTTP/1.0\r\nHost: localhost\r\n{token}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", route.method.to_uppercase(), body.len())
}

/// The status, and the body.
fn send(address: &str, request: &str) -> std::io::Result<(String, String)> {
    let mut to = TcpStream::connect(address)?;
    to.set_read_timeout(Some(Duration::from_secs(60)))?;
    to.write_all(request.as_bytes())?;
    let mut answer = vec![];
    to.read_to_end(&mut answer)?;
    let answer = String::from_utf8_lossy(&answer);
    let (head, body) = answer.split_once("\r\n\r\n").ok_or(std::io::Error::other("the answer is not complete"))?;
    let status = head.lines().next().and_then(|l| l.split_once(' ')).map_or("", |(_, s)| s);
    Ok((status.into(), body.into()))
}

/// A list with a record in each line, or a record with a field in each line.
pub fn spread(json: &str) -> String {
    let (mut out, mut depth, mut inside, mut escaped) = (String::new(), 0, false, false);
    if matches!(json, "[]" | "{}") {
        return json.into();
    }
    for c in json.chars() {
        if inside {
            out.push(c);
            inside = escaped || c != '"';
            escaped = !escaped && c == '\\';
            continue;
        }
        match c {
            '[' | '{' => {
                depth += 1;
                out.push(c);
                if depth == 1 {
                    out.push_str("\n  ");
                }
            }
            ']' | '}' => {
                depth -= 1;
                if depth == 0 {
                    out.push('\n');
                }
                out.push(c);
            }
            ',' => out.push_str(if depth == 1 { ",\n  " } else { ", " }),
            ':' => out.push_str(": "),
            c => {
                inside = c == '"';
                out.push(c);
            }
        }
    }
    out
}

/// As the server writes it in `data`.
#[cfg_attr(not(feature = "window"), allow(dead_code))]
fn value(text: &str) -> Option<String> {
    if text == "\\N" {
        return None;
    }
    let (mut out, mut chars) = (String::new(), text.chars());
    while let Some(c) = chars.next() {
        out.push(match c {
            '\\' => match chars.next() {
                Some('t') => '\t',
                Some('n') => '\n',
                Some('r') => '\r',
                other => other.unwrap_or('\\'),
            },
            c => c,
        });
    }
    Some(out)
}

/// What a plan asks to be said with `--drop`, because it would be lost.
#[cfg_attr(not(feature = "window"), allow(dead_code))]
pub fn drops(plan: &str) -> Vec<String> {
    plan.split("say so with --drop ").skip(1).filter_map(|t| t.split_whitespace().next()).map(String::from).collect()
}

/// Not started yet: that is for `watch`.
pub fn open(file: &Path, voice: Voice) -> Result<(Shared, Look), String> {
    if std::env::var_os("DATABASE_URL").is_none() {
        return Err("DATABASE_URL is not set".into());
    }
    let look = Look::at(file);
    // Later mistakes are waited for, but without the file there is nothing to wait for.
    if look.srcs.is_empty() {
        return Err(look.result.err().unwrap_or_default());
    }
    let console = Console { file: file.into(), voice, program: None, server: None, running: None, plan: None, sessions: vec![], me: None };
    Ok((Arc::new(Mutex::new(console)), look))
}

/// Starts it, and from then on again each time its files change. `after` sees how it is left.
pub fn watch(console: Shared, mut look: Look, after: impl Fn(&Console) + Send + 'static) {
    let path = {
        let mut c = console.lock().unwrap();
        c.update(look.clone());
        after(&c);
        c.file.clone()
    };
    thread::spawn(move || {
        let mut last = look.clone();
        loop {
            thread::sleep(PAUSE);
            let now = Look::at(&path);
            // Seen twice: the editor has finished writing it.
            if now.same(&last) && !now.same(&look) {
                look = now.clone();
                let mut c = console.lock().unwrap();
                c.update(now.clone());
                after(&c);
            }
            last = now;
        }
    });
}

pub fn run(file: &Path) -> Result<(), String> {
    let mut editor = DefaultEditor::new().map_err(|e| e.to_string())?;
    // There is none when it is not a person who writes.
    let mut printer = editor.create_external_printer().ok();
    let voice = Voice::new(move |t| match &mut printer {
        Some(p) => drop(p.print(t + "\n")),
        None => println!("{t}"),
    });
    let (console, look) = open(file, voice.clone())?;
    voice.say("`help` shows what can be written here");
    watch(console.clone(), look, |_| {});

    loop {
        voice.finish();
        let prompt = {
            let c = console.lock().unwrap();
            format!("{}> ", c.me.map_or("public", |n| &c.sessions[n].name))
        };
        let line = match editor.readline(&prompt) {
            Ok(l) => l,
            Err(ReadlineError::Interrupted) => {
                voice.say("`quit` or Ctrl+D to leave");
                continue;
            }
            Err(_) => break,
        };
        // Only in memory: there may be passwords.
        editor.add_history_entry(&line).ok();
        match console.lock().unwrap().obey(&line) {
            Ok(true) => {}
            Ok(false) => break,
            Err(e) => voice.say(e),
        }
    }
    console.lock().unwrap().stop();
    voice.finish();
    Ok(())
}
