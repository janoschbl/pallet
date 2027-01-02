//! Turns a manifest into one bash script the guest runs.
//!
//! Every value from the outside reaches the script as a quoted variable, never
//! as code: `${server_name}` becomes `"${SERVER_NAME}"` and all other text is
//! single-quoted. The fixed half of the script lives in `runner.sh`.

use anyhow::{bail, Context, Result};
use std::fmt::Write;

use crate::manifest::{opt_var, port_var, FileRule, Game, OptKind, Runtime};

const RUNNER: &str = include_str!("runner.sh");

#[derive(Clone, Debug, PartialEq)]
pub enum Part {
    Lit(String),
    /// A shell variable. `raw` means it can only hold a number or a boolean.
    Var { name: String, raw: bool, esc: bool },
}

/// Split a text into literals and variables, refusing names the manifest does not define.
pub fn parse(g: &Game, _rt: &Runtime, text: &str) -> Result<Vec<Part>> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find("${") {
        if at > 0 {
            out.push(Part::Lit(rest[..at].to_string()));
        }
        let end = rest[at..].find('}').with_context(|| format!("${{ without }} in {text:?}"))? + at;
        let inner = &rest[at + 2..end];
        let (name, esc) = match inner.strip_suffix("|esc") {
            Some(n) => (n, true),
            None => (inner, false),
        };
        let var = |name: String, raw: bool| Part::Var { name, raw, esc };
        out.push(if let Some(p) = name.strip_prefix("port.") {
            if !g.ports.contains_key(p) {
                bail!("${{{inner}}}: there is no port {p}");
            }
            var(port_var(p), true)
        } else if let Some(r) = name.strip_prefix("read.") {
            if !g.read.contains_key(r) {
                bail!("${{{inner}}}: nothing under [read] is called {r}");
            }
            var(format!("READ_{}", opt_var(r)), false)
        } else if let Some(p) = name.strip_prefix("win:") {
            Part::Lit(format!("Z:\\home\\container{}{}", if p.is_empty() { "" } else { "\\" }, p.replace('/', "\\")))
        } else {
            match name {
                "root" => var("ROOT".into(), false),
                "memory" => var("SERVER_MEMORY".into(), true),
                "heap" => var("HEAP_MB".into(), true),
                "random" => var("RANDOM_HEX".into(), false),
                "secret.admin" => var("RUNTIME_CONTROL_SECRET".into(), false),
                "secret.player" => var("RUNTIME_PLAYER_SECRET".into(), false),
                _ => match g.options.get(name) {
                    Some(o) => var(opt_var(name), o.kind() != OptKind::Text),
                    None => bail!("${{{inner}}}: no such option, port or value"),
                },
            }
        });
        rest = &rest[end + 1..];
    }
    if !rest.is_empty() {
        out.push(Part::Lit(rest.to_string()));
    }
    Ok(out)
}

/// Every text of a manifest that may hold `${...}`.
pub fn all_texts(g: &Game) -> Vec<String> {
    let mut v: Vec<String> = g.launch.run.clone();
    v.extend(g.launch.with.iter().flatten().cloned());
    v.extend(g.launch.env.values().cloned());
    v.extend(g.prepare.iter().flat_map(|p| p.run.iter().cloned().chain([p.creates.clone()])));
    for f in &g.file {
        v.extend([&f.create, &f.write].into_iter().flatten().cloned());
        v.push(f.path.clone());
        v.extend(f.set.values().filter_map(|x| x.as_str().map(str::to_string)));
    }
    v.extend([&g.stop.console, &g.stop.rcon, &g.stop.save].into_iter().flatten().cloned());
    v.extend(g.stop.tcp.iter().cloned());
    v
}

