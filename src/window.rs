//! `imprint window`: the console with a form for each route.
use crate::compile::Output;
use crate::console::{self, Shared, Voice, drops, escape, spread};
use crate::describe::{Call, Input};
use crate::parser::Base;
use eframe::egui::{self, Color32, RichText};
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread;

const GOOD: Color32 = Color32::from_rgb(46, 150, 90);
const BAD: Color32 = Color32::from_rgb(208, 72, 60);
/// Lines of the log that are kept.
const KEPT: usize = 2000;

/// What the window asks for. Compiling and calling take time, and drawing cannot wait.
enum Job {
    Call { form: (String, String), path: String, args: Vec<String> },
    Become(String),
    Migrate(Vec<String>),
    /// What the database has, and the records of a table on a page.
    Look(Option<(String, usize)>),
    /// Empties the database of this name, or deletes it.
    Clear { name: String, delete: bool },
    Check,
    Restart,
}

/// What the database has.
struct Data {
    name: String,
    host: String,
    tables: Vec<Table>,
    shown: Option<Records>,
}

struct Table {
    name: String,
    count: usize,
    /// `program`, `imprint` or `other`.
    whose: String,
}

struct Records {
    table: String,
    page: usize,
    columns: Vec<String>,
    rows: Vec<Vec<Option<String>>>,
}

/// As many as the server gives.
const PAGE: usize = 50;

impl Data {
    fn read(c: &console::Console, chosen: Option<(String, usize)>) -> Result<Self, String> {
        let text = |v: Option<Option<String>>| v.flatten().unwrap_or_default();
        let mut lines = c.data(&[])?.into_iter();
        let mut first = lines.next().unwrap_or_default().into_iter();
        let (name, host) = (text(first.next()), text(first.next()));
        let tables: Vec<_> = lines
            .map(|l| {
                let mut l = l.into_iter();
                Table { name: text(l.next()), count: text(l.next()).parse().unwrap_or(0), whose: text(l.next()) }
            })
            .collect();
        let mut shown = None;
        // It may have gone since it was chosen.
        if let Some((table, page)) = chosen.filter(|(t, _)| tables.iter().any(|x| x.name == *t && x.whose == "program")) {
            let mut lines = c.data(&["show", &table, &page.to_string()])?.into_iter();
            let columns = lines.next().unwrap_or_default().into_iter().flatten().collect();
            shown = Some(Records { table, page, columns, rows: lines.collect() });
        }
        Ok(Data { name, host, tables, shown })
    }
}

/// What the window draws.
#[derive(Default)]
struct View {
    program: Option<Arc<Output>>,
    address: Option<String>,
    plan: Option<String>,
    sessions: Vec<String>,
    me: String,
    /// The route it answers, its status and its body.
    answer: Option<(String, String, String)>,
    /// The method and path of the form that was just accepted, to empty it.
    sent: Option<(String, String)>,
    data: Option<Data>,
    log: Vec<String>,
    busy: bool,
}

impl View {
    fn see(&mut self, c: &console::Console) {
        self.program = c.program.clone();
        self.address = c.running.as_ref().map(|(_, a)| a.clone());
        self.plan = c.plan.clone();
        self.sessions = c.sessions.iter().map(|s| s.name.clone()).collect();
        self.me = c.me.map_or("public".into(), |n| c.sessions[n].name.clone());
    }
}

struct Window {
    title: String,
    console: Shared,
    view: Arc<Mutex<View>>,
    jobs: Sender<Job>,
    /// The method and path of the route on screen.
    chosen: (String, String),
    /// What is written, by route and parameter.
    written: HashMap<(String, String, String), String>,
    /// What the plan would lose, and whether that is accepted.
    lost: BTreeMap<String, bool>,
    /// Whether the database is on screen, instead of a route.
    looking: bool,
    /// The name of the database, written to empty it or delete it.
    named: String,
}

fn method_color(method: &str) -> Color32 {
    match method {
        "get" => Color32::from_rgb(52, 120, 200),
        "post" => GOOD,
        "delete" => BAD,
        _ => Color32::from_rgb(190, 125, 20),
    }
}

