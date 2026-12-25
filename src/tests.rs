use crate::{File, compile::Output, explain};

fn build(src: &str) -> crate::Res<Output> {
    crate::build(&mut vec![File { name: "test.imp".into(), src: src.into() }])
}

const BASE: &str = r#"
data User { name: Text(1..20) unique, email: Text private, password: Secret }
data Post { author: User, title: Text, note: Text?, public_: Bool = false }
data Comment {
  body: Text
  post: Post cascade
  unique (post, body)
}
data Job { state: Choice(open, shut) = "open", tries: Int(0..9) = 0 }
service mail {
  send(to: Text)
  ask(to: Text) -> (word: Text)
}
"#;

fn error(route: &str) -> String {
    match build(&format!("{BASE}\n{route}\n")) {
        Ok(_) => panic!("this should not compile:\n{route}"),
        Err(d) => d.msg,
    }
}

fn traces(route: &str) -> Vec<String> {
    match build(&format!("{BASE}\n{route}\n")) {
        Ok(o) => o.footprints.iter().map(|f| f.to_string()).collect(),
        Err(d) => panic!("{:?}: {}", d.pos, d.msg),
    }
}

#[test]
fn a_new_secret_closes_sessions() {
    let rust = |route: &str| build(&format!("{BASE}\n{route}\n")).unwrap_or_else(|d| panic!("{}", d.msg)).rust;
    let t = traces("post /x(password: User.password) by User\n  change me(password)");
    assert!(t[0].contains("writes   User.password, sessions"), "{}", t[0]);
    assert!(rust("post /x(password: User.password) by User\n  change me(password)").contains("v_me.id, Some(headers))"));
    // Whoever is not known has no session to keep.
    assert!(rust("post /x/{user}(password) public\n  change user(password)").contains("v_user.id, None)"));
    assert!(!rust("post /x(name: User.name) by User\n  change me(name)").contains("close_sessions"));
}

