use crate::{Diag, Pos, Res};

#[derive(Debug, Clone, PartialEq)]
pub enum Tok {
    Word(String),
    Int(i64),
    Str(String),
    Path(String),
    Sym(&'static str),
    Newline,
    Indent,
    Dedent,
    Eof,
}

impl std::fmt::Display for Tok {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Tok::Word(w) => write!(f, "`{w}`"),
            Tok::Int(n) => write!(f, "`{n}`"),
            Tok::Str(s) => write!(f, "{s:?}"),
            Tok::Path(p) => write!(f, "`{p}`"),
            Tok::Sym(s) => write!(f, "`{s}`"),
            Tok::Newline => write!(f, "the end of the line"),
            Tok::Indent => write!(f, "an indented block"),
            Tok::Dedent => write!(f, "the end of the block"),
            Tok::Eof => write!(f, "the end of the file"),
        }
    }
}

pub const METHODS: [&str; 4] = ["get", "post", "patch", "delete"];
// Longest first, so ".." is never read as two dots.
const SYMS: [&str; 24] = ["->", "==", "!=", "<=", ">=", "..", "(", ")", "[", "]", "{", "}", ":", ",", ".", "?", "=", "<", ">", "+", "-", "*", "/", "%"];

/// After a value, `-` subtracts; elsewhere it makes a number negative.
fn after_value(out: &[(Tok, Pos)]) -> bool {
    matches!(out.last(), Some((Tok::Word(_) | Tok::Int(_) | Tok::Str(_) | Tok::Sym(")"), _)))
}

/// `file` is which one of the program's files this is.
pub fn lex(src: &str, file: usize) -> Res<Vec<(Tok, Pos)>> {
    let mut out = vec![];
    let mut indents = vec![0usize];
    let mut depth = 0i32;
    let mut last = Pos { file, line: 1, col: 1 };

    for (n, text) in src.lines().enumerate() {
        let cs: Vec<char> = text.chars().collect();
        let at = |i: usize| Pos { file, line: n + 1, col: i + 1 };
        let mut i = cs.iter().take_while(|c| **c == ' ').count();
        if cs.get(i) == Some(&'\t') {
            return Err(Diag::new(at(i), "use spaces, not tabs"));
        }
        if i == cs.len() || cs[i] == '#' {
            continue;
        }
        if depth == 0 {
            let top = *indents.last().unwrap_or(&0);
            if i > top {
                indents.push(i);
                out.push((Tok::Indent, at(i)));
            }
            while i < *indents.last().unwrap_or(&0) {
                indents.pop();
                out.push((Tok::Dedent, at(i)));
            }
            if i != *indents.last().unwrap_or(&0) {
                return Err(Diag::new(at(i), "this indentation matches no open block"));
            }
        }
        let start = i;
        while i < cs.len() {
            let c = cs[i];
            let pos = at(i);
            last = pos;
            if c == ' ' {
                i += 1;
            } else if c == '#' {
                break;
            } else if c == '/' && depth == 0 && indents.len() == 1 {
                let from = i;
                while i < cs.len() && cs[i] != '(' && cs[i] != ' ' {
                    i += 1;
                }
                let before: String = cs[start..from].iter().collect();
                if !METHODS.contains(&before.trim()) {
                    return Err(Diag::new(pos, "a path can only follow get, post, patch or delete"));
                }
                out.push((Tok::Path(cs[from..i].iter().collect()), pos));
            } else if c.is_ascii_alphabetic() || c == '_' {
                let from = i;
                while i < cs.len() && (cs[i].is_ascii_alphanumeric() || cs[i] == '_') {
                    i += 1;
                }
                out.push((Tok::Word(cs[from..i].iter().collect()), pos));
            } else if c.is_ascii_digit() || (c == '-' && !after_value(&out) && cs.get(i + 1).is_some_and(|d| d.is_ascii_digit())) {
                let from = i;
                i += 1;
                while i < cs.len() && cs[i].is_ascii_digit() {
                    i += 1;
                }
                let s: String = cs[from..i].iter().collect();
                out.push((Tok::Int(s.parse().map_err(|_| Diag::new(pos, "this number is too large"))?), pos));
            } else if c == '"' {
                let mut s = String::new();
                i += 1;
                loop {
                    match cs.get(i) {
                        None => return Err(Diag::new(pos, "this text is never closed")),
                        Some('"') => break,
                        Some('\\') => {
                            i += 1;
                            s.push(match cs.get(i) {
                                Some('n') => '\n',
                                Some('"') => '"',
                                Some('\\') => '\\',
                                _ => return Err(Diag::new(at(i), "unknown escape; use \\n, \\\" or \\\\")),
                            });
                        }
                        Some('\0') => return Err(Diag::new(at(i), "a text cannot hold the character U+0000")),
                        Some(c) => s.push(*c),
                    }
                    i += 1;
                }
                i += 1;
                out.push((Tok::Str(s), pos));
            } else {
                let rest: String = cs[i..cs.len().min(i + 2)].iter().collect();
                let Some(sym) = SYMS.iter().find(|s| rest.starts_with(**s)) else {
                    return Err(Diag::new(pos, format!("unexpected character `{c}`")));
                };
                match *sym {
                    "(" | "[" | "{" => depth += 1,
                    ")" | "]" | "}" => depth -= 1,
                    _ => {}
                }
                if depth < 0 {
                    return Err(Diag::new(pos, format!("`{sym}` closes nothing")));
                }
                i += sym.len();
                out.push((Tok::Sym(sym), pos));
            }
        }
        if depth == 0 {
            out.push((Tok::Newline, at(cs.len())));
        }
    }
    if depth > 0 {
        return Err(Diag::new(last, "a bracket is never closed"));
    }
    for _ in 1..indents.len() {
        out.push((Tok::Dedent, last));
    }
    out.push((Tok::Eof, last));
    Ok(out)
}