/// The records of a path: `post` in `/posts/{post}`.
fn ids(path: &str) -> impl Iterator<Item = &str> {
    path.split('/').filter_map(|p| p.strip_prefix('{')?.strip_suffix('}'))
}

fn hint(i: &Input) -> String {
    let what = match &i.base {
        Base::Text(..) => "Text".into(),
        Base::Int(..) => "Int".into(),
        Base::Secret(..) => "Secret".into(),
        Base::Time => "2026-01-31T10:00:00Z".into(),
        Base::Ref(d) => format!("id of a {d}"),
        _ => String::new(),
    };
    if i.required { what } else { format!("{what}, optional") }
}

fn field(ui: &mut egui::Ui, i: &Input, text: &mut String) {
    let options = match &i.base {
        Base::Bool => vec!["true".to_string(), "false".into()],
        Base::Choice(o) => o.clone(),
        base => {
            let edit = match base {
                Base::Text(_, max) if *max > 200 => egui::TextEdit::multiline(text).desired_rows(3),
                _ => egui::TextEdit::singleline(text),
            };
            ui.add(edit.hint_text(hint(i)).desired_width(f32::INFINITY));
            return;
        }
    };
    egui::ComboBox::from_id_salt(&i.name).selected_text(if text.is_empty() { "-".into() } else { text.clone() }).show_ui(ui, |ui| {
        ui.selectable_value(text, String::new(), "-");
        for o in options {
            ui.selectable_value(text, o.clone(), &o);
        }
    });
}

impl Window {
    fn ask(&self, view: &mut View, job: Job) {
        view.busy = true;
        self.jobs.send(job).ok();
    }