#[test]
fn rejects_mistakes() {
    for (route, wanted) in [
        ("get /x public -> Text\n  \"a\" -1", "this is Text, and Int is needed here"),
        ("get /posts(page) -> [Post]\n  Post, 5 per page", "who can use get /posts"),
        ("get /posts public -> [Post]\n  Post", "no limit"),
        ("get /posts public -> [Post]\n  Post, 5 per page", "take a `page`"),
        ("get /posts/{post} by User -> Post\n  change post(title: \"x\")", "a get must not change"),
        ("get /posts/{post} by User -> Post\n  later mail.send(to: \"x\")\n  post", "a get must not change"),
        ("post /posts(title) by User -> Post\n  add Post(title)", "also needs: author"),
        ("post /posts(title) public -> Post\n  add Post(author: me, title)", "does not know who `me` is"),
        ("post /x by User\n  later mail.send(to: me.password)", "Secret"),
        ("post /x(password: User.password) by User\n  need me.password == password else missing", "Secret cannot be compared"),
        ("get /x/{post} public -> User\n  post", "promises User"),
        ("get /x/{post} public -> Post\n  need post.title == 3 else missing\n  post", "cannot compare Text with Int"),
        ("get /x/{post} public -> Post\n  need post.nope == 3 else missing\n  post", "has no field nope"),
        ("get /x/{post}(page) public -> [Comment]\n  Comment where post == post, 5 per page", "write the field as .post"),
        ("post /x/{post} by User\n  later mail.send(to: post.note)", "may be none"),
        ("post /x by User\n  later mail.send()", "also needs to"),
        ("post /x by User\n  remove Post", "say which Post"),
        ("post /x/{job} by User\n  change job(state: \"opne\")", "not an option; there is: open, shut"),
        ("post /x/{job} by User\n  need job.state == \"closed\" else missing", "not an option"),
        ("post /x/{job} by User\n  change job(tries: job.state + 1)", "Int is needed"),
        ("post /x by User\n  n = 1\n  n = \"a\"", "n is Int"),
        ("post /x/{job} by User\n  job = 1", "already has a value"),
        ("post /x/{job} by User\n  later mail.ask(to: \"a\") as r\n    change job(tries: 1)", "refuses? Add an `else`"),
        ("post /x by User\n  later mail.send(to: \"a\") as r\n    logout\n  else\n    logout", "declares no answer"),
        ("post /x/{job} by User\n  later mail.ask(to: \"a\") as r\n    need job.tries == 1 else missing\n  else\n    change job(tries: 1)", "nobody is waiting"),
        ("post /x/{job} by User\n  later mail.ask(to: \"a\") as r\n    later mail.send(to: r.nope)\n  else\n    change job(tries: 1)", "has no nope"),
        ("post /x/{job} by User\n  later mail.ask(to: \"a\") as r\n    change job(tries: 1)\n  else\n    later mail.send(to: r.word)", "nothing here is called r"),
        ("get /x/{post} public -> Post with title\n  post", "point to other data"),
        ("post /x(zip) by User\n  need zip == 1 else missing", "what type is zip"),
        ("get /x/{post} public -> Post\n  post\n\nget /x/{user} public -> User\n  user", "declared twice"),
        ("data Me { password: Secret }\n\npatch /x/{me}(password) by me\n  change me", "always who is asking"),
        ("post /x(password?: User.password) by User\n  later mail.ask(to: \"a\") as r\n    change me(password)\n  else\n    change me(password)", "cannot be kept"),
        ("data Both { a: Text unique, b: Text unique, p: Secret }\n\npost /x(a, b, p) public -> Token\n  login Both(a, b, p)", "one more"),
        ("data Two { a: Text unique, p: Secret, q: Secret }\n\npost /x(a, p, q) public -> Token\n  login Two(a, p, q)", "one more"),
        ("post /x(password: Secret(1..10)) by User\n  change me(password)", "8..200 are needed"),
        ("post /x(password?: Secret(1..10)) by User\n  change me(password)", "8..200 are needed"),
        ("data Opt { p: Secret? }\n\nget /x/{opt}(p?: Opt.p) public -> Int\n  count Opt where .p == p", "Secret cannot be compared"),
        ("get /x(user: User) by user -> User\n  user", "before the input is read"),
        ("get /x public -> Int\n  count User where id + 1", "needs a yes or no, and this is Int"),
        ("post /x/{job} public\n  change job(tries: 1, tries: 2)", "given twice"),
        ("post /x/{job} public\n  change job(created: now)", "sets created by itself"),
        ("post /x/{job} public\n  change job(id: 5)", "sets id by itself"),
        ("post /x by User\n  change me(password: me.password)", "saved Secret"),
        ("post /x by User\n  p = me.password\n  change me(password: p)", "saved Secret"),
        ("data Opt { p: Secret? }\n\npost /x/{opt} public\n  change opt(p: opt.p)", "saved Secret"),
        ("post /x(name) by User -> Token\n  login User(name, password: me.password)", "saved Secret"),
        ("post /x by User\n  p = me.password\n  later mail.ask(to: \"a\") as r\n    change me(password: p)\n  else\n    change me(name: \"n\")", "cannot be kept"),
        ("post /x by User\n  later mail.ask(to: \"a\") as r\n    r_word = me.password\n    change me(name: r_word)\n  else\n    change me(name: \"n\")", "saved Secret"),
        ("post /x by User\n  later mail.ask(to: \"a\") as r\n    all = r\n    change me(name: all.word)\n  else\n    change me(name: \"n\")", "whole answer"),
        ("post /x public\n  me = 1\n  logout", "always who is asking"),
        ("post /x public\n  logout", "only a route with `by`"),
        ("post /x public\n  for me in User where name == \"a\"\n    change me(name: \"b\")", "always who is asking"),
        ("post /x public\n  later mail.ask(to: \"a\") as me\n    later mail.send(to: me.word)\n  else\n    later mail.send(to: \"b\")", "always who is asking"),
        ("get /x public -> Int\n  count User, 1 per page", "only a list has pages"),
        ("get /x(page) public -> [Post]\n  Post, newest first, oldest first, 5 per page", "order is given twice"),
        ("get /x(page) public -> [Post]\n  Post, 5 per page, newest first, 20 per page", "size of the page is given twice"),
        ("get /x/{post} public -> Int\n  count Comment where post.title == \"a\"", "write the field as .post"),
        // Another field with a dot says nothing of this one.
        ("get /x/{post}(body: Text) public -> Int\n  count Comment where .post == post and body == \"a\"", "write the field as .body"),
        ("get /x/{post}(body: Text) public -> Int\n  count Comment where .post == post and author.name == body", "or give the other one another name"),
        // Nor does the one of a query inside.
        ("post /x(title: Text) public\n  remove Post where title == \"a\" and (any Post where .title == title)", "write the field as .title"),
        ("get /x public -> Int\n  count Comment where body.title == \"a\"", "Text has no fields"),
        ("get /x public -> Int\n  count Comment where post.nope == \"a\"", "Post has no field nope"),
        ("get /x public -> Int\n  count Comment where post.author", "needs a yes or no"),
        ("get /x public -> Int\n  count Post where author.password == \"a\"", "Secret cannot be compared"),
        ("get /x public -> Int\n  count Post where author.name == none", "never none"),
        ("post /x/{post} public\n  if post.note == none\n    later mail.send(to: post.note)", "may be none"),
        ("post /x/{post} public\n  if post.note != none\n    change post(note: none)\n    later mail.send(to: post.note)", "may be none"),
        ("post /x/{post} public\n  if post.note != none\n    change post(title: \"a\")\n  later mail.send(to: post.note)", "may be none"),
        ("post /x/{post} public\n  if post.note != none or post.title == \"a\"\n    later mail.send(to: post.note)", "may be none"),
        ("post /x/{post} public\n  if not post.note != none\n    later mail.send(to: post.note)", "may be none"),
        ("post /x/{post} public\n  need post.note != none else missing\n  for u in User\n    later mail.send(to: post.note)\n    change post(note: none)", "may be none"),
        ("post /x(a?: Text, b?: Text) public\n  c = a\n  need c != none else missing\n  c = b\n  later mail.send(to: c)", "may be none"),
        ("post /x(a?: Text) public\n  need a != none else missing\n  later mail.ask(to: a) as r\n    later mail.send(to: a)\n  else\n    later mail.send(to: \"x\")", "may be none"),
        ("post /x/{post} public\n  if post.note != none and (change post(note: none)).title == \"a\"\n    later mail.send(to: post.note)", "may be none"),
        ("data Opt { user: User, boss: User?, note: Text? }\n\nget /x/{opt} public -> Text\n  opt.boss.name", "first check it"),
        ("data Opt { post: Post }\n\nget /x/{opt} public -> Text\n  need opt.post.note != none else missing\n  opt.post.note", "promises Text"),
        ("post /x public\n  remove Post where title == \"a\", oldest first", "and nothing else"),
        ("post /x public\n  remove Post where title == \"a\", newest first", "and nothing else"),
        ("data Opt { me: User }", "always who is asking"),
        ("data Ev { at: Time, due: Time?, n: Int }\n\nget /x/{ev} public -> Time\n  ev.at + 1", "how much is this"),
        ("data Ev { at: Time, due: Time?, n: Int }\n\nget /x/{ev} public -> Time\n  ev.at + ev.n", "how much is this"),
        ("data Ev { at: Time, due: Time?, n: Int }\n\nget /x/{ev} public -> Bool\n  now - ev.at > 1 hour", "two times cannot"),
        ("data Ev { at: Time, due: Time?, n: Int }\n\nget /x/{ev} public -> Time\n  1 hour - ev.at", "only a length of time"),
        ("data Ev { at: Time, due: Time?, n: Int }\n\nget /x/{ev} public -> Time\n  ev.due + 1 hour", "may be none"),
        ("data Ev { at: Time, due: Time?, n: Int }\n\nget /x/{ev} public -> Time\n  ev.at * 1 hour", "this is Time, and Int is needed"),
        ("data Ev { at: Time, due: Time?, n: Int }\n\nget /x public -> Int\n  1 day", "promises Int, and this is a length of time"),
        ("data Ev { at: Time, due: Time?, n: Int }\n\nget /x public -> Bool\n  1 day == 24 hours", "cannot be compared"),
        ("data Ev { at: Time, due: Time?, n: Int }\n\nget /x public -> Bool\n  1 day > 2 hours", "cannot be compared"),
        ("data Ev { at: Time, due: Time?, n: Int }\n\nget /x public -> Int\n  1 day * 1 day", "cannot be multiplied"),
        ("data Ev { at: Time, due: Time?, n: Int }\n\nget /x public -> Int\n  1 day + 1", "a length of time is needed"),
        ("data Ev { at: Time, due: Time?, n: Int }\n\npost /x(at) public\n  add Ev(at, n: 1 day)", "this is a length of time, and Int is needed"),
        ("data Ev { at: Time, due: Time?, n: Int }\n\nget /x public -> Int\n  count Ev where at > 1 day", "cannot compare Time with a length of time"),
        ("data Ev { at: Time, due: Time?, n: Int }\n\nget /x public -> Time\n  now + 999999999999999 days", "too long"),
        ("data Ev { at: Time = 7 days }", "expected"),
        ("data Ev { at: Time = now + 7 }", "does not fit Time"),
        ("data Ev { at: Time = (now + 7 days + 2 days) }", "does not fit Time"),
        ("data Ev { at: Time = (2 * 7 days) }", "does not fit Time"),
        ("data Ev { at: Time = (false + 3 days) }", "does not fit Time"),
        ("data Ev { at: Time = (now * 3 days) }", "does not fit Time"),
        ("data Ev { at: Time = now + 999999999 days }", "out of the field's range"),
        ("data Ev { n: Int = now + 7 days }", "does not fit Int"),
        ("post /x(u?: User) public\n  change u(name: \"a\")", "u may be none; first check"),
        ("post /x(u?: User) public\n  remove u", "only records can be removed"),
        ("get /x(a?: Int) public -> Int\n  count Job where a > \"b\"", "Int is needed here"),
        ("get /x(a?: Bool) public -> Int\n  count Job where a > true", "has no order"),
        ("get /x(a?: Int) public -> Bool\n  a > 1", "has no order"),
        ("data Opt { user: User, boss: User?, note: Text? }\n\npost /x/{opt}(u?: User) public -> Text\n  need u != none and u.email != none else missing\n  u.email", "never none"),
        ("data Opt { user: User, boss: User?, note: Text? }\n\npost /x/{opt} public -> Text\n  need opt.note != none else missing\n  for u in User\n    change opt(note: none)\n  opt.note", "promises Text"),
        ("data Opt { user: User, boss: User?, note: Text? }\n\npost /x/{opt}(u?: User) public\n  need u != none else missing\n  u = opt.boss", "already has a value"),
        ("data Opt { user: User, boss: User?, note: Text? }\n\npost /x/{opt} public\n  u = opt.boss\n  need u != none else missing\n  u = opt.boss\n  change u(name: \"a\")", "u may be none"),
        ("data Ev { at: Time, n: Int, k: Int?, kind: Choice(a, b), on: Bool, word: Text }\n\nget /x/{ev} public -> Int\n  ev.n / 0", "divides by zero"),
        ("data Ev { at: Time, n: Int, k: Int?, kind: Choice(a, b), on: Bool, word: Text }\n\nget /x public -> Int\n  count Ev where n % 0 == 1", "divides by zero"),
        ("data Ev { at: Time, n: Int, k: Int?, kind: Choice(a, b), on: Bool, word: Text }\n\nget /x/{ev} public -> Int\n  ev.k / 2", "may be none"),
        ("data Ev { at: Time, n: Int, k: Int?, kind: Choice(a, b), on: Bool, word: Text }\n\nget /x/{ev} public -> Text\n  ev.word + ev.k", "may be none"),
        ("data Ev { at: Time, n: Int, k: Int?, kind: Choice(a, b), on: Bool, word: Text }\n\nget /x/{ev} public -> Text\n  ev.word + ev.on", "this is Bool, and Text is needed"),
        ("data Ev { at: Time, n: Int, k: Int?, kind: Choice(a, b), on: Bool, word: Text }\n\nget /x/{ev} public -> Text\n  ev.word + ev.at", "this is Time, and Text is needed"),
        ("data Ev { at: Time, n: Int, k: Int?, kind: Choice(a, b), on: Bool, word: Text }\n\nget /x/{ev} public -> Text\n  ev.kind + ev.n", "this is Choice(a, b), and Int is needed"),
        ("data Ev { at: Time, n: Int, k: Int?, kind: Choice(a, b), on: Bool, word: Text }\n\nget /x/{ev} public -> Text\n  ev.word - ev.word", "this is Text, and Int is needed"),
        ("data Ev { at: Time, n: Int, k: Int?, kind: Choice(a, b), on: Bool, word: Text }\n\npost /x(p: User.password) public -> Text\n  \"a\" + p", "a Secret can only"),
        ("data Ev { at: Time, n: Int, k: Int?, kind: Choice(a, b), on: Bool, word: Text }\n\nget /x public -> Int\n  count User where name + password == \"a\"", "a Secret can only"),
        ("data Ev { at: Time, n: Int, k: Int?, kind: Choice(a, b), on: Bool, word: Text }\n\nget /x/{ev} public -> Time\n  ev.at + 1 day / 2", "cannot be divided"),
        ("data Ev { at: Time, n: Int, k: Int?, kind: Choice(a, b), on: Bool, word: Text }\n\nget /x/{ev} public -> Int\n  ev.kind.length", "has no fields"),
        ("data Ev { at: Time, n: Int, k: Int?, kind: Choice(a, b), on: Bool, word: Text }\n\nget /x public -> Int\n  count Ev where at + 1 > now", "how much is this"),
        ("data Ev { at: Time, n: Int, k: Int?, kind: Choice(a, b), on: Bool, word: Text }\n\nget /x public -> Int\n  count Ev where n * 1 day > 2 days", "cannot be compared"),
        ("data Ev { at: Time, n: Int, k: Int?, kind: Choice(a, b), on: Bool, word: Text }\n\nget /x public -> Int\n  count Ev where n + 1 == \"a\"", "Int is needed here"),
        ("data Ev { at: Time, n: Int, k: Int?, kind: Choice(a, b), on: Bool, word: Text }\n\nget /x public -> Int\n  count Ev where n + 1 == none", "never none"),
        ("data Ev { at: Time, n: Int, k: Int?, kind: Choice(a, b), on: Bool, word: Text }\n\nget /x public -> Int\n  count Ev where (n > 1) == on", "result of another comparison"),
        ("data Ev { n: Int, k: Int?, word: Text }\n\nget /x public -> Int\n  count Ev where k * 1 day == none", "a length of time cannot be compared"),
        ("data Ev { n: Int, k: Int?, word: Text }\n\nget /x(a?: Int) public -> Int\n  count Ev where a * 1 day == none", "cannot be compared"),
        ("data Ev { n: Int, k: Int?, word: Text }\n\nget /x(a?: Int) public -> Int\n  a + 1", "may be none"),
        ("data Ev { n: Int, k: Int?, word: Text }\n\nget /x(p?: User.password) public -> Int\n  count Ev where word + p == none", "a Secret can only"),
        ("data Ev { n: Int, k: Int?, word: Text }\n\nget /x public -> Int\n  count Ev where word == \"a\0\"", "U+0000"),
        ("use \"users.imp\"", "`use` goes at the beginning"),
        ("data Ev { at: Time, n: Int, k: Int?, kind: Choice(a, b), word: Text, pass: Secret, boss: User?, x: Int from word }", "this is Text, and Int is needed"),
        ("data Ev { at: Time, n: Int, k: Int?, kind: Choice(a, b), word: Text, pass: Secret, boss: User?, x: Int from nope }", "Ev has no field nope"),
        ("data Ev { at: Time, n: Int, k: Int?, kind: Choice(a, b), word: Text, pass: Secret, boss: User?, x: Int from boss.nope }", "User has no field nope"),
        ("data Ev { at: Time, n: Int, k: Int?, kind: Choice(a, b), word: Text, pass: Secret, boss: User?, x: Time from now }", "only knows the fields"),
        ("data Ev { at: Time, n: Int, k: Int?, kind: Choice(a, b), word: Text, pass: Secret, boss: User?, x: Int from me }", "Ev has no field me"),
        ("data Ev { at: Time, n: Int, k: Int?, kind: Choice(a, b), word: Text, pass: Secret, boss: User?, x: User from me.id }", "Ev has no field me"),
        ("data Ev { at: Time, n: Int, k: Int?, kind: Choice(a, b), word: Text, pass: Secret, boss: User?, x: Int from count Ev }", "only knows the fields"),
        ("data Ev { at: Time, n: Int, k: Int?, kind: Choice(a, b), word: Text, pass: Secret, boss: User?, x: Text from pass }", "a Secret can only"),
        ("data Ev { at: Time, n: Int, k: Int?, kind: Choice(a, b), word: Text, pass: Secret, boss: User?, x: Secret from pass }", "a Secret cannot be calculated"),
        ("data Ev { at: Time, n: Int, k: Int?, kind: Choice(a, b), word: Text, pass: Secret, boss: User?, x: Text from word + pass }", "Secret"),
        ("data Ev { at: Time, n: Int, k: Int?, kind: Choice(a, b), word: Text, pass: Secret, boss: User?, x: Int from boss.password.length }", "has no fields"),
        ("data Ev { at: Time, n: Int, k: Int?, kind: Choice(a, b), word: Text, pass: Secret, boss: User?, x: Int from n + x }", "cannot be calculated from itself"),
        ("data Ev { at: Time, n: Int, k: Int?, kind: Choice(a, b), word: Text, pass: Secret, boss: User?, x: Int was y from n }", "either was another field"),
        ("data Ev { at: Time, n: Int, k: Int?, kind: Choice(a, b), word: Text, pass: Secret, boss: User?, x: Int from n from k }", "calculated twice"),
        ("data Ev { at: Time, n: Int, k: Int?, kind: Choice(a, b), word: Text, pass: Secret, boss: User?, x: Choice(a, b) from \"c\" }", "is not an option"),
        ("data Ev { at: Time, n: Int, k: Int?, kind: Choice(a, b), word: Text, pass: Secret, boss: User?, x: Text from kind }", "this is Choice(a, b), and Text is needed"),
        ("data Ev { at: Time, n: Int, k: Int?, kind: Choice(a, b), word: Text, pass: Secret, boss: User?, x: Bool from n }", "this is Int, and Bool is needed"),
        ("data Ev { at: Time, n: Int, k: Int?, kind: Choice(a, b), word: Text, pass: Secret, boss: User?, x: Int from none }", "only knows the fields"),
        ("data Ev { at: Time, n: Int, k: Int?, kind: Choice(a, b), word: Text, pass: Secret, boss: User?, x: Int from n / 0 }", "divides by zero"),
        ("data Ev { at: Time, n: Int, k: Int?, kind: Choice(a, b), word: Text, pass: Secret, boss: User?, x: Int from boss }", "this is User, and Int is needed"),
        ("service t { a(x: Int from 2) }", "only the fields of a data"),
        ("data Ev { at: Time, n: Int, word: Text, xmin: Int }", "the database uses that name"),
        ("data Ev { at: Time, n: Int, word: Text, x: Bool from 1 day < 2 days }", "two lengths of time"),
        ("data Ev { at: Time, n: Int, word: Text, x: Bool from 1 < \"a\" }", "is needed here"),
        ("data Ev { at: Time, n: Int, word: Text, x: Int from n.length }", "Int has no fields"),
        ("data Ev { at: Time, n: Int, word: Text, x: Bool from now < at }", "only knows the fields"),
        ("data Old was Post { a: Int }", "still declared"),
        ("data New { a: Int, b: Int was a }", "still declared"),
        ("data New { a: Int was id }", "still declared"),
        ("data New { a: Int was c, b: Int was c }", "two things say"),
        ("data A1 was Gone { a: Int }\ndata A2 was Gone { a: Int }", "two things say"),
        ("data New { a: Int was b was c }", "one name before"),
        ("data New { a: Int = 1 = 2 }", "two default values"),
        ("data New { a: Int, unique () }", "unique needs"),
        ("data New { a: Int, unique (a, a) }", "given twice"),
        ("data New { a: Int unique, unique (a) }", "already unique"),
        ("data New { a: Int, b: Int, unique (a, b), unique (a, b) }", "already unique"),
        ("data Post_pkey { a: Int }", "cannot end in"),
        ("data Post_author_idx1 { a: Int }", "cannot end in"),
        ("data New was post { a: Int }", "a data name"),
        ("service z { a(x: Text was y) }", "only data remembers"),
        ("get /x(page: Int) public -> [Post]\n  Post, 5 per page", "within 1..1000000"),
        ("get /x(page: Int(0..9)) public -> [Post]\n  Post, 5 per page", "within 1..1000000"),
        ("get /x public -> [Post]\n  page = 0 - 1\n  Post, 5 per page", "must be a parameter"),
        ("get /x(page = 2) public -> [Post]\n  Post, 5 per page", "already starts at 1"),
        ("get /x public -> Bool\n  any User, newest first", "changes nothing"),
        ("get /x public -> User\n  one User, 1 per page else missing", "only a list has pages"),
        ("data C { a: Bool, x when y, y when z, z when y }", "y needs itself"),
        ("data C { a: Bool, x when a, x when a }", "C already has x"),
        ("data C { a: Bool, a when a }", "C already has a"),
        ("data C { a: Bool, me when a }", "always who is asking"),
        ("data C { a: Int, x when a }", "a condition is a yes or no, and this is Int"),
        ("data C { a: Int, x when b == 1 }", "C has no field b"),
        ("data C { a: Int, x when a + 1 == 2 }", "does not calculate"),
        ("data C { at: Time, x when at > now - 1 day }", "does not calculate"),
        ("data C { u: User, x when u.name == \"a\" }", "the fields of its own C"),
        ("data C { a: Int, x when count User == a }", "the fields of its own C"),
        ("data C { a: Int?, x when a > 1 }", "has no order"),
        ("data C { a: Int, b: Bool, x when (a == 1) == b }", "not the result of another comparison"),
        ("data C { a: Bool, b: Bool, x when a }\n\nget /x public -> Int\n  count C where b == (x and b)", "not the result of another comparison"),
        ("data C { a: Bool?, x when a }", "this is Bool?"),
        ("data C { a: Bool, was when a }", "cannot be called was"),
        ("data C { a: Bool, b: Int, from when a }", "cannot be called from"),
        ("data C { x when true }\n\nget /x(c?: C) public -> Bool\n  c.x", "may be none"),
        ("data C { a: Bool, x0 when a and a and a, x1 when x0 and x0 and x0, x2 when x1 and x1 and x1, x3 when x2 and x2 and x2, x4 when x3 and x3 and x3, x5 when x4 and x4 and x4 }", "this is too long"),
        ("data C { p: Secret, x when p == \"a\" }", "Secret cannot be compared"),
        ("data C { a: Bool, x when a }\n\npost /x/{c} public\n  change c(x: true)", "x is a condition of C, not a field"),
        ("data C { a: Bool, x when a, b: Bool from x }", "x is a condition of C, not a field"),
        ("data C { a: Bool, x when a, unique (x) }", "x is a condition of C, not a field"),
        ("data C { a: Bool, x when a }\n\nget /x(page) public -> [C]\n  C, x first, 5 per page", "x is a condition of C, not a field"),
        ("data C { a: Bool, x when a }\n\nget /x(x: Bool) public -> Int\n  count C where x", "write the condition as .x"),
        ("data C { a: Bool, x when a }\ndata E { c: C? }\n\nget /x/{e} public -> Bool\n  e.c.x", "may be none"),
        ("data C { n: Text?, x when n != none }\n\npost /x/{c} public\n  need c.x else missing\n  change c(n: none)\n  later mail.send(to: c.n)", "may be none"),
        ("data C { n: Text?, x when n != none }\n\npost /x/{c} public\n  if not c.x\n    later mail.send(to: c.n)", "may be none"),
        ("get /x(page) public -> [Post]\n  Post, pinned first, 5 per page", "Post has no field pinned"),
        ("get /x(page) public -> [Post]\n  Post, title first, 5 per page", "only a Bool can go first, and title is Text"),
        ("get /x(page) public -> [Post]\n  Post, created first, 5 per page", "only a Bool can go first, and created is Time"),
        ("data Opt { a: Bool? }\n\nget /x(page) public -> [Opt]\n  Opt, a first, 5 per page", "a may be none"),
        ("get /x(page) public -> [Post]\n  Post, public_ first, newest first, public_ first, 5 per page", "order is given twice"),
        ("data Two { a: Bool, b: Bool }\n\nget /x(page) public -> [Two]\n  Two, a first, b first, 5 per page", "only one field can go first, and a already does"),
        ("get /x(page) public -> [Comment]\n  Comment, post.public_ first, 5 per page", "only a field of Comment itself"),
        ("get /x(page) public -> [Post]\n  Post, .public_ first, 5 per page", "only a field of Post itself"),
        ("get /x public -> Int\n  count Post, public_ first", "changes nothing"),
        ("get /x public -> Int\n  count Post where any User, public_ first", "changes nothing"),
        ("get /x public -> Post\n  one Post where (any User, public_ first) else missing", "changes nothing"),
        ("get /x public -> Post\n  one Post where any User, 5 per page else missing", "only a list has pages"),
        ("post /x(page) public\n  later mail.ask(to: \"a\") as r\n    page = 0\n    for p in Post, 5 per page\n      change p(title: r.word)\n  else\n    add User(name: \"a\", email: \"a\", password: \"12345678\")", "page already has a value"),
        ("get /x public -> Bool\n  any Post, public_ first", "changes nothing"),
        ("post /x public\n  remove Post where title == \"a\", public_ first", "and nothing else"),
    ] {
        let got = error(route);
        assert!(got.contains(wanted), "wanted {wanted:?}, got {got:?} for:\n{route}");
    }
}