pub fn sq(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// The `${...}` names in a text, without `|esc`.
pub fn names(t: &str) -> Vec<String> {
    t.split("${").skip(1).filter_map(|p| p.split_once('}')).map(|(n, _)| n.trim_end_matches("|esc").to_string()).collect()
}

/// One bash word. `escape` runs text variables through `esc` (backslash and quote).
fn word(parts: &[Part], escape: bool) -> String {
    let mut s = String::new();
    for p in parts {
        match p {
            Part::Lit(l) => s.push_str(&sq(l)),
            Part::Var { name, raw, esc } if (escape || *esc) && !raw => {
                let _ = write!(s, "\"$(esc \"${{{name}}}\")\"");
            }
            Part::Var { name, .. } => {
                let _ = write!(s, "\"${{{name}}}\"");
            }
        }
    }
    if s.is_empty() {
        "''".into()
    } else {
        s
    }
}

struct Ctx<'a> {
    g: &'a Game,
    rt: &'a Runtime,
}

impl Ctx<'_> {
    fn w(&self, text: &str) -> Result<String> {
        Ok(word(&parse(self.g, self.rt, text)?, false))
    }

    fn command(&self, run: &[String]) -> Result<String> {
        let mut out = Vec::new();
        if run[0].to_ascii_lowercase().ends_with(".exe") {
            if self.g.launch.display {
                out.extend(["xvfb-run", "-a", "-s", "'-screen 0 1024x768x24'", "stdbuf", "-oL", "-eL"].map(String::from));
            }
            out.extend(match self.rt.windows.as_deref() {
                Some("proton") => vec!["proton".to_string(), "run".into()],
                _ => vec!["wine".to_string()],
            });
        }
        for a in run {
            out.push(self.w(a)?);
        }
        Ok(out.join(" "))
    }

    /// A value for `edit`: JSON strings are quoted, everything else is as written.
    fn value(&self, f: &FileRule, v: &toml::Value) -> Result<String> {
        Ok(match v {
            toml::Value::String(s) => {
                let parts = parse(self.g, self.rt, s)?;
                let bare = matches!(parts.as_slice(), [Part::Var { raw: true, .. }]);
                if f.is_json() && !bare {
                    format!("'\"'{}'\"'", word(&parts.iter().map(json_lit).collect::<Vec<_>>(), true))
                } else {
                    word(&parts, false)
                }
            }
            toml::Value::Integer(_) | toml::Value::Boolean(_) | toml::Value::Float(_) => sq(&v.to_string()),
            _ => bail!("file {}: set takes text, numbers and booleans", f.path),
        })
    }
}

fn json_lit(p: &Part) -> Part {
    match p {
        Part::Lit(l) => Part::Lit(l.replace('\\', "\\\\").replace('"', "\\\"")),
        v => v.clone(),
    }
}