    fn top(&mut self, ui: &mut egui::Ui, view: &mut View) {
        ui.horizontal(|ui| {
            ui.strong(&self.title);
            match &view.address {
                Some(a) => ui.colored_label(GOOD, format!("running on {a}")),
                None if view.busy => ui.weak("starting"),
                None => ui.colored_label(BAD, "stopped"),
            };
            if view.busy {
                ui.spinner();
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.add_enabled(!view.busy, egui::Button::new("Restart")).clicked() {
                    self.ask(view, Job::Restart);
                }
                if ui.add_enabled(!view.busy, egui::Button::new("Check")).on_hover_text("look for mistakes").clicked() {
                    self.ask(view, Job::Check);
                }
                if ui.add_enabled(!view.busy, egui::Button::selectable(self.looking, "Database")).on_hover_text("what the database has").clicked() {
                    self.looking = !self.looking;
                    self.named.clear();
                    if self.looking {
                        let chosen = view.data.as_ref().and_then(|d| d.shown.as_ref()).map(|s| (s.table.clone(), s.page));
                        self.ask(view, Job::Look(chosen));
                    }
                }
                let mut me = view.me.clone();
                egui::ComboBox::from_id_salt("me").selected_text(&me).show_ui(ui, |ui| {
                    for s in view.sessions.iter().map(String::as_str).chain(["public"]) {
                        ui.selectable_value(&mut me, s.into(), s);
                    }
                });
                ui.label("as");
                if me != view.me {
                    self.ask(view, Job::Become(me));
                }
            });
        });
    }

    fn plan(&mut self, ui: &mut egui::Ui, view: &mut View, plan: &str) {
        ui.strong("The database has to change before this program can start");
        ui.monospace(plan);
        for d in drops(plan) {
            self.lost.entry(d).or_default();
        }
        for (name, accepted) in &mut self.lost {
            ui.checkbox(accepted, format!("remove {name} and lose what it has"));
        }
        if ui.add_enabled(!view.busy, egui::Button::new("Change the database")).clicked() {
            let accepted = self.lost.iter().filter(|(_, yes)| **yes).flat_map(|(name, _)| ["--drop".to_string(), name.clone()]);
            let args = ["--apply".to_string()].into_iter().chain(accepted).collect();
            self.ask(view, Job::Migrate(args));
        }
    }

    fn routes(&mut self, ui: &mut egui::Ui, calls: &[Call]) {
        for c in calls {
            let this = (c.method.clone(), c.path.clone());
            let mut text = egui::text::LayoutJob::default();
            let font = egui::TextStyle::Monospace.resolve(ui.style());
            let on = !self.looking && self.chosen == this;
            let ink = if on { ui.visuals().selection.stroke.color } else { ui.visuals().text_color() };
            let color = if on { ink } else { method_color(&c.method) };
            text.append(&format!("{:<7}", c.method.to_uppercase()), 0.0, egui::TextFormat::simple(font.clone(), color));
            text.append(&c.path, 0.0, egui::TextFormat::simple(font, ink));
            if ui.selectable_label(on, text).on_hover_text(&c.who).clicked() {
                self.chosen = this;
                self.looking = false;
            }
        }
    }

    fn data(&mut self, ui: &mut egui::Ui, view: &mut View) {
        let Some(data) = view.data.take() else {
            ui.weak(if view.busy { "Looking at the database" } else { "The database could not be looked at. The reason is below." });
            return;
        };
        let free = !view.busy;
        let mut job = None;
        let chosen = data.shown.as_ref().map(|s| (s.table.clone(), s.page));
        ui.horizontal(|ui| {
            ui.strong(&data.name);
            ui.weak(format!("on {}", data.host));
            if ui.add_enabled(free, egui::Button::new("Refresh")).clicked() {
                job = Some(Job::Look(chosen.clone()));
            }
        });
        ui.add_space(6.0);
        if data.tables.is_empty() {
            ui.weak("It has no tables.");
        }
        egui::Grid::new("tables").num_columns(3).spacing([16.0, 4.0]).show(ui, |ui| {
            for t in &data.tables {
                if t.whose == "program" {
                    let on = chosen.as_ref().is_some_and(|(c, _)| *c == t.name);
                    if ui.add_enabled(free, egui::Button::selectable(on, &t.name)).clicked() {
                        job = Some(Job::Look(Some((t.name.clone(), 1))));
                    }
                } else {
                    ui.weak(&t.name);
                }
                ui.label(format!("{} {}", t.count, if t.count == 1 { "record" } else { "records" }));
                ui.weak(match t.whose.as_str() {
                    "program" => "",
                    "imprint" => "used by Imprint",
                    _ => "not of this program",
                });
                ui.end_row();
            }
        });
        if let Some(s) = &data.shown {
            ui.separator();
            let count = data.tables.iter().find(|t| t.name == s.table).map_or(0, |t| t.count);
            let pages = count.div_ceil(PAGE).max(1);
            ui.horizontal(|ui| {
                ui.strong(&s.table);
                ui.weak("newest first");
                for (text, page, there) in [("Previous", s.page.saturating_sub(1), s.page > 1), ("Next", s.page + 1, s.page < pages)] {
                    if ui.add_enabled(free && there, egui::Button::new(text)).clicked() {
                        job = Some(Job::Look(Some((s.table.clone(), page))));
                    }
                }
                ui.weak(format!("page {} of {pages}", s.page));
            });
            egui::ScrollArea::horizontal().id_salt("records").show(ui, |ui| {
                egui::Grid::new(("records", &s.table)).striped(true).spacing([16.0, 4.0]).show(ui, |ui| {
                    for c in &s.columns {
                        ui.strong(c);
                    }
                    ui.end_row();
                    for r in &s.rows {
                        for v in r {
                            match v {
                                Some(v) => {
                                    // One line for each record; the rest is seen by pointing at it.
                                    let line: String = v.chars().take(60).map(|c| if c.is_control() { ' ' } else { c }).collect();
                                    let cut = line != *v;
                                    let label = ui.add(egui::Label::new(RichText::new(if cut { line + "…" } else { line }).monospace()).extend());
                                    if cut {
                                        label.on_hover_text(v);
                                    }
                                }
                                None => drop(ui.weak("none")),
                            }
                        }
                        ui.end_row();
                    }
                });
            });
        }
        ui.separator();
        ui.label(format!("To empty or delete this database, write its name: {}", data.name));
        ui.horizontal(|ui| {
            ui.add(egui::TextEdit::singleline(&mut self.named).hint_text("name of the database").desired_width(200.0));
            let sure = free && self.named == data.name;
            for (text, delete, what) in [
                ("Empty", false, "removes every record of this program, its sessions and its waiting calls; the tables stay"),
                ("Delete", true, "removes the whole database, with all the tables above"),
            ] {
                let button = egui::Button::new(RichText::new(text).color(BAD));
                if ui.add_enabled(sure, button).on_hover_text(what).on_disabled_hover_text(what).clicked() {
                    job = Some(Job::Clear { name: data.name.clone(), delete });
                }
            }
        });
        ui.weak("It cannot be undone.");
        view.data = Some(data);
        if let Some(job) = job {
            self.named.clear();
            self.ask(view, job);
        }
    }

    fn form(&mut self, ui: &mut egui::Ui, view: &mut View, c: &Call) {
        ui.horizontal(|ui| {
            ui.label(RichText::new(c.method.to_uppercase()).monospace().strong().color(method_color(&c.method)));
            ui.label(RichText::new(&c.path).monospace().strong());
            ui.weak(&c.who);
        });
        ui.add_space(6.0);
        let (mut path, mut ready) = (c.path.clone(), view.address.is_some() && !view.busy);
        let mut args = vec![];
        egui::Grid::new(&self.chosen).num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
            for id in ids(&c.path) {
                ui.label(id);
                let text = self.written.entry((c.method.clone(), c.path.clone(), format!("{{{id}}}"))).or_default();
                ui.add(egui::TextEdit::singleline(text).hint_text("id").desired_width(f32::INFINITY));
                ui.end_row();
                ready &= !text.trim().is_empty();
                path = path.replace(&format!("{{{id}}}"), &escape(text.trim(), "-._~"));
            }
            for i in &c.inputs {
                ui.label(&i.name);
                let first = if i.name == "page" { "1" } else { "" };
                let text = self.written.entry((c.method.clone(), c.path.clone(), i.name.clone())).or_insert(first.into());
                field(ui, i, text);
                ui.end_row();
                // Empty is not to send it, except for a text that has to be there.
                if !text.is_empty() || i.required && matches!(i.base, Base::Text(..) | Base::Secret(..)) {
                    args.push(format!("{}={text}", i.name));
                }
            }
        });
        ui.add_space(6.0);
        let enter = ui.input(|i| i.modifiers.command && i.key_pressed(egui::Key::Enter));
        let send = ui.add_enabled(ready, egui::Button::new("Send")).on_hover_text("or Cmd/Ctrl + Enter");
        if send.clicked() || ready && enter {
            self.ask(view, Job::Call { form: self.chosen.clone(), path, args });
        }
    }
}