#[test]
fn footprint_is_exact() {
    let t = traces(
        "patch /posts/{post}(title?) by post.author -> Post
  change post

get /count public -> Int
  count Post where public_

get /posts(page) public -> [Post]
  Post, 5 per page

delete /posts/{post} by post.author
  remove post

get /comments(page) public -> [Comment]
  Comment, 5 per page",
    );
    assert_eq!(t[0], "PATCH /posts/{post}  (by post.author)\n  reads    Post, User.id, sessions\n  writes   Post.title\n  affects  GET /posts\n");
    assert_eq!(t[1], "GET /count  (public)\n  reads    Post.id, Post.public_\n");
    // Removing a post also removes its comments.
    assert_eq!(t[3], "DELETE /posts/{post}  (by post.author)\n  reads    Post, User.id, sessions\n  writes   Comment, Post\n  affects  GET /comments, GET /count, GET /posts\n");
}

#[test]
fn only_writers_open_a_transaction_and_lock() {
    let src = format!("{BASE}\nget /a/{{post}} public -> Post\n  post\n\npatch /b/{{post}}(title?) public -> Post\n  change post\n");
    let Ok(out) = build(&src) else { panic!("should compile") };
    let (a, b) = out.rust.split_once("/// PATCH").unwrap_or_else(|| panic!("two routes expected"));
    assert!(a.contains("pool.acquire()") && a.contains("\"Post\")?, false)"));
    assert!(b.contains("begin(&pool, false)") && b.contains("\"Post\")?, true)") && b.contains("finish(tx"));
}