pub fn script(key: &str, g: &Game, rt: &Runtime) -> Result<String> {
    let c = Ctx { g, rt };
    let mut s = String::new();
    writeln!(s, "#!/usr/bin/env bash\n# {}: generated by `pallet script {key}` from games/{key}/game.toml. Do not edit.", g.name)?;
    // The runner first: it defines the functions the generated part calls.
    s.push_str(RUNNER.trim_start_matches("#!/usr/bin/env bash\n"));
    writeln!(s, "\n# ---- {key} ----")?;

    for (n, p) in &g.ports {
        let (p, var) = (p.full(), port_var(n));
        if let Some(f) = p.fixed {
            writeln!(s, "[[ -v {var} ]] || {var}={f}")?;
            writeln!(s, "[[ ${var} == {f} ]] || die 'port {n} must be {f}, this game cannot use another one'")?;
        }
        if let Some(o) = p.offset {
            writeln!(s, "[[ -v {var} ]] || {var}=$((SERVER_PORT + {o}))")?;
            writeln!(s, "(( {var} == SERVER_PORT + {o} )) || die 'port {n} must be the game port plus {o}'")?;
        }
        writeln!(s, "need_int {var} 1024 65535")?;
    }
    for (n, o) in &g.options {
        let var = opt_var(n);
        if o.default.is_some() {
            writeln!(s, "[[ -v {var} ]] || {var}={}", sq(&o.default_text()))?;
        } else {
            writeln!(s, "{var}=\"${{{var}-}}\"")?;
        }
        if o.required {
            let what = o.label.clone().unwrap_or_else(|| n.clone());
            writeln!(s, "[[ -n ${var} ]] || die {}", sq(&format!("this game needs a value for {n} ({what})")))?;
        }
        match o.kind() {
            OptKind::Int => {
                let (min, max) = o.int_range();
                writeln!(s, "need_int {var} {min} {max}")?
            }
            OptKind::Bool => writeln!(s, "need_bool {var}")?,
            OptKind::Text => {
                writeln!(s, "need_text {var} {} {}", o.text_max(), if o.word { "word" } else { "text" })?;
                if !o.choices.is_empty() {
                    writeln!(s, "need_choice {var} {}", o.choices.iter().map(|c| sq(c)).collect::<Vec<_>>().join(" "))?;
                }
            }
        }
    }
    for (n, r) in &g.read {
        writeln!(s, "read_value READ_{} {} {}", opt_var(n), sq(&r.file), sq(&r.find))?;
    }

    writeln!(s, "export HOME=\"$ROOT\"")?;
    if !g.launch.lib.is_empty() {
        let l = g.launch.lib.iter().map(|d| if d == "." { "\"$ROOT\"".to_string() } else { format!("\"$ROOT\"/{}", sq(d)) }).collect::<Vec<_>>().join(":");
        writeln!(s, "export LD_LIBRARY_PATH={l}\"${{LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}}\"")?;
    }
    for (k, v) in &g.launch.env {
        if !k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            bail!("launch.env: {k:?} is not a variable name");
        }
        writeln!(s, "export {k}={}", c.w(v)?)?;
    }
    if g.launch.run[0].to_ascii_lowercase().ends_with(".exe") {
        match rt.windows.as_deref() {
            Some("proton") => writeln!(s, "proton_setup {}", g.source.steam.context("Proton needs a Steam app")?)?,
            _ => writeln!(s, "wine_setup")?,
        }
    }
    let dir = g.launch.dir.as_deref().unwrap_or(".");
    if g.launch.tty {
        writeln!(s, "TTY=1")?;
    }
    // Files a server only writes on its first start come before the edits to them.
    for p in &g.prepare {
        writeln!(s, "prepare {} {} {} {}", sq(dir), c.w(&p.creates)?, p.timeout.unwrap_or(300), c.command(&p.run)?)?;
    }
    for f in &g.file {
        let path = c.w(&f.path)?;
        if let Some(t) = &f.create {
            writeln!(s, "put create {path} {}", word(&parse(g, rt, t.trim_end_matches('\n'))?, f.is_json()))?;
        }
        if let Some(t) = &f.write {
            writeln!(s, "put write {path} {}", word(&parse(g, rt, t.trim_end_matches('\n'))?, f.is_json()))?;
        }
        if let Some(from) = &f.copy {
            writeln!(s, "[[ -s {path} ]] || {{ mkdir -p -- \"$(dirname -- {path})\"; cp -- {} {path}; }}", sq(from))?;
        }
        if let Some(t) = &f.link {
            writeln!(s, "mkdir -p -- \"$(dirname -- {path})\"; ln -sfn -- {} {path}", sq(t))?;
        }
        if !f.set.is_empty() {
            let mut line = format!("edit {} {path} {}", sq(f.style()), sq(f.section.as_deref().unwrap_or("")));
            for (k, v) in &f.set {
                write!(line, " {} {}", sq(k), c.value(f, v)?)?;
            }
            writeln!(s, "{line}")?;
        }
    }

    let first = g.ports.keys().next().map(String::as_str).unwrap_or("game");
    let (mode, arg) = if let Some(l) = &g.ready.log {
        ("log", sq(l))
    } else if let Some(q) = &g.ready.query {
        ("query", format!("\"${}\"", port_var(q)))
    } else {
        ("port", format!("\"${}\"", port_var(g.ready.port.as_deref().unwrap_or(first))))
    };
    writeln!(s, "READY=({mode} {arg})")?;
    let st = &g.stop;
    let timeout = st.timeout.unwrap_or(60);
    let save = st.save.as_deref().map(|x| c.w(x)).transpose()?.unwrap_or_else(|| "''".into());
    if let Some(l) = &st.console {
        writeln!(s, "STOP=(console {} {save} {timeout})", c.w(l)?)?;
    } else if let Some(l) = &st.signal {
        writeln!(s, "STOP=(signal {l} {save} {timeout})")?;
    } else if let Some(l) = &st.rcon {
        writeln!(s, "STOP=(rcon {} {save} {timeout} \"${}\")", c.w(l)?, port_var(st.port.as_deref().unwrap_or("rcon")))?;
    } else {
        let lines = st.tcp.iter().map(|l| c.w(l)).collect::<Result<Vec<_>>>()?.join("$'\\r\\n'");
        writeln!(s, "STOP=(tcp {lines} {save} {timeout} \"${}\")", port_var(st.port.as_deref().unwrap_or(first)))?;
    }
    if let Some(l) = &g.launch.log {
        writeln!(s, "MIRROR={}", sq(l))?;
    }
    for w in &g.launch.with {
        writeln!(s, "also {} {}", sq(dir), c.command(w)?)?;
    }
    writeln!(s, "serve {} {}", sq(dir), c.command(&g.launch.run)?)?;
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn game() -> Game {
        toml::from_str(
            r#"
pallet = 1
name = "T"
runtime = "r"
source = { steam = 1 }
ports = { game = "udp" }
launch = { run = ["./x", "-n=${server_name}", "it's"] }
stop = { signal = "INT" }
[options]
server_name = { default = "a" }
max = { default = 3 }
"#,
        )
        .unwrap()
    }

    fn rt() -> Runtime {
        Runtime { image: String::new(), about: String::new(), windows: None }
    }

    #[test]
    fn text_is_never_code() {
        let g = game();
        let w = |t: &str| word(&parse(&g, &rt(), t).unwrap(), false);
        assert_eq!(w("-n=${server_name}"), r#"'-n='"${SERVER_NAME}""#);
        assert_eq!(w("$(reboot) `x` it's"), r"'$(reboot) `x` it'\''s'");
        assert_eq!(w(""), "''");
        assert_eq!(w("${port.game}"), r#""${SERVER_PORT}""#);
    }

    #[test]
    fn unknown_names_are_refused() {
        for t in ["${nope}", "${port.nope}", "${read.x}", "${open"] {
            assert!(parse(&game(), &rt(), t).is_err(), "{t}");
        }
    }

    #[test]
    fn windows_paths() {
        let p = parse(&game(), &rt(), "${win:a/b}").unwrap();
        assert_eq!(p, vec![Part::Lit(r"Z:\home\container\a\b".into())]);
    }

    /// Starts `server` with the whole runner, stops it after three seconds, and returns the console.
    fn serve(setup: &str, server: &str, name: &str) -> String {
        let root = std::env::temp_dir().join(format!("pallet-serve-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("server.sh"), server).unwrap();
        let script = format!("{RUNNER}\nREADY=(log 'ready now')\nSTOP=(signal INT '' 5)\n{setup}\nserve . bash server.sh");
        // Whoever runs the tests may ignore INT, and that would be inherited.
        let p = std::process::Command::new("env")
            .args(["--default-signal", "bash", "-c", &script])
            .envs([("PALLET_ROOT", root.as_os_str()), ("SERVER_PORT", "1".as_ref())])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        std::thread::sleep(std::time::Duration::from_secs(3));
        std::process::Command::new("kill").arg(p.id().to_string()).status().unwrap();
        let asked = std::time::Instant::now();
        let out = p.wait_with_output().unwrap();
        // Waiting for something that never ends takes 15 s, until the last KILL.
        assert!(asked.elapsed().as_secs() < 10, "{name}: took {:?} to stop", asked.elapsed());
        std::fs::remove_dir_all(root).unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    /// The stop signal has to reach the server, or it ends without saving.
    #[test]
    fn a_stop_signal_reaches_a_server_on_a_terminal() {
        let server = "trap 'echo saving; sleep 1; echo saved; exit 0' INT\necho ready now\nwhile :; do sleep 0.1; done\n";
        for (name, setup) in [("pipe", ""), ("tty", "TTY=1")] {
            let out = serve(setup, server, name);
            assert!(out.contains("saving") && out.contains("saved"), "{name}: {out}");
        }
    }

    #[test]
    fn a_ready_line_does_not_wait_in_a_buffer() {
        // `tr` writes in blocks when its output is a pipe, and INT ends it with the block unwritten.
        let out = serve("", "{ echo ready now; sleep 60; } | tr a a\n", "buffer");
        assert!(out.contains("ready now"), "{out}");
    }

    #[test]
    fn a_ready_line_in_the_log_file_counts() {
        let server = "trap 'exit 0' INT\nsleep 0.5\necho ready now >> logs/a.log\nwhile :; do sleep 0.1; done\n";
        let out = serve("MIRROR=logs/a.log", server, "file");
        assert!(out.contains("ready now") && out.contains("the log says so"), "{out}");
    }

    #[test]
    fn a_log_file_with_a_date_in_its_name_is_found() {
        let server = "trap 'exit 0' INT\nsleep 0.7\necho ready now > \"logs/a b_$RANDOM.log\"\nwhile :; do sleep 0.1; done\n";
        let out = serve("mkdir -p logs; echo old line > 'logs/a b_0.log'; touch -d '1 hour ago' 'logs/a b_0.log'; MIRROR='logs/a b_*.log'", server, "glob");
        assert!(out.contains("ready now") && out.contains("the log says so") && !out.contains("old line"), "{out}");
    }

    /// A busy host delivers a console line in pieces, further apart than one read.
    #[test]
    fn a_split_stop_line_still_stops() {
        use std::io::Write;
        use std::process::{Command, Stdio};
        let at = RUNNER.find("if IFS= read -r -t 1 line").unwrap();
        let end = at + RUNNER[at..].find("\n    fi\n").unwrap() + 8;
        let script = format!("send() {{ echo \"sent $1\"; }}; part=''; stop=''; while [[ -z $stop ]]; do {}\ndone; echo stopped", &RUNNER[at..end]);
        let mut p = Command::new("timeout").args(["8", "bash", "-c", &script]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        let mut i = p.stdin.take().unwrap();
        for piece in ["say he", "llo\n__pallet_", "stop__\n"] {
            i.write_all(piece.as_bytes()).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(1300));
        }
        let out = p.wait_with_output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), "sent say hello\nstopped\n");
    }

    /// Runs the runner's own `edit` on `file`.
    fn edit(file: &str, style: &str, section: &str, set: &[(&str, &str)]) -> String {
        use std::sync::atomic::{AtomicU32, Ordering};
        static N: AtomicU32 = AtomicU32::new(0);
        let at = RUNNER.find("edit() {").unwrap();
        let end = at + RUNNER[at..].find("\n}\n").unwrap() + 3;
        let path = std::env::temp_dir().join(format!("pallet-edit-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        std::fs::write(&path, file).unwrap();
        let mut c = std::process::Command::new("bash");
        c.args(["-c", &format!("die() {{ echo \"$1\" >&2; exit 64; }}\n{}\nedit \"$@\"", &RUNNER[at..end]), "x", style]).arg(&path).arg(section);
        c.args(set.iter().flat_map(|(k, v)| [*k, *v]));
        assert!(c.status().unwrap().success(), "{style} {file:?}");
        let out = std::fs::read_to_string(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        out
    }

    #[test]
    fn edits_struct_lines_and_keys_of_two_words() {
        let name = r#""a, (b) \"c\" & \\1""#;
        let set = [("Name", name), ("Max", "9")];
        for (from, to) in [
            (r#"[S]|O=(On=True,Name="x, )",Max=3,ServerMax=4)|k=1"#, "[S]|O=(On=True,Name=@,Max=9,ServerMax=4)|k=1"),
            (r#"[S]|O=(Max=,Name="")"#, "[S]|O=(Max=9,Name=@)"),
            ("[S]|O=(ServerMax=4)", "[S]|O=(Name=@,Max=9,ServerMax=4)"),
            ("[A]|O=(Max=1)|[S]|O=()|[B]|O=(Max=2)", "[A]|O=(Max=1)|[S]|O=(Name=@,Max=9)|[B]|O=(Max=2)"),
        ] {
            let lines = |s: &str| s.replace('|', "\n").replace('@', name) + "\n";
            assert_eq!(edit(&lines(from), "inline", "S", &set), lines(to));
        }
        let quake = "set sv_hostname \"x\"\nset  sv_max 3 \nset sv_maxping 1\nseta b 2\n";
        assert_eq!(
            edit(quake, "key value", "", &[("set sv_hostname", "\"y\""), ("set sv_max", "8")]),
            "set sv_hostname \"y\"\nset sv_max 8\nset sv_maxping 1\nseta b 2\n"
        );
        assert_eq!(edit("hostname \"x\"\nlog on\n", "key value", "", &[("hostname", "\"y\""), ("sv_lan", "0")]), "hostname \"y\"\nlog on\nsv_lan 0\n");
        assert_eq!(edit("hostname = \"x\";  // n\nmax = 6;\n", "key=value", "", &[("hostname", "\"y\";")]), "hostname=\"y\";\nmax = 6;\n");
    }

    /// `pallet check` and the runner must agree on which option values are fine.
    #[test]
    fn the_check_and_the_runner_agree_on_defaults() {
        let at = RUNNER.find("need_int()").unwrap();
        let end = RUNNER.find("need_choice()").unwrap();
        let long = |n: usize| format!("\"{}\"", "ä".repeat(n));
        let cases = [
            ("0".to_string(), "", true), ("2147483647".into(), "", true), ("2147483648".into(), "", true),
            ("21945875634".into(), "", true), ("999999999999999999".into(), "", true), ("1000000000000000000".into(), "", false),
            ("-1".into(), "", false), ("-1".into(), ", min = -1", true), ("-2".into(), ", min = -1", false), ("-1".into(), ", min = -5, max = -2", false), ("4".into(), ", min = 5", false), ("6".into(), ", max = 5", false), ("21945875634".into(), ", max = 5", false),
            (long(200), "", true), (long(201), "", false), (long(34), ", max = 34", true), (long(35), ", max = 34", false),
            ("\"a.b-c_1\"".into(), ", word = true", true), ("\"a b\"".into(), ", word = true", false), ("\"a\\tb\"".into(), "", false),
        ];
        for (default, more, good) in cases {
            let o: crate::manifest::Opt = toml::from_str::<std::collections::BTreeMap<String, crate::manifest::Opt>>(&format!("o = {{ default = {default}{more} }}")).unwrap().remove("o").unwrap();
            let call = match o.kind() {
                OptKind::Int => format!("need_int V {} {}", o.int_range().0, o.int_range().1),
                _ => format!("need_text V {} {}", o.text_max(), if o.word { "word" } else { "text" }),
            };
            let script = format!("die() {{ exit 64; }}\n{}\nV=$1\n{call}", &RUNNER[at..end]);
            let ran = std::process::Command::new("bash").env("LC_ALL", "C.UTF-8").args(["-c", &script, "x", &o.default_text()]).status().unwrap().success();
            assert_eq!(ran, good, "runner, default {default}{more}");
            let mut g = game();
            g.options.insert("extra".into(), o);
            let c = crate::manifest::Catalog { root: Default::default(), runtimes: [("r".to_string(), rt())].into() };
            let bad = c.problems(&g).iter().any(|e| e.contains("options.extra"));
            assert_eq!(!bad, good, "check, default {default}{more}");
        }
    }
}