impl eframe::App for Window {
    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        let shared = self.view.clone();
        let view = &mut *shared.lock().unwrap();
        if let Some((method, path)) = view.sent.take() {
            self.written.retain(|(m, p, _), _| *m != method || *p != path);
        }
        egui::Panel::top("top").show(ui, |ui| {
            ui.add_space(4.0);
            self.top(ui, view);
            ui.add_space(4.0);
        });
        egui::Panel::bottom("log").resizable(true).default_size(170.0).show(ui, |ui| {
            egui::ScrollArea::both().auto_shrink(false).stick_to_bottom(true).show(ui, |ui| {
                ui.add(egui::Label::new(RichText::new(view.log.join("\n")).monospace()).extend());
            });
        });
        let program = view.program.clone();
        let calls = program.as_ref().map_or(&[][..], |p| &p.calls);
        egui::Panel::left("routes").resizable(true).default_size(250.0).show(ui, |ui| {
            egui::ScrollArea::both().auto_shrink(false).show(ui, |ui| self.routes(ui, calls));
        });
        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                if let Some(plan) = view.plan.clone() {
                    ui.group(|ui| self.plan(ui, view, &plan));
                    ui.add_space(10.0);
                } else {
                    self.lost.clear();
                }
                if self.looking {
                    return self.data(ui, view);
                }
                match calls.iter().find(|c| (&c.method, &c.path) == (&self.chosen.0, &self.chosen.1)) {
                    Some(c) => self.form(ui, view, c),
                    None if program.is_some() && calls.is_empty() => {
                        ui.strong("This program has no routes yet");
                        ui.label(format!("Write them in {} with your editor. When you save it, they appear here.", self.title));
                    }
                    None => drop(ui.weak("Choose a route to call it.")),
                }
                if let Some((route, status, body)) = &view.answer {
                    ui.separator();
                    ui.horizontal(|ui| {
                        ui.colored_label(if status.starts_with('2') { GOOD } else { BAD }, status);
                        ui.weak(route);
                    });
                    ui.add(egui::Label::new(RichText::new(body).monospace()).selectable(true).wrap());
                }
            });
        });
    }

    fn on_exit(&mut self, _: Option<&eframe::glow::Context>) {
        self.console.lock().unwrap().stop();
    }
}