#[test]
fn isolation_covers_both_sides_of_a_decision() {
    let t = traces(
        "post /jobs public -> Job
  need (count Job where state == \"open\") < 3 else conflict \"too many\"
  add Job()

post /jobs/{job}/shut public
  change job(state: \"shut\")

patch /users/{user}(name) public -> User
  change user",
    );
    let isolated: Vec<bool> = t.iter().map(|f| f.contains("isolated yes")).collect();
    // The second one decides nothing, but changes what the first one counts.
    assert_eq!(isolated, [true, true, false]);
}

#[test]
fn minus_and_negative_numbers() {
    let src = format!("{BASE}\npost /x/{{job}} public\n  change job(tries: job.tries-1 * -2)\n");
    let Ok(out) = build(&src) else { panic!("should compile") };
    assert!(out.rust.contains("minus(v_job.f_tries.clone(), times(1i64, -2i64)?)?"));
}

fn rust(src: &str) -> String {
    match build(&format!("{BASE}\n{src}\n")) {
        Ok(o) => o.rust,
        Err(d) => panic!("{:?}: {}", d.pos, d.msg),
    }
}

#[test]
fn an_optional_secret_is_hashed_too() {
    let out = rust("data Opt { p: Secret? }\n\npost /a(p) public -> Opt\n  add Opt(p)\n\npost /b/{opt}(p?) public\n  change opt\n\npost /c/{opt}(p: Opt.p) public\n  change opt(p)");
    assert_eq!(out.matches("Some(x) => Some(hash_secret(x).await?)").count(), 3);
}

#[test]
fn none_has_a_type() {
    let out = rust("post /x/{post} public\n  change post(note: none)");
    assert!(out.contains(".bind(None::<String>)"));
}

#[test]
fn one_respects_the_order() {
    let out = rust("get /a public -> Post\n  one Post, newest first else missing\n\nget /b public -> Post\n  one Post, oldest first else missing");
    assert!(out.contains("ORDER BY id DESC LIMIT 1") && out.contains("ORDER BY id LIMIT 1"));
}

#[test]
fn a_yes_can_go_first() {
    let src = "get /a(page) public -> [Post]
  Post, public_ first, newest first, 5 per page

get /b(page) public -> [Post]
  Post, 5 per page, oldest first, public_ first

get /c public -> Post
  one Post where title == \"a\", public_ first else missing

get /d(page, public_: Bool) public -> [Post]
  Post where author.name == \"a\", public_ first, 5 per page

post /e public
  for p in Post, public_ first
    change p(title: \"x\")

patch /f/{post}(public_) public -> Post
  change post
";
    let out = rust(src);
    for sql in [
        r#"ORDER BY \"public_\" DESC, id DESC LIMIT 5 OFFSET $1"#,
        r#"ORDER BY \"public_\" DESC, id LIMIT 5 OFFSET $1"#,
        r#"ORDER BY \"public_\" DESC, id LIMIT 1""#,
        r#"ORDER BY \"Post\".\"public_\" DESC, \"Post\".id LIMIT 5 OFFSET $2"#,
        r#"ORDER BY \"public_\" DESC, id FOR UPDATE"#,
    ] {
        assert!(out.contains(sql), "{sql}\n{out}");
    }
    let t = traces(src);
    assert!(t[0].contains("reads    Post\n"), "{}", t[0]);
    assert!(t[5].contains("affects  GET /a, GET /b, GET /c, GET /d\n"), "{}", t[5]);
}

const CONDITIONS: &str = "data Bill {
  author: User, state: Choice(open, paid) = \"open\", receipt: Text?, due: Time?, when: Bool = false private
  pending when state == \"open\"
  payable when pending and receipt != none
  late when due != none and due < now
  fine when not late
}
data Line { bill: Bill, other: Bill? }
";

#[test]
fn a_condition_is_what_it_says() {
    let src = format!("{CONDITIONS}
get /a/{{bill}} public -> Text
  need bill.payable else missing
  bill.receipt

get /b(page) public -> [Bill]
  Bill where payable and fine, 5 per page

get /c/{{line}} public -> Bool
  line.bill.payable

get /d public -> Int
  count Line where not other.fine or bill.pending
");
    let out = rust(&src);
    for code in [
        r#"if !(((v_bill.f_state.clone() == "open".to_string()) && (v_bill.f_receipt.clone() != None::<String>)))"#,
        "let out = given(v_bill.f_receipt.clone())?;",
        r#"WHERE (((\"state\" = $1) AND (\"receipt\" IS NOT NULL)) AND (NOT COALESCE(((\"due\" IS NOT NULL) AND (\"due\" < $2)), false)))"#,
        "let out = { let v_it = load::<Bill>(&mut *c, v_line.f_bill.clone(), false).await?; ((v_it.f_state",
        // Without a record nothing is so, and the `not` of the condition does not change it.
        r#"((NOT ((\"Line\".\"other\" IS NOT NULL) AND (NOT COALESCE("#,
    ] {
        assert!(out.contains(code), "{code}\n{out}");
    }
    let t = traces(&src);
    assert!(t[1].contains("reads    Bill\n"), "{}", t[1]);
    assert!(t[3].contains("reads    Bill.due, Bill.state, Line.bill, Line.id, Line.other\n"), "{}", t[3]);
    // It is not something the database keeps, nor part of an answer.
    assert!(!out.contains(r#""payable""#) && !out.contains("f_payable"));
}

#[test]
fn a_condition_is_a_yes_or_no_like_any_other() {
    let out = rust("data C { a: Int?, b: Bool?, w: Bool, ok when a != none and a > 0, sure when b != none and not b, same when ok == w }
get /a public -> Int
  count C where ok == false

get /b(x?: Bool) public -> Int
  count C where w != ok or ok == x

get /c public -> Int
  count C where sure

get /d public -> Int
  count C where not same
");
    for sql in [
        r#"WHERE (COALESCE(((\"a\" IS NOT NULL) AND (\"a\" > $1)), false) = $2)"#,
        r#"(\"w\" <> COALESCE("#,
        r#"false) IS NOT DISTINCT FROM $3)"#,
        r#"WHERE ((\"b\" IS NOT NULL) AND (NOT (\"b\" IS NOT DISTINCT FROM $1)))"#,
    ] {
        assert!(out.contains(sql), "{sql}\n{out}");
    }
}

#[test]
fn a_field_can_be_called_when() {
    let out = rust("data D { private: Bool, a: Int was when private }
data E { when: Int, a: Int from when private, b: Bool private when2 when a > 1 }
data F { a: Int was when }
get /d/{d} public -> D
  d
");
    assert!(out.contains(r#"name: "a".into(), was: Some("when".into())"#));
    assert!(out.contains(r#"json!({"id": self.id, "created": self.created, "private": self.f_private})"#), "{out}");
}

#[test]
fn a_condition_is_checked_again_after_an_answer() {
    let out = rust(&format!("{CONDITIONS}
post /a/{{bill}} public
  later mail.ask(to: \"a\") as r
    if bill.pending
      change bill(state: \"paid\", receipt: r.word)
  else
    change bill(receipt: none)
"));
    assert!(out.contains(r#"let mut v_bill = load::<Bill>(&mut *c, captured(state, "bill")?, false).await?;"#) || out.contains(r#"captured(state, "bill")?, true)"#), "{out}");
    assert!(out.contains(r#"if (v_bill.f_state.clone() == "open".to_string()) {"#), "{out}");
}

#[test]
fn what_follows_a_question_in_a_where_is_for_the_query() {
    let out = rust("get /a public -> Post
  one Post where any User, public_ first else missing

get /b(page) public -> [Post]
  Post where id > count User where name == \"a\", 5 per page, public_ first, newest first

get /c(page) public -> [Post]
  Post where public_ and any User where any Job, newest first, 6 per page

get /d public -> Post
  one Post where author == one User where any Job, newest first else missing, public_ first else missing
");
    for sql in [
        r#"ORDER BY \"public_\" DESC, id LIMIT 1""#,
        r#"ORDER BY \"public_\" DESC, id DESC LIMIT 5 OFFSET $2"#,
        r#"ORDER BY id DESC LIMIT 6 OFFSET $2"#,
        r#"FROM \"User\" WHERE $1 ORDER BY id DESC LIMIT 1""#,
    ] {
        assert!(out.contains(sql), "{sql}\n{out}");
    }
}

#[test]
fn the_page_waits_for_the_answer() {
    let out = rust("post /x(page) public
  later mail.ask(to: \"a\") as r
    later mail.ask(to: r.word) as s
      for p in Post, public_ first, 5 per page
        change p(title: s.word)
    else
      remove Post where title == \"a\"
  else
    remove Post where title == \"b\"
");
    assert_eq!(out.matches(r#"let mut v_page: i64 = captured(state, "page")?;"#).count(), 2);
}

#[test]
fn newest_and_oldest_are_always_the_creation() {
    let src = "data Odd { newest: Bool, oldest: Text, first: Bool }\n\nget /a(page) public -> [Odd]\n  Odd, newest first, 5 per page\n\nget /b(page) public -> [Odd]\n  Odd where newest, oldest first, 6 per page\n\nget /c(page) public -> [Odd]\n  Odd, first first, 7 per page";
    let out = rust(src);
    assert!(out.contains("ORDER BY id DESC LIMIT 5") && out.contains("ORDER BY id LIMIT 6"));
    assert!(out.contains(r#"ORDER BY \"first\" DESC, id LIMIT 7"#));
}

#[test]
fn reads_of_several_queries_share_a_snapshot() {
    let one = rust("get /a(page) public -> [Post]\n  Post, 5 per page");
    assert!(one.contains("pool.acquire()") && !one.contains("snapshot(&pool)"));
    for several in [
        "get /a/{post} by post.author -> Post\n  one Post where id == post.id else missing",
        "get /a(page) public -> [Post with author]\n  Post, 5 per page",
        "get /a by User -> User\n  me",
    ] {
        assert!(rust(several).contains("snapshot(&pool)"), "{several}");
    }
}

#[test]
fn footprint_includes_who_is_asking() {
    let t = traces(
        "get /me by User -> User
  me

get /name by User -> Text
  me.name

get /mine by User -> Int
  count Post where author == me

patch /me(name) by User -> User
  change me

post /logout by User
  logout",
    );
    assert_eq!(t[0], "GET /me  (by User)\n  reads    User, sessions\n");
    assert_eq!(t[1], "GET /name  (by User)\n  reads    User.id, User.name, sessions\n");
    assert_eq!(t[2], "GET /mine  (by User)\n  reads    Post.author, Post.id, User.id, sessions\n");
    // Changing a name does not affect a route that only asks who it is.
    assert!(t[3].contains("affects  GET /me, GET /name\n"), "{}", t[3]);
    assert!(!t[4].contains("affects"), "{}", t[4]);
}

#[test]
fn cascades_follow_borrowed_types() {
    let t = traces("data Note { owner: Post.author cascade }\n\ndelete /x/{user} public\n  remove user\n\nget /notes public -> Int\n  count Note");
    assert!(t[0].contains("writes   Note, User\n  affects  GET /notes\n"), "{}", t[0]);
}

#[test]
fn a_continuation_is_named_by_what_it_does() {
    let keys = |src: &str| -> Vec<String> {
        rust(src).lines().filter_map(|l| l.trim().strip_prefix("\"mail.ask ")?.split_once('"').map(|(k, _)| k.to_string())).collect()
    };
    let ask = |n: i64| format!("  later mail.ask(to: \"a\") as r\n    change job(tries: {n})\n  else\n    change job(tries: 0)\n");
    let before = keys(&format!("post /x/{{job}} public\n{}", ask(1)));
    // Another call written first, and another route: the old one keeps its name.
    let after = keys(&format!("post /new/{{job}} public\n  change job(tries: 5)\n\npost /x/{{job}} public\n{}{}", ask(2), ask(1)));
    assert_eq!((before.len(), after.len()), (1, 2));
    assert!(after.contains(&before[0]) && after[0] != after[1]);
    // The same twice is one name, and changing what it does changes it.
    assert_eq!(keys(&format!("post /x/{{job}} public\n{}{}", ask(1), ask(1))), before);
    assert_ne!(keys(&format!("post /x/{{job}} public\n{}", ask(3))), before);
}

#[test]
fn an_answer_and_a_variable_never_share_a_name() {
    let out = rust("post /x/{user}(r_word: Text) public\n  later mail.ask(to: \"a\") as r\n    change user(name: r_word, email: r.word)\n  else\n    change user(name: \"n\")");
    assert!(out.contains(".bind(v_r_word.clone()).bind(a_word.clone())"));
}

#[test]
fn the_examples_of_the_spec_are_true() {
    let blocks: Vec<&str> = include_str!("../SPEC.md").split("```imprint\n").skip(1).filter_map(|b| b.split("```").next()).collect();
    assert!(blocks.len() > 10);
    for b in &blocks {
        // The first block declares the data the others use.
        let src = if b.lines().any(|l| l.starts_with("data ")) { b.to_string() } else { format!("{}\n{b}", blocks[0]) };
        let wanted = b.lines().find_map(|l| l.strip_prefix("# error: "));
        match (build(&src), wanted) {
            (Ok(_), None) => {}
            (Ok(_), Some(w)) => panic!("this should fail with {w:?}:\n{b}"),
            (Err(d), Some(w)) => assert!(d.msg.contains(w), "wanted {w:?}, got {:?} for:\n{b}", d.msg),
            (Err(d), None) => panic!("{}, in:\n{b}", d.msg),
        }
    }
}

#[test]
fn every_server_answers_whether_it_works() {
    let ours = ".route(\"/health\", routing::get(health))";
    assert!(rust("post /health public\n  remove Post where title == \"x\"").contains(ours));
    // A program that has its own keeps it.
    assert!(!rust("get /health public -> Bool\n  true").contains(ours));
}

#[test]
fn the_quick_start_of_the_readme_compiles() {
    let program = include_str!("../README.md").split("```imprint\n").nth(1).and_then(|b| b.split("```").next()).unwrap();
    if let Err(d) = build(program) {
        panic!("line {}: {}", d.pos.line, d.msg);
    }
}

#[test]
fn queries_inside_queries_go_first() {
    let out = rust("get /a/{comment} public -> Text\n  comment.post.author.name\n\nget /b/{comment} public -> User\n  u = comment.post.author\n  u\n\nget /c(page: Int(1..50) = 2) public -> [Post]\n  Post, 5 per page");
    assert_eq!(out.matches("({ let id = load::<Post>(&mut *c, v_comment.f_post.clone(), false).await?.f_author.clone(); load::<User>(&mut *c, id, false).await? })").count(), 2);
}

#[test]
fn records_are_read_by_the_names_of_their_fields() {
    let out = rust("data New was Older { a: Int was z = 3, was: Text }\n\npost /a(a, was) public -> New\n  add New(a, was)\n\nget /b(page) public -> [New]\n  New, 5 per page");
    assert!(!out.contains("SELECT *") && !out.contains("RETURNING *"));
    assert!(out.contains(r#"SELECT id, created, \"a\", \"was\" FROM"#));
    assert!(out.contains(r#"Table { name: "New".into(), was: Some("Older".into())"#));
    assert!(out.contains(r#"Column { name: "a".into(), was: Some("z".into()), kind: Kind::Int("#));
}

#[test]
fn a_where_follows_references() {
    let src = "data Extra { post: Post, editor: User?, other: Comment? }

get /a(page) by User -> [Comment]
  Comment where post.author == me and post.author.name != \"x\" and post.title has \"t\", newest first, 5 per page

get /b public -> Int
  count Extra where not editor.name == \"x\" or other.post.title == \"t\"

post /c/{user} public
  for x in Extra where post.author == user
    change x(editor: none)

post /d/{user} public
  remove Comment where .post.author == user

patch /e/{post}(title) public -> Post
  change post

patch /f/{user}(name) public -> User
  change user

patch /g/{user}(email) public -> User
  change user
";
    let out = rust(src);
    for sql in [
        // Each reference is followed once, however many times it is used.
        r#"SELECT \"Comment\".id, \"Comment\".created, \"Comment\".\"body\", \"Comment\".\"post\" FROM \"Comment\" JOIN \"Post\" j1 ON j1.id = \"Comment\".\"post\" JOIN \"User\" j2 ON j2.id = j1.\"author\" WHERE (((j1.\"author\" = $1) AND (j2.\"name\" <> $2)) AND (position(lower($3) in lower(j1.\"title\")) > 0)) ORDER BY \"Comment\".id DESC LIMIT 5 OFFSET $4"#,
        r#"LEFT JOIN \"User\" j1 ON j1.id = \"Extra\".\"editor\" LEFT JOIN \"Comment\" j2 ON j2.id = \"Extra\".\"other\" LEFT JOIN \"Post\" j3 ON j3.id = j2.\"post\""#,
        r#"(NOT (j1.id IS NOT NULL AND (j1.\"name\" = $1)))"#,
        r#"FOR UPDATE OF \"Extra\""#,
        r#"DELETE FROM \"Comment\" WHERE id IN (SELECT \"Comment\".id FROM \"Comment\" JOIN \"Post\" j1"#,
    ] {
        assert!(out.contains(sql), "{sql}\n{out}");
    }
    let t = traces(src);
    assert!(t[0].contains("reads    Comment, Post.author, Post.title, User.id, User.name, sessions\n"), "{}", t[0]);
    // What decides is in other data, so whoever changes it runs alone too.
    assert!(t[3].contains("isolated yes"), "{}", t[3]);
    assert!(t[4].contains("affects  GET /a") && t[4].contains("isolated yes"), "{}", t[4]);
    assert!(t[5].contains("affects  GET /a, GET /b\n"), "{}", t[5]);
    assert!(!t[6].contains("affects"), "{}", t[6]);
}

#[test]
fn what_was_checked_can_be_used() {
    let out = rust("data Opt { user: User, boss: User?, note: Text?, due: Time?, on: Time }

post /a/{opt}(text?: Text) public
  if opt.note == none
    later mail.send(to: \"none\")
  else
    later mail.send(to: opt.note)
  need text != none and opt.boss != none else missing
  later mail.send(to: text)
  if opt.boss.name == text and not (opt.due == none or opt.due < now)
    later mail.send(to: opt.boss.email)
  b = opt.boss
  change b(name: \"x\")

get /b/{opt} public -> User
  need opt.boss != none else missing
  opt.boss

get /c public -> Int
  count Opt where boss == user or not (due < on or note has \"a\") and due < now

post /d(user, boss?, on) public -> Opt
  add Opt(user, boss, on)

get /e(boss?, page) public -> [Opt]
  Opt where boss == none or .boss == boss, 5 per page
");
    for code in [
        "given(v_opt.f_note.clone())?",
        "let mut v_b = { let id = v_opt.f_boss.clone(); load_some::<User>(&mut *c, id, true).await? };",
        "let out = load::<User>(&mut *c, given(v_opt.f_boss.clone())?, false).await?;",
        r#"WHERE ((\"boss\" IS NOT DISTINCT FROM \"user\") OR ((NOT COALESCE(((\"due\" < \"on\") OR (position(lower($1) in lower(\"note\")) > 0)), false)) AND (\"due\" < $2)))"#,
        "let mut v_boss = load_some::<User>(&mut *c, v_boss, false).await?;",
    ] {
        assert!(out.contains(code), "{code}\n{out}");
    }
}

#[test]
fn an_optional_record_is_a_record() {
    let out = rust("data Opt { boss: User?, note: Text?, n: Int = 0 }

post /a(u?: User) public
  need u != none else missing
  for x in Job
    change u(name: \"a\")
  remove u

get /b/{opt} public -> Text
  u = opt.boss
  need u != none and opt.note != none else missing
  if u == opt.boss
    u = opt.boss
  opt.note

get /c(n?: Int, text?: Text) public -> Int
  count Opt where not n > 1 and not (text has \"a\" or .n > n)

post /d/{opt}(boss?: User, note?) public
  later mail.ask(to: \"a\") as r
    change opt
    if boss != none
      change boss(name: r.word)
  else
    change opt(boss: none)

post /e/{opt}(x?: Text) public -> Text
  need x != none and opt.note != none and (change opt(n: 1)).id > 0 else missing
  for u in User
    later mail.ask(to: x) as r
      change opt(note: none)
    else
      change opt(note: \"x\")
  x
");
    for code in [
        "let mut v_u = load_some::<User>(&mut *c, v_u, true).await?;",
        ".bind(given(v_u.clone())?.id).fetch_one(&mut *c).await?)?; v_u = Some(new.clone()); new }",
        ".bind(given(v_u.clone())?.id).execute(",
        "match (v_n.clone(), Some(1i64)) { (Some(l), Some(r)) => l.clone() > r.clone(), _ => false }",
        r#"WHERE ((NOT $1) AND (NOT COALESCE(($2 OR (\"n\" > $3)), false)))"#,
        "\"boss\": v_boss.as_ref().map(|x| x.id), \"note\": v_note.clone(), ",
        "let mut v_boss = load_some::<User>(&mut *c, captured(state, \"boss\")?, true).await?;",
        ".bind(v_boss.as_ref().map(|x| x.id)).bind(v_note.clone())",
    ] {
        assert!(out.contains(code), "{code}\n{out}");
    }
}

#[test]
fn a_route_has_one_now() {
    let src = "data Ev { days: Int = 7
  hours: Int = 1, at: Time = now - 90 minutes, due: Time? }

post /a(from: Time = now, wait: Int) by User -> Ev
  long = 2 days - wait * 1 minute
  later mail.ask(to: \"a\") as r
    add Ev(due: now + long)
  else
    later mail.send(to: \"moment\")
  add Ev(due: from + long)

get /b(page) public -> [Ev]
  Ev where due > 1 day + now, 5 per page

get /c public -> Text
  \"moment\"
";
    let out = rust(src);
    // The route, what follows its answer and the list; not the one that only says the word.
    assert_eq!(out.matches("let moment = this_moment();").count(), 3, "{out}");
    assert!(!out.contains("Utc::now"));
    for code in [
        "let mut v_long = minus(172800i64, times(v_wait.clone(), 60i64)?)?;",
        "let v_from = v_from.unwrap_or_else(|| moment);",
        ".bind(Some(shift(moment, v_long.clone())?)).bind((moment + chrono::Duration::seconds(-5400)))",
        "let mut v_long: i64 = captured(state, \"long\")?;",
        "default: Some(\"(now() + interval '-5400 seconds')\".into())",
        ".bind(Some({ let by = 86400i64; shift(moment, by)? }))",
    ] {
        assert!(out.contains(code), "{code}\n{out}");
    }
}

#[test]
fn what_is_written_first_happens_first() {
    let out = rust("data Ev { n: Int, at: Time, due: Time? = now + 1 day }

post /a/{ev} public -> Time
  ev.n * 1 day + (change ev(n: 10)).at

post /b(n, at, due?) public -> Ev
  add Ev(n, at, due)

post /c(n, at) public -> Ev
  add Ev(n, at, due: none)
");
    for code in [
        "{ let by = times(v_ev.f_n.clone(), 86400i64)?; shift({ v_ev = ",
        ".bind(Some(v_due.clone().unwrap_or_else(|| (moment + chrono::Duration::seconds(86400)))))",
        ".bind(None::<chrono::DateTime<chrono::Utc>>)",
    ] {
        assert!(out.contains(code), "{code}\n{out}");
    }
}

#[test]
fn a_where_calculates_like_a_route() {
    let src = "data Ev { at: Time, n: Int, k: Int?, word: Text, length: Int, boss: User? }

get /a/{ev}(x: Int) public -> Text
  \"n \" + ev.n / x + ev.word.length % 2 + ev.length

get /b(x: Int, k?: Int) public -> Int
  count Ev where .n * 2 / .k - x > 1 / x and at + n * 1 day < now and not word + 1 has boss.name

get /c public -> Int
  count Ev where boss.name.length + k == length
";
    let out = rust(src);
    for code in [
        r#"joined(format!("{}{}", joined(format!("{}{}", joined(format!("{}{}", "n ".to_string(), over(v_ev.f_n.clone(), v_x.clone())?))?, rest((v_ev.f_word.clone().chars().count() as i64), 2i64)?))?, v_ev.f_length.clone()))?"#,
        r#"div((\"Ev\".\"n\"::numeric * (2)::numeric)::numeric, NULLIF(\"Ev\".\"k\"::numeric, 0))::numeric - $1::numeric) > $2)"#,
        r#"((extract(epoch from \"Ev\".\"at\") + (\"Ev\".\"n\"::numeric * (86400)::numeric)::numeric) < extract(epoch from $3))"#,
        r#"(NOT (j1.id IS NOT NULL AND "#,
        r#"(j1.id IS NOT NULL AND ((char_length(j1.\"name\")::numeric + \"Ev\".\"k\"::numeric) IS NOT DISTINCT FROM \"Ev\".\"length\"))"#,
    ] {
        assert!(out.contains(code), "{code}\n{out}");
    }
    assert!(traces(src)[2].contains("reads    Ev.boss, Ev.id, Ev.k, Ev.length, User.name\n"));
}

#[test]
fn a_where_calculates_with_what_may_be_missing() {
    let out = rust("data Ev { n: Int, word: Text }

get /a(a?: Int, s?: Text) public -> Int
  count Ev where not n + (a + 1) > 0 or n > s.length or (s + \"a\") + word == none or a * 2 == 4 or (n > 0 and (a != none and a + 1 > 2))

get /b(a?: Int) public -> Int
  need a != none else missing
  count Ev where n > a + 1
");
    for code in [
        "match (v_a.clone(), Some(1i64)) { (Some(l), Some(r)) => Some(plus(l, r)?), _ => None }",
        "v_s.clone().map(|t| t.chars().count() as i64)",
        r#"match (v_s.clone(), Some("a".to_string())) { (Some(l), Some(r)) => Some(joined(format!("{}{}", l, r))?), _ => None }"#,
        "plus(given(v_a.clone())?, 1i64)?",
    ] {
        assert!(out.contains(code), "{code}\n{out}");
    }
}

/// The program whose main file is the first, written in a folder of its own.
fn program(test: &str, files: &[(&str, &str)]) -> Result<Output, String> {
    let dir = std::env::temp_dir().join(format!("imprint_{test}_{}", std::process::id()));
    for (name, src) in files {
        let path = dir.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, src).unwrap();
    }
    let mut all = vec![File { name: dir.join(files[0].0), src: files[0].1.into() }];
    let out = crate::build(&mut all).map_err(|d| explain(&d, &all).replace(&format!("{}/", dir.display()), ""));
    std::fs::remove_dir_all(&dir).unwrap();
    out
}

#[test]
fn a_program_can_have_several_files() {
    // They use each other, themselves and the same one by two names.
    let out = program("several", &[
        ("app.imp", "# The main one.\nuse \"app.imp\"\nuse \"a/posts.imp\"\nuse \"users.imp\"\n\nget /me by User -> User\n  me\n"),
        ("a/posts.imp", "use \"../users.imp\"\nuse \"b/tags.imp\"\n\ndata Post { author: User, tag: Tag }\n"),
        ("a/b/tags.imp", "use \"../../app.imp\"\ndata Tag { name: Text }\n\nget /tags/{tag} public -> Tag\n  tag"),
        ("users.imp", "data User { name: Text }\n"),
    ]);
    let routes: Vec<String> = out.unwrap().footprints.iter().map(|f| f.route.clone()).collect();
    assert_eq!(routes, ["GET /me", "GET /tags/{tag}"]);
}

#[test]
fn a_mistake_says_which_file_it_is_in() {
    let user = "data User { name: Text }\n\nget /x public -> Int\n  1\n";
    for (main, other, wanted) in [
        ("use \"a/b.imp\"\n", "data User {\n  name: Txt\n}\n", "a/b.imp:2:3: there is no data called Txt"),
        ("use \"a/b.imp\"\n", "data User {\n  name; Text\n}\n", "a/b.imp:2:7: unexpected character `;`\n\n    name; Text\n        ^"),
        ("use \"a/b.imp\"\n\ndata User { n: Int }\n", user, "a/b.imp:1:1: the name User is already taken; the other is in app.imp:3"),
        ("use \"a/b.imp\"\n\nget /x public -> Int\n  2\n", user, "a/b.imp:3:1: GET /x is declared twice; the other is in app.imp:3"),
        ("use \"a/b.imp\"\nservice s { a() }\n", "service s { b() }\n", "the service s is declared twice; the other is in app.imp:2"),
        ("use \"a/b.imp\"\n", "use \"a/c.imp\"\n", "a/b.imp:1:5: cannot read a/a/c.imp: "),
        ("use \"a\"\n", user, "app.imp:1:5: cannot read a: it is not a file"),
        ("use \"a/b.imp\"\nuse \"a/b.imp/\"\n", "", "app.imp:2:5: cannot read a/b.imp/: "),
        ("use \"a/b.imp\"\nuse \"a/b.imp/../b.imp\"\n", "", "app.imp:2:5: cannot read a/b.imp/../b.imp: "),
        ("use \"a/b.imp\"\n\ndata B was User { n: Int }\n", "data C was User { n: Int }\n", "a/b.imp:1:1: two things say they were User; the other is in app.imp:3"),
        ("use \"a/b.imp\"\n\ndata B was User { n: Int }\n", user, "app.imp:3:1: User is still declared, so nothing else was User; the other is in a/b.imp:1"),
        ("use \"/a/b.imp\"\n", user, "app.imp:1:5: this path starts at the folder of this file"),
        ("use users\n", user, "app.imp:1:5: expected a file, such as use"),
        ("use \"a/b.imp\" \"c.imp\"\n", user, "expected the end of the line"),
    ] {
        let Err(got) = program("mistake", &[("app.imp", main), ("a/b.imp", other)]) else { panic!("this should not compile:\n{main}\n{other}") };
        assert!(got.contains(wanted), "wanted {wanted:?}, got:\n{got}");
    }
}

#[cfg(unix)]
#[test]
fn a_link_is_the_file_it_leads_to() {
    let dir = std::env::temp_dir().join(format!("imprint_links_{}", std::process::id()));
    std::fs::create_dir_all(dir.join("lib")).unwrap();
    let write = |name: &str, src: &str| std::fs::write(dir.join(name), src).unwrap();
    write("lib/users.imp", "use \"roles.imp\"\n\ndata User { role: Role }\n");
    write("lib/roles.imp", "data Role { name: Text }\n");
    // Not the one next to users.imp.
    write("roles.imp", "data Role { other: Int }\n");
    std::os::unix::fs::symlink("lib/users.imp", dir.join("alias.imp")).unwrap();
    let both = ["use \"alias.imp\"\nuse \"lib/users.imp\"\n", "use \"lib/users.imp\"\nuse \"alias.imp\"\n"].map(|src| {
        let mut files = vec![File { name: dir.join("app.imp"), src: src.into() }];
        let out = crate::build(&mut files).map_err(|d| explain(&d, &files)).map(|o| o.rust);
        (out, files.len())
    });
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!(both[0], both[1]);
    assert!(both[0].1 == 3 && both[0].0.as_ref().unwrap().contains("f_name"));
}

#[test]
fn from_ends_where_the_next_field_begins() {
    let out = rust("data Ev {
  from: Int, was: Int
  a: Int from from + 1
  has: Bool from from > 2
  or: Bool from not has
  days: Int from 7
  and: Text(0..5) from \"it's\" unique
  neg: Int from -3 + from
  sub: Int from from -3
  yes: Bool from from > 0 and 1 < 2
  long: Int from from + \"abc\".length
  private: Int? from from
  cascade: Int?
  unique: Int unique
  unique (a, days)
}");
    for code in [
        r#"value: "(\"Ev\".\"from\"::numeric + (1)::numeric)".into(), epoch: false, joins: vec![], uses: vec![("Ev".into(), "from".into())]"#,
        r#"value: "'it''s'::text""#,
        r#"value: "(7)""#,
        r#"value: "((-3)::numeric + \"Ev\".\"from\"::numeric)""#,
        r#"value: "(\"Ev\".\"from\"::numeric - (3)::numeric)""#,
        r#"((1) < (2)))"#,
        r#"char_length('abc'::text)"#,
        r#"name: "unique".into()"#,
    ] {
        assert!(out.contains(code), "{code}\n{out}");
    }
}

fn warnings(routes: &str) -> Vec<String> {
    match build(&format!("{BASE}\n{routes}\n")) {
        Ok(o) => o.warnings.into_iter().map(|w| w.msg).collect(),
        Err(d) => panic!("{:?}: {}", d.pos, d.msg),
    }
}

/// Where the records are locked together, in the Rust of the only route that does it.
fn together(route: &str) -> usize {
    match build(&format!("{BASE}\n{route}\n")) {
        Ok(o) => o.rust.matches("lock_many(&mut *c").count() + o.rust.matches("{ let mut ids: Vec<i64> = vec![]; ids.extend(Some(v_").count(),
        Err(d) => panic!("{:?}: {}", d.pos, d.msg),
    }
}

#[test]
fn locks_records_of_the_same_data_in_order() {
    for (route, times) in [
        // One after the other, even with a check in between.
        ("post /a public\n  a = one Job where tries == 1 else missing\n  need a.tries > 0 else conflict \"no\"\n  b = one Job where tries == 2 else missing\n  change a(tries: 3)\n  change b(tries: 4)", 1),
        // The path and what comes next.
        ("post /jobs/{job} public\n  b = one Job where tries == 2 else missing\n  change job(tries: 3)\n  change b(tries: 4)", 1),
        ("post /a(x: Job, y: Job) public\n  change x(tries: 3)\n  change y(tries: 4)", 1),
        // Only one of them changes.
        ("post /a public\n  a = one Job where tries == 1 else missing\n  b = one Job where tries == 2 else missing\n  change a(tries: b.tries)", 0),
        ("post /jobs/{job} public\n  change job(tries: 3)", 0),
        // Each turn, and a list in another order.
        ("post /a public\n  for c in Comment where body == \"a\"\n    p = c.post\n    change p(title: \"b\")", 1),
        ("post /a public\n  for j in Job where tries == 1, newest first\n    change j(tries: 2)", 1),
        ("post /a public\n  for j in Job where tries == 1\n    change j(tries: 2)", 0),
        ("post /a public\n  jobs = Job where tries == 1, newest first\n  for j in jobs\n    change j(tries: 2)", 1),
        ("post /a public\n  jobs = Job where tries == 1, newest first\n  for j in jobs\n    add Job(tries: j.tries)", 0),
    ] {
        assert_eq!(together(route), times, "{route}");
        assert!(warnings(route).is_empty(), "{route}");
    }
}

#[test]
fn locking_early_changes_nothing_else() {
    let rust = |route: &str| build(&format!("{BASE}\n{route}\n")).unwrap_or_else(|d| panic!("{:?}: {}", d.pos, d.msg)).rust;
    // What the `where` adds is added once.
    let adds = "post /a public\n  for j in Job where tries == (add Job()).tries, newest first\n    change j(tries: 2)";
    assert_eq!(rust(adds).matches("INSERT INTO").count(), 1);
    assert!(matches!(warnings(adds).as_slice(), [w] if w.contains("this `where` also changes something")));
    // What can refuse the request waits for the `need` before it.
    let refuses = "post /a public\n  a = one Job where tries == 1 else missing\n  need false else conflict \"off\"\n  b = one Job where tries == (one Post else missing).id else missing\n  change a(tries: 3)\n  change b(tries: 4)";
    let code = rust(refuses);
    assert_eq!(code.matches("Error::missing(\"Post\")").count(), 1);
    assert!(code.find("Error::conflict(\"off\")") < code.find("Error::missing(\"Post\")"));
    assert_eq!(warnings(refuses).len(), 1);
    // The marks of the compiler are not texts of the program.
    let texts = rust("post /a(x: Job, y: Text = \"/*lock Job*/ /*isolation*/\") public -> Text\n  change x(tries: 1)\n  y");
    assert!(texts.contains("/*lock Job*/ /*isolation*/"));
    assert!(!texts.contains('\u{3}'));
}

#[test]
fn what_follows_an_answer_is_not_a_route() {
    let ask = "  later mail.ask(to: \"x\") as r\n    change a(tries: 1)\n  else\n    change a(tries: 2)\n";
    let out = build(&format!("{BASE}\npost /a(a: Job) public\n{ask}{ask}")).ok().unwrap();
    assert_eq!((out.routes, out.footprints.len()), (1, 3));
    // Two that do the same are written once.
    assert_eq!(out.rust.matches("async fn r0_then").count(), 1);
}

#[test]
fn answers_lock_in_the_order_that_is_checked() {
    let code = build(&format!("{BASE}\npost /a(a: Job, b: Job, c: Post, d: Post) public\n  later mail.ask(to: \"x\") as r\n    change a(tries: 1)\n    change b(tries: 1)\n    change c(title: \"x\")\n    change d(title: \"x\")\n  else\n    change a(tries: 2)\n")).ok().unwrap().rust;
    let then = &code[code.find("_then0(c").unwrap()..];
    let at = |d: &str| then.find(&format!("lock_many(&mut *c, {d:?}")).unwrap();
    assert!(at("Job") < at("Post"));
    // One of each is locked when it is read, by name: here Post goes first.
    let single = "post /a(a: Post, b: Job) public\n  later mail.ask(to: \"x\") as r\n    change a(title: \"x\")\n    change b(tries: 1)\n  else\n    change b(tries: 2)";
    assert!(warnings(single).is_empty());
}

#[test]
fn warns_of_locks_without_an_order() {
    // Which one is second depends on the first.
    let chained = "post /a public\n  a = one Job where tries == 1 else missing\n  b = one Job where tries == a.tries else missing\n  change a(tries: 3)\n  change b(tries: 4)";
    assert!(matches!(warnings(chained).as_slice(), [w] if w.starts_with("Job records are locked here after others of the same data")));
    let turns = "post /a public\n  for c in Comment where body == \"a\"\n    j = one Job where tries == 1 else missing\n    change j(tries: 2)";
    assert_eq!(warnings(turns).len(), 1);
    // A change before it can say another record.
    for changes in ["  x = change job(tries: 3)\n", "  need (change job(tries: 3)).tries == 3 else conflict \"no\"\n"] {
        let after = format!("post /jobs/{{job}} public\n{changes}  b = one Job where tries == job.tries else missing\n  change b(tries: 4)");
        assert_eq!((together(&after), warnings(&after).len()), (0, 1), "{after}");
    }
    let turn = |lines: &str| format!("post /a(p: Post, x: Bool, post: Post) public\n  for c in Comment where body == \"a\"\n{lines}    q = c.post\n    change q(title: \"b\")");
    for (lines, times) in [
        ("    change c(post: p)\n", 0),
        ("    change c\n", 0),
        ("    if x\n      change c(post: p)\n", 0),
        ("    if (change c(post: p)).body == \"a\"\n      change c(body: \"d\")\n", 0),
        ("    change c(body: \"b\")\n", 1),
    ] {
        assert_eq!((together(&turn(lines)), warnings(&turn(lines)).len()), (times, 1 - times), "{lines}");
    }
    // Only some turns get there.
    let some = turn("    if x\n      o = c.post\n      change o(title: \"c\")\n");
    let code = build(&format!("{BASE}\n{some}\n")).ok().unwrap().rust;
    assert_eq!((code.matches("ids.extend(all.iter()").count(), warnings(&some).len()), (1, 1));
    // Locked before only in a branch, and here after another.
    let nested = "post /a(x: Bool) public\n  if x\n    p = one Post else missing\n    change p(title: \"b\")\n  j = one Job else missing\n  change j(tries: 2)\n  q = one Post else missing\n  change q(title: \"c\")";
    assert!(matches!(warnings(nested).as_slice(), [a, b] if a.contains("after others of the same data") && b.contains("is locked before")));
    // Only one of the two happens.
    let either = "post /a(x: Bool) public\n  if x\n    a = one Job where tries == 1 else missing\n    change a(tries: 3)\n  else\n    b = one Job where tries == 2 else missing\n    change b(tries: 4)";
    assert!(warnings(either).is_empty());
    // But another request can take the other branch.
    let (p, j) = ("    p = one Post else missing\n    change p(title: \"b\")\n", "    j = one Job else missing\n    change j(tries: 2)\n");
    let branches = |yes: String, no: String| warnings(&format!("post /a(x: Bool) public\n  if x\n{yes}  else\n{no}"));
    assert!(matches!(branches(format!("{p}{j}"), format!("{j}{p}")).as_slice(), [w] if w.contains("is locked before")));
    assert!(branches(format!("{p}{j}"), format!("{p}{j}")).is_empty());
    // What only one of them locks has no order with the other.
    assert!(branches(format!("{p}{j}"), j.into()).is_empty());

    let one = "post /a public\n  p = one Post where title == \"a\" else missing\n  j = one Job where tries == 1 else missing\n  change p(title: \"b\")\n  change j(tries: 2)";
    let other = "post /b public\n  j = one Job where tries == 1 else missing\n  p = one Post where title == \"a\" else missing\n  change p(title: \"b\")\n  change j(tries: 2)";
    assert!(warnings(one).is_empty());
    assert!(matches!(warnings(&format!("{one}\n{other}")).as_slice(), [w] if w.contains("is locked before") && w.contains("in another place")));
}

#[test]
fn describes_the_program() {
    let json = |routes: &str| build(&format!("{BASE}\n{routes}\n")).ok().unwrap().json;
    let has = |json: &str, parts: &[&str]| {
        for p in parts {
            assert!(json.contains(p), "{p}\n{json}");
        }
    };
    let program = json(
        "post /posts/{post}/x(title, tries: Job.tries = 3, at: Time = now - 2 days, who: User, said: Text(1..9) = \"a\\\"\\\\\\n\") by post.author -> Post with author\n  later mail.ask(to: \"x\") as r\n    change post(note: r.word)\n  else\n    change post(note: none)\n  change post(title)\n\
         get /posts(page) public -> [Post]\n  Post, 5 per page\n\
         get /n public -> Int\n  count Job",
    );
    has(&program, &[
        "\"format\": 1",
        r#"{"name":"state","type":{"is":"Choice","options":["open","shut"]},"optional":false,"default":"open","unique":false,"private":false}"#,
        r#""unique":[["post","body"]]"#,
        r#"{"name":"ask","params":["#,
        r#""route":"POST /posts/{post}/x","method":"POST","path":"/posts/{post}/x","who":"by post.author","ids":[{"name":"post","data":"Post"}]"#,
        // Borrowed types come with their limits, and a default makes it not required.
        r#"{"name":"tries","type":{"is":"Int","min":0,"max":9},"required":false,"default":3}"#,
        r#"{"name":"at","type":{"is":"Time"},"required":false,"default":{"now":-172800}}"#,
        r#"{"name":"who","type":{"is":"Ref","data":"User"},"required":true}"#,
        r#""default":"a\"\\\u000a"}"#,
        r#""returns":{"is":"Record","data":"Post","with":["author"]}"#,
        r#""answers":[{"route":"POST /posts/{post}/x > mail.ask answers""#,
        r#""affects":["GET /posts"]"#,
        r#""returns":{"is":"List","data":"Post","with":[],"perPage":5}"#,
        r#""returns":{"is":"Int"}"#,
    ]);
    // The size of the page also has a name, but not when it can be two.
    has(&json("get /p(page) public -> [Post]\n  x = Post, 5 per page\n  x"), &["\"perPage\":5"]);
    assert!(!json("get /p(page, a: Bool) public -> [Post]\n  x = Post, 5 per page\n  if a\n    x = Post, 6 per page\n  x").contains("perPage"));
    has(&json("post /out by User\n  logout"), &["\"returns\":null"]);
}

#[test]
fn warns_of_records_nobody_checks() {
    for (route, wanted) in [
        ("get /x/{post} by User -> Post\n  post", "any User can read any Post here, because post.author is never compared"),
        ("get /x/{post} by User -> Text\n  t = post.title\n  t", "can read any Post"),
        ("post /x/{post}(title) by User\n  change post(title)", "can change any Post"),
        ("post /x/{post} by User\n  if post.public_\n    p = post\n    change p(title: \"a\")", "can change any Post"),
        ("delete /x/{post} by User\n  remove post", "can remove any Post"),
        // Through another record.
        ("delete /x/{comment} by User\n  remove comment", "comment.post.author is never compared"),
        // Being the author of one says nothing of the other.
        ("delete /x/{post}/{comment} by post.author\n  remove comment", "can remove any Comment"),
        ("post /x/{user}(password: User.password) by User\n  change user(password)", "because user is never compared"),
        // These say who cannot, or how many times.
        ("delete /x/{user} by User\n  need user != me else missing\n  remove user", "can remove any User"),
        ("delete /x/{post} by User\n  need not (post.author == me) else missing\n  remove post", "can remove any Post"),
        ("delete /x/{post} by User\n  need (count Post where author == me) < 9 else missing\n  remove post", "can remove any Post"),
    ] {
        let w = warnings(route);
        assert!(matches!(w.as_slice(), [w] if w.contains(wanted)), "{route}\n{w:?}");
    }
    for route in [
        "get /x/{post} public -> Post\n  post",
        "get /x/{user} by User -> User\n  user",
        "get /x/{job} by User -> Job\n  job",
        "post /x/{post}(body) by User\n  add Comment(post, body)",
        "delete /x/{post} by post.author\n  remove post",
        "delete /x/{post} by User\n  need post.author == me else missing\n  remove post",
        "delete /x/{post} by User\n  need not (post.author != me) else missing\n  remove post",
        "delete /x/{post} by User\n  mine = post.author == me\n  need mine or post.public_ else missing\n  remove post",
        "delete /x/{post} by User\n  who = post.author\n  need me == who else missing\n  remove post",
        "delete /x/{post} by User\n  if post.author == me\n    remove post",
        "delete /x/{post} by User\n  need me.name == \"admin\" else missing\n  remove post",
        "delete /x/{post} by User\n  need any Post where author == me and title == \"admin\" else missing\n  remove post",
        "delete /x/{post}/{comment} by post.author\n  need comment.post == post else missing\n  remove comment",
        "get /x/{post} by User -> Bool\n  post.author == me",
    ] {
        assert!(warnings(route).is_empty(), "{route}\n{:?}", warnings(route));
    }
}

#[test]
fn what_the_warning_suggests_works() {
    let data = "data User { name: Text unique, password: Secret }\ndata Shop { owner: User }\ndata Order { shop: Shop?, note: Text }\ndata Line { order: Order?, n: Int }\ndata Doc { editor: User?, n: Int }\n";
    for name in ["shop", "order", "line", "doc"] {
        let route = |need: &str| build(&format!("{data}delete /x/{{{name}}} by User\n{need}  remove {name}\n")).unwrap_or_else(|d| panic!("{need}: {}", d.msg)).warnings;
        let said = route("");
        // Too far to say it in one line.
        if name == "line" {
            assert!(said[0].msg.ends_with("If only some can, say so"), "{}", said[0].msg);
            continue;
        }
        let need = said[0].msg.split('`').rev().nth(1).unwrap();
        assert!(route(&format!("  {need}\n")).is_empty(), "{need}");
    }
}

#[test]
fn a_name_can_be_other_things_in_other_branches() {
    let data = "data User { name: Text unique, password: Secret }\ndata A { twin: A, n: Int }\ndata Post { author: User }\nservice s { ask(x: Text) -> (word: Text) }\n";
    let checks = |body: &str| build(&format!("{data}post /x/{{post}}(f: Bool) by User\n{body}")).unwrap_or_else(|d| panic!("{}", d.msg)).warnings.into_iter().filter(|w| w.msg.starts_with("any User")).count();
    let turns = "  if f\n    for b in A where n == 1\n      a = b.twin\n      change a(n: 1)\n  else\n    for a in A where n == 2\n      b = a.twin\n      change b(n: 1)\n";
    assert_eq!(checks(turns), 0);
    let answer = "  if f\n    later s.ask(x: \"a\") as r\n      a = r.word\n      if a == \"x\"\n        remove post\n    else\n      remove post\n  else\n    for a in A where n == 2\n      r = a.twin\n      change r(n: 1)\n";
    assert_eq!(checks(answer), 1);
    // Each branch has its own `who`, and both check it.
    let both = "  if f\n    who = post.author\n    need who == me else missing\n  else\n    who = post.author\n    need who == me else missing\n  remove post\n";
    assert_eq!(checks(both), 0);
    // And its own `p`, so that both remove the record of the path.
    let removes = "  if f\n    p = post\n    remove p\n  else\n    p = post\n    remove p\n";
    assert_eq!(checks(removes), 1);
    // The same name with another value inside a branch: it is not known whose it is.
    let again = "  who = post.author\n  if f\n    who = me\n  need who == me else missing\n  remove post\n";
    assert_eq!(checks(again), 1);
}

#[test]
fn working_with_secrets_waits_for_a_turn() {
    for (route, waits) in [
        ("post /x(name, password) public -> Token\n  login User(name, password)", true),
        ("post /x(name, email, password) public -> User\n  add User(name, email, password)", true),
        ("post /x(password: User.password) by User\n  change me(password)", true),
        ("post /x(password?: User.password) by User\n  change me(password)", true),
        ("post /x(name: User.name) by User\n  change me(name)", false),
        ("get /x by User -> User\n  me", false),
    ] {
        let rust = build(&format!("{BASE}\n{route}\n")).unwrap_or_else(|d| panic!("{}", d.msg)).rust;
        assert_eq!(rust.contains("turn().await?;\n    let mut tries"), waits, "{route}");
    }
}

#[test]
fn the_console_calls_routes() {
    use crate::console::{Arg, find, request, shown, spread, words};
    let calls = build(&format!(
        "{BASE}\npost /login(name, password) public -> Token\n  login User(name, password)\n\
         get /posts/{{post}}(title?: Post.title) public -> Post\n  post\n\
         get /posts/last(n: Int, title: Post.title) public -> Post\n  one Post where .title == title, newest first else missing\n\
         post /posts(title, public_, n: Int, who: User) by User -> Post\n  add Post(author: me, title, public_)\n\
         delete /posts/{{post}}(title: Post.title) by post.author\n  remove post\n"
    ))
    .unwrap_or_else(|d| panic!("{}", d.msg))
    .calls;
    assert_eq!(calls.iter().filter(|c| c.token).count(), 1);
    assert_eq!(shown(&calls[1]), "get    /posts/{post}(title?)  public");

    // As the server does: first what is fixed.
    assert_eq!(find(&calls, "get", "/posts/last?n=1").unwrap().path, "/posts/last");
    assert_eq!(find(&calls, "get", "/posts/7").unwrap().path, "/posts/{post}");
    assert!(find(&calls, "get", "/posts/").is_none() && find(&calls, "put", "/posts/7").is_none());

    let sent = |method: &str, path: &str, line: &str| {
        let route = find(&calls, method, path).unwrap();
        let args: Vec<_> = words(line).unwrap().iter().map(|a| Arg::read(a, route).unwrap()).collect();
        request(route, path, &args, Some("abc"))
    };
    let post = sent("post", "/posts", r#"title="12 \"a\"" public_=true n=5 who=x other:=[1]"#);
    assert!(post.starts_with("POST /posts HTTP/1.0\r\n") && post.contains("\r\nAuthorization: Bearer abc\r\n"), "{post}");
    assert!(post.ends_with("\r\n\r\n{\"title\":\"12 \\\"a\\\"\",\"public_\":true,\"n\":5,\"who\":\"x\",\"other\":[1]}"), "{post}");
    assert!(sent("get", "/posts/last?n=1", "title='a b&ñ'").starts_with("GET /posts/last?n=1&title=a%20b%26%C3%B1 HTTP/1.0\r\n"));
    // A delete has no body either, and nothing in the path can add a header.
    assert!(sent("delete", "/posts/1\r\nX: y", "title=a").starts_with("DELETE /posts/1%0D%0AX:%20y?title=a HTTP/1.0\r\n"));

    assert_eq!(words("a  b=\"\" c'd e'").unwrap(), ["a", "b=", "cd e"]);
    assert!(words("text=don't").is_err());
    assert!(Arg::read("title", &calls[1]).is_err());

    assert_eq!(spread(r#"[{"a":"x,\"}\\","b":[1,2]},{"a":null}]"#), "[\n  {\"a\": \"x,\\\"}\\\\\", \"b\": [1, 2]},\n  {\"a\": null}\n]");
    assert_eq!(spread("[]"), "[]");
}

#[test]
fn a_plan_says_what_it_would_lose() {
    let plan = "  ok   add Note.pinned\n  no   remove Note.text (3 would be lost): say so with --drop Note.text\n  no   remove Old (1 would be lost): say so with --drop Old\n\nnothing was changed: 2 problems in the way";
    assert_eq!(crate::console::drops(plan), ["Note.text", "Old"]);
    assert!(crate::console::drops("nothing was changed yet: --apply does it").is_empty());
}
