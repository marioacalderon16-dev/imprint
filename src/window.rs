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
    Call { method: String, path: String, args: Vec<String> },
    Become(String),
    Migrate(Vec<String>),
    Restart,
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
                _ => egui::TextEdit::singleline(text).password(matches!(base, Base::Secret(..))),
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
            let on = self.chosen == this;
            let ink = if on { ui.visuals().selection.stroke.color } else { ui.visuals().text_color() };
            let color = if on { ink } else { method_color(&c.method) };
            text.append(&format!("{:<7}", c.method.to_uppercase()), 0.0, egui::TextFormat::simple(font.clone(), color));
            text.append(&c.path, 0.0, egui::TextFormat::simple(font, ink));
            if ui.selectable_label(on, text).on_hover_text(&c.who).clicked() {
                self.chosen = this;
            }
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
            self.ask(view, Job::Call { method: c.method.clone(), path, args });
        }
    }
}

impl eframe::App for Window {
    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        let shared = self.view.clone();
        let view = &mut *shared.lock().unwrap();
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
                match calls.iter().find(|c| (&c.method, &c.path) == (&self.chosen.0, &self.chosen.1)) {
                    Some(c) => self.form(ui, view, c),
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
    let done = match job {
        Job::Call { method, path, args } => {
            let route = format!("{} {path}", method.to_uppercase());
            match c.call(&method, &path, &args) {
                Ok((status, body)) => {
                    voice.say(format!("{route}  {status}"));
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
    let window = Window { title: title.clone(), console: console.clone(), view: view.clone(), jobs, chosen: Default::default(), written: HashMap::new(), lost: BTreeMap::new() };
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
