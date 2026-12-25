mod compile;
mod console;
mod describe;
mod lexer;
mod parser;
#[cfg(test)]
mod tests;
#[cfg(feature = "window")]
mod window;

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pos {
    /// Which file of the program.
    pub file: usize,
    pub line: usize,
    pub col: usize,
}

#[derive(Debug)]
pub struct Diag {
    pub pos: Pos,
    pub msg: String,
    /// Where the other one is, when two are at odds.
    pub other: Option<Pos>,
}

impl Diag {
    pub fn new(pos: Pos, msg: impl Into<String>) -> Self {
        Diag { pos, msg: msg.into(), other: None }
    }
}

pub type Res<T> = Result<T, Diag>;

/// A file of the program: how to call it, and what it says.
pub struct File {
    pub name: PathBuf,
    pub src: String,
}

/// Compiles a program. In `files` is the main one, and those it uses are added to it.
pub fn build(files: &mut Vec<File>) -> Res<compile::Output> {
    let mut prog = parser::Program::default();
    // Links and `..` can give the same file many names: what counts is where it really is.
    let real = |p: &Path| p.canonicalize().unwrap_or(p.to_path_buf());
    let mut seen = vec![real(&files[0].name)];
    let mut n = 0;
    while n < files.len() {
        for (pos, path) in parser::parse(lexer::lex(&files[n].src, n)?, &mut prog)? {
            let beside = |file: &Path| file.parent().unwrap_or(Path::new("")).join(&path);
            let at = beside(&seen[n]);
            // The short name, unless a link makes it another place.
            let folder = files[n].name.parent().filter(|f| *f != Path::new("")).unwrap_or(Path::new("."));
            let name = if Some(real(folder).as_path()) == seen[n].parent() { beside(&files[n].name) } else { at.clone() };
            let bad = |why: String| Diag::new(pos, format!("cannot read {}: {why}", name.display()));
            // Before anything else: a wrong path is wrong even if that file is already here.
            if !std::fs::metadata(&at).map_err(|e| bad(e.to_string()))?.is_file() {
                return Err(bad("it is not a file".into()));
            }
            let at = real(&at);
            if seen.contains(&at) {
                continue;
            }
            let src = std::fs::read_to_string(&at).map_err(|e| bad(e.to_string()))?;
            seen.push(at);
            files.push(File { name, src });
        }
        n += 1;
    }
    compile::compile(&prog)
}

/// What is wrong and where, as it is shown.
pub fn explain(d: &Diag, files: &[File]) -> String {
    let f = &files[d.pos.file];
    let line = f.src.lines().nth(d.pos.line - 1).unwrap_or("");
    let other = d.other.map(|o| format!("; the other is in {}:{}", files[o.file].name.display(), o.line)).unwrap_or_default();
    format!("{}:{}:{}: {}{other}\n\n  {line}\n  {}^", f.name.display(), d.pos.line, d.pos.col, d.msg, " ".repeat(d.pos.col - 1))
}

const USAGE: &str = "imprint check <file.imp>   look for mistakes
imprint trace <file.imp>   show what each route reads, writes, calls and affects
imprint describe <file.imp> --json
                           the whole program and its footprint, for other tools
imprint build <file.imp>   compile to an optimized server, ready to deploy
imprint run <file.imp>     compile and start it (needs DATABASE_URL)
imprint console <file.imp> run it while you write it, and call its routes (needs DATABASE_URL)
imprint window <file.imp>  the same as console, in a window of its own
imprint migrate <file.imp> [--apply] [--drop Data.field]
                           show how its database would change, or change it";

/// Optimized takes longer to compile, so only `build`, which is what gets deployed, asks for it.
fn server(file: &Path, rust: &str, optimized: bool) -> Result<PathBuf, String> {
    let name: String = file
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("app")
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '_' })
        .collect();
    let name = format!("{name}_server");
    let home = Path::new(env!("CARGO_MANIFEST_DIR"));
    let dir = file.parent().unwrap_or(Path::new(".")).join(".imprint").join(&name);
    let io = |e: std::io::Error| e.to_string();
    std::fs::create_dir_all(dir.join("src")).map_err(io)?;
    let manifest = format!(
        "[package]\nname = {name:?}\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\nimprint_rt = {{ path = {:?} }}\n\n[workspace]\n",
        home.join("runtime")
    );
    std::fs::write(dir.join("Cargo.toml"), manifest).map_err(io)?;
    // The same dependency versions the runtime was tested with.
    if !dir.join("Cargo.lock").exists() {
        std::fs::copy(home.join("Cargo.lock"), dir.join("Cargo.lock")).map_err(io)?;
    }
    std::fs::write(dir.join("src/main.rs"), rust).map_err(io)?;
    let target = home.join("target");
    let ok = Command::new("cargo")
        .args(["build", "--quiet", "--manifest-path"])
        .arg(dir.join("Cargo.toml"))
        .args(optimized.then_some("--release"))
        .env("CARGO_TARGET_DIR", &target)
        .status()
        .map_err(|e| format!("cannot run cargo: {e}"))?;
    if !ok.success() {
        return Err("the generated Rust did not compile; this is a bug in Imprint, not in your program".into());
    }
    Ok(target.join(if optimized { "release" } else { "debug" }).join(name))
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (command, file, rest) = match args.as_slice() {
        [c, f, rest @ ..] if c == "migrate" || if c == "describe" { rest == ["--json"] } else { rest.is_empty() } => (c, f, rest),
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    #[cfg(feature = "window")]
    let window = window::run;
    #[cfg(not(feature = "window"))]
    let window = |_: &Path| Err(format!("this imprint was installed without its window; to have it:\n\n  cargo install --locked --features window --path {}", env!("CARGO_MANIFEST_DIR")));
    if let "console" | "window" = command.as_str() {
        let file = Path::new(file);
        return match if command == "console" { console::run(file) } else { window(file) } {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("{e}");
                ExitCode::FAILURE
            }
        };
    }
    let src = match std::fs::read_to_string(file) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{file}: {e}");
            return ExitCode::FAILURE;
        }
    };
    let mut files = vec![File { name: file.into(), src }];
    let out = match build(&mut files) {
        Ok(o) => o,
        Err(d) => {
            eprintln!("{}", explain(&d, &files));
            return ExitCode::FAILURE;
        }
    };
    let path = Path::new(file);
    let result = match command.as_str() {
        "check" => {
            for w in &out.warnings {
                eprintln!("warning: {}\n", explain(w, &files));
            }
            println!("{} routes, no mistakes found", out.routes);
            Ok(())
        }
        "trace" => {
            for f in &out.footprints {
                println!("{f}");
            }
            Ok(())
        }
        "describe" => {
            println!("{}", out.json);
            Ok(())
        }
        "build" => server(path, &out.rust, true).map(|p| println!("{}", p.display())),
        "run" => server(path, &out.rust, false).and_then(|p| match Command::new(p).status() {
            Ok(s) if s.success() => Ok(()),
            Ok(s) => Err(format!("the server stopped: {s}")),
            Err(e) => Err(e.to_string()),
        }),
        // The server carries its own tables, so it can also do this where there is no compiler.
        "migrate" => match server(path, &out.rust, false).map(|p| Command::new(p).arg("migrate").args(rest).status()) {
            Ok(Ok(s)) if s.success() => Ok(()),
            // It has already said why.
            Ok(Ok(_)) => return ExitCode::FAILURE,
            Ok(Err(e)) => Err(e.to_string()),
            Err(e) => Err(e),
        },
        _ => Err(USAGE.into()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}