/// Does what the window asks, one thing after another.
fn work(console: &Shared, view: &Mutex<View>, voice: &Voice, job: Job) {
    let mut c = console.lock().unwrap();
    let mut answer = None;
    let mut sent = None;
    // What was seen, unless this changes it.
    let mut data = None;
    let done = match job {
        Job::Call { form, path, args } => {
            let method = &form.0;
            let route = format!("{} {path}", method.to_uppercase());
            match c.call(method, &path, &args) {
                Ok((status, body)) => {
                    voice.say(format!("{route}  {status}"));
                    // A get keeps its filters, and a refusal what there is to correct.
                    if status.starts_with('2') && method != "get" {
                        sent = Some(form);
                    }
                    answer = Some((route, status, spread(&body)));
                    Ok(())
                }
                Err(e) => Err(e),
            }
        }
        Job::Become(name) => c.turn_into(&name),
        Job::Migrate(args) => {
            c.migrate(&args);
            Ok(())
        }
        Job::Look(chosen) => match Data::read(&c, chosen) {
            Ok(d) => {
                data = Some(Some(d));
                Ok(())
            }
            Err(e) => {
                data = Some(None);
                Err(e)
            }
        },
        Job::Clear { name, delete } => {
            c.clear(&name, delete);
            // Once deleted there is nothing to look at.
            data = Some(Data::read(&c, None).ok());
            Ok(())
        }
        Job::Check => {
            c.check();
            Ok(())
        }
        Job::Restart => {
            c.restart();
            Ok(())
        }
    };
    if let Err(e) = done {
        voice.say(e);
    }
    let mut view = view.lock().unwrap();
    view.see(&c);
    view.answer = answer.or(view.answer.take());
    view.sent = sent.or(view.sent.take());
    if let Some(d) = data {
        view.data = d;
    }
    view.busy = false;
}

pub fn run(file: &Path) -> Result<(), String> {
    let view = Arc::new(Mutex::new(View { me: "public".into(), busy: true, ..Default::default() }));
    let screen = Arc::new(Mutex::new(None::<egui::Context>));
    let redraw = {
        let screen = screen.clone();
        move || {
            if let Some(c) = &*screen.lock().unwrap() {
                c.request_repaint();
            }
        }
    };
    let voice = {
        let (view, redraw) = (view.clone(), redraw.clone());
        Voice::new(move |text| {
            let mut v = view.lock().unwrap();
            v.log.extend(text.lines().map(String::from));
            let extra = v.log.len().saturating_sub(KEPT);
            v.log.drain(..extra);
            drop(v);
            redraw();
        })
    };
    let (console, look) = console::open(file, voice.clone())?;
    let (jobs, asked) = channel();
    let title = file.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let window = Window { title: title.clone(), console: console.clone(), view: view.clone(), jobs, chosen: Default::default(), written: HashMap::new(), lost: BTreeMap::new(), looking: false, named: String::new() };
    thread::spawn(move || {
        let (seen, again) = (view.clone(), redraw.clone());
        console::watch(console.clone(), look, move |c| {
            seen.lock().unwrap().see(c);
            again();
        });
        view.lock().unwrap().busy = false;
        redraw();
        for job in asked {
            work(&console, &view, &voice, job);
            redraw();
        }
    });
    let options = eframe::NativeOptions { viewport: egui::ViewportBuilder::default().with_inner_size([980.0, 680.0]).with_min_inner_size([640.0, 420.0]), ..Default::default() };
    let start = move |cc: &eframe::CreationContext| {
        *screen.lock().unwrap() = Some(cc.egui_ctx.clone());
        Ok(Box::new(window) as Box<dyn eframe::App>)
    };
    eframe::run_native(&format!("Imprint: {title}"), options, Box::new(start)).map_err(|e| e.to_string())
}
