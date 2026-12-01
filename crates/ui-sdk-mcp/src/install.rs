//! `ui-sdk-mcp install`: what has to change in a Tauri app to connect it, shown as a diff and
//! written only if confirmed. It also prints the MCP configuration.
//!
//! It touches four places: the dependency with the `agent` feature (`src-tauri/Cargo.toml`), the
//! `.plugin(...)` in the `tauri::Builder`, `ui-sdk:default` in a capability of those windows and
//! `connect(agent)` in the frontend entry (plus `tauri-plugin-ui-sdk-api` in `package.json`).
//!
//! When in doubt it does not write: it says so, to be done by hand. Each edit is checked
//! afterwards (the file is still valid and the change landed where it should), line endings are
//! kept, and a file that cannot be read stops the install. It only writes inside the app folder
//! and never through a link (hard links only on Unix; except the Codex configuration, which belongs to the user).
//!
//! The dependencies are the published ones (crates.io and npm). `--repo` replaces them with those
//! of a clone of the repo, to develop the bridge; only then are paths of this machine written.

use std::{
    io::{BufRead, Write},
    path::{Path, PathBuf},
};

use serde_json::{Value, json};

const USAGE: &str = "usage: ui-sdk-mcp install <app folder> [--webviews main,other] [--yes] \
[--write-mcp claude|codex] [--repo <clone of tauri-plugin-ui-sdk>]";

struct Options {
    app: PathBuf,
    webviews: Vec<String>,
    yes: bool,
    write_mcp: Vec<String>,
    /// With `--repo`, the dependencies point to this clone instead of the registry.
    repo: Option<PathBuf>,
}

/// A file that changes: its path, what it will contain, the diff that is shown and the folder it
/// cannot leave (`None`: the Codex configuration, which belongs to the user).
struct Change {
    path: PathBuf,
    new: String,
    diff: String,
    within: Option<PathBuf>,
}

/// What is going to be written and what has to be done by hand.
#[derive(Default)]
struct Plan {
    changes: Vec<Change>,
    manual: Vec<String>,
}

/// The version that is installed (`^`): that of this binary, which is published together with
/// the plugin and the npm package.
const VERSION: &str = env!("CARGO_PKG_VERSION");
impl Plan {
    /// A change, if the file is inside `within` (the app), is not a link and its diff can be
    /// shown; otherwise it goes to the manual steps with `howto`. `None`: a user file outside the
    /// app (Codex). Returns whether it was accepted.
    fn change(
        &mut self,
        within: Option<&Path>,
        path: PathBuf,
        old: String,
        new: String,
        howto: &str,
    ) -> bool {
        let checked = within
            .map_or(Ok(()), |app| inside(app, &path))
            .and_then(|()| diff(&old, &new).ok_or("the change is too big to show"));
        match checked {
            Ok(diff) => {
                let within = within.map(Path::to_path_buf);
                self.changes.push(Change {
                    path,
                    new,
                    diff,
                    within,
                });
                true
            }
            Err(why) => {
                let path = path.display();
                self.manual
                    .push(format!("{path}: {why}; left untouched. {howto}"));
                false
            }
        }
    }
}

/// That `path` is inside `app` (already canonical) once links and `..` are resolved, and that it
/// is not a link: writing would follow it.
fn inside(app: &Path, path: &Path) -> Result<(), &'static str> {
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            return Err("it is a symlink");
        }
        // A hard link is also the file of some other place.
        #[cfg(unix)]
        if std::os::unix::fs::MetadataExt::nlink(&meta) > 1 {
            return Err("it has another hard link");
        }
    }
    let dir = path
        .parent()
        .and_then(|d| d.canonicalize().ok())
        .ok_or("its folder does not exist")?;
    if dir.starts_with(app) {
        Ok(())
    } else {
        Err("it is outside the app folder")
    }
}

/// Tauri labels: letters, digits, `-`, `/`, `:` and `_`.
fn label_ok(w: &str) -> bool {
    !w.is_empty()
        && w.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '/' | ':' | '_'))
}

fn options(args: &[String]) -> Result<Options, String> {
    let mut app = None;
    let mut webviews = vec!["main".to_owned()];
    let mut yes = false;
    let mut write_mcp = Vec::new();
    let mut repo = None;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let mut value = || args.next().cloned().ok_or(USAGE);
        match arg.as_str() {
            "--webviews" => {
                webviews = value()?.split(',').map(|w| w.trim().to_owned()).collect();
                if !webviews.iter().all(|w| label_ok(w)) {
                    return Err(
                        "--webviews: Tauri labels (letters, digits, - / : _) separated by commas"
                            .into(),
                    );
                }
            }
            "--yes" => yes = true,
            "--write-mcp" => match value()?.as_str() {
                which @ ("claude" | "codex") => write_mcp.push(which.to_owned()),
                _ => return Err("--write-mcp: claude or codex".into()),
            },
            "--repo" => repo = Some(PathBuf::from(value()?)),
            _ if app.is_none() && !arg.starts_with("--") => app = Some(PathBuf::from(arg)),
            _ => return Err(USAGE.into()),
        }
    }
    // Everything written has to stay inside this path, with links already resolved.
    let app = app
        .ok_or(USAGE)?
        .canonicalize()
        .map_err(|e| format!("the app folder: {e}"))?;
    let repo = match repo {
        None => None,
        Some(repo) => {
            let repo = repo
                .canonicalize()
                .ok()
                .filter(|r| r.join("crates/tauri-plugin-ui-sdk/Cargo.toml").is_file())
                .ok_or("--repo: not a clone of tauri-plugin-ui-sdk")?;
            if slash(&repo).contains(['"', '\'', '\n']) {
                return Err("the --repo path has quotes or line breaks".into());
            }
            Some(repo)
        }
    };
    if !app.join("src-tauri/Cargo.toml").is_file() {
        return Err(format!("{} has no src-tauri/Cargo.toml", app.display()));
    }
    Ok(Options {
        app,
        webviews,
        yes,
        write_mcp,
        repo,
    })
}

/// A path for a configuration file: with `/`, and without the `\\?\` of `canonicalize` on Windows.
fn slash(path: &Path) -> String {
    let s = path.display().to_string();
    s.strip_prefix(r"\\?\").unwrap_or(&s).replace('\\', "/")
}

/// The contents, `None` if it does not exist. Any other failure (e.g. not UTF-8) stops
/// everything: treating it as empty would overwrite what is there without showing it in the diff.
fn read(path: &Path) -> Result<Option<String>, String> {
    match std::fs::read_to_string(path) {
        Ok(s) => Ok(Some(s)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!(
            "cannot read {}: {e} (is it not UTF-8?)",
            path.display()
        )),
    }
}

/// The file's line ending, so that the new content does not change it.
fn eol(text: &str) -> &'static str {
    if text.contains("\r\n") { "\r\n" } else { "\n" }
}

/// `text` with `lines` inserted after the first line that satisfies `after`, with its line ending.
fn insert_after(text: &str, after: impl Fn(&str) -> bool, lines: &[String]) -> Option<String> {
    let eol = eol(text);
    let mut out = String::new();
    let mut done = false;
    for line in text.split_inclusive('\n') {
        out.push_str(line);
        if !done && after(line.trim_end_matches(['\r', '\n'])) {
            if !line.ends_with('\n') {
                out.push_str(eol);
            }
            for l in lines {
                out.push_str(l);
                out.push_str(eol);
            }
            done = true;
        }
    }
    done.then_some(out)
}

/// A line of code, not counting comment lines.
fn code(line: &str) -> bool {
    let t = line.trim_start();
    !(t.starts_with("//") || t.starts_with('*') || t.starts_with("/*") || t.starts_with('#'))
}

fn cargo(o: &Options, plan: &mut Plan) -> Result<(), String> {
    let path = o.app.join("src-tauri/Cargo.toml");
    let old = read(&path)?.unwrap_or_default();
    let has = old.lines().any(|l| {
        let l = l.trim_start();
        l.strip_prefix("tauri-plugin-ui-sdk")
            .is_some_and(|rest| rest.starts_with([' ', '=', '.']))
            || l.starts_with("[dependencies.tauri-plugin-ui-sdk]")
    });
    if has {
        plan.manual.push("src-tauri/Cargo.toml already has tauri-plugin-ui-sdk: left untouched (check that it has the `agent` feature).".into());
        return Ok(());
    }
    let dep = match &o.repo {
        Some(repo) => format!(
            "tauri-plugin-ui-sdk = {{ path = \"{}\", features = [\"agent\"] }}",
            slash(&repo.join("crates/tauri-plugin-ui-sdk"))
        ),
        None => {
            format!("tauri-plugin-ui-sdk = {{ version = \"{VERSION}\", features = [\"agent\"] }}")
        }
    };
    match insert_after(
        &old,
        |l| l.trim() == "[dependencies]",
        std::slice::from_ref(&dep),
    ) {
        Some(new) => {
            let howto = format!("Add to [dependencies]:\n  {dep}");
            plan.change(Some(&o.app), path, old, new, &howto);
        }
        None => plan.manual.push(format!(
            "Add to src-tauri/Cargo.toml, in [dependencies]:\n  {dep}"
        )),
    }
    Ok(())
}

/// The `.plugin(...)` lines, as rustfmt leaves them.
fn plugin_lines(webviews: &[String], indent: &str) -> Vec<String> {
    if webviews == ["main"] {
        return vec![format!("{indent}.plugin(tauri_plugin_ui_sdk::init())")];
    }
    let list: Vec<String> = webviews.iter().map(|w| format!("\"{w}\"")).collect();
    vec![
        format!("{indent}.plugin("),
        format!("{indent}    tauri_plugin_ui_sdk::Builder::default()"),
        format!("{indent}        .webviews([{}])", list.join(", ")),
        format!("{indent}        .build(),"),
        format!("{indent})"),
    ]
}

/// The `.plugin(...)` after the line that starts the Builder: `tauri::Builder::default()` at the
/// start of the line or after an `=`, never in a comment or inside a string.
fn add_plugin(old: &str, webviews: &[String]) -> Option<String> {
    const BUILDER: &str = "tauri::Builder::default()";
    let starts = |l: &str| {
        let t = l.trim_start();
        code(l)
            && (t.starts_with(BUILDER)
                || t.split_once(BUILDER).is_some_and(|(before, _)| {
                    before.trim_end().ends_with('=') && !before.contains('"')
                }))
            && l.trim_end().ends_with(BUILDER)
    };
    let line = old.lines().find(|l| starts(l))?;
    let indent: String = line.chars().take_while(|c| c.is_whitespace()).collect();
    let indent = if line.trim_start().starts_with(BUILDER) {
        format!("{indent}    ")
    } else {
        format!("{indent}        ")
    };
    insert_after(old, starts, &plugin_lines(webviews, &indent))
}

fn rust(o: &Options, plan: &mut Plan) -> Result<(), String> {
    for name in ["lib.rs", "main.rs"] {
        let path = o.app.join("src-tauri/src").join(name);
        let Some(old) = read(&path)? else { continue };
        let registered = old.lines().any(|l| {
            code(l)
                && (l.contains("tauri_plugin_ui_sdk::init(")
                    || l.contains("tauri_plugin_ui_sdk::Builder"))
        });
        if registered {
            plan.manual.push(format!("src-tauri/src/{name} already registers the plugin: left untouched (check that the window list is {:?}).", o.webviews));
            return Ok(());
        }
        if let Some(new) = add_plugin(&old, &o.webviews) {
            let lines = plugin_lines(&o.webviews, "    ").join("\n");
            plan.change(
                Some(&o.app),
                path,
                old,
                new,
                &format!("Add to the Builder:\n{lines}"),
            );
            return Ok(());
        }
    }
    let lines = plugin_lines(&o.webviews, "    ").join("\n");
    plan.manual.push(format!("Found no line ending in `tauri::Builder::default()` in src-tauri/src/lib.rs or main.rs. Add to the Builder:\n{lines}"));
    Ok(())
}

/// `ui-sdk:default` in one capability per requested window, without touching those that load
/// remote content. Warns if the chosen one covers more windows.
fn capabilities(o: &Options, plan: &mut Plan) -> Result<(), String> {
    let dir = o.app.join("src-tauri/capabilities");
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .collect();
    files.sort();
    let mut covered: Vec<String> = Vec::new();
    let granted = |p: &Value| p == "ui-sdk:default" || p["identifier"] == "ui-sdk:default";
    for path in files {
        let Some(old) = read(&path)? else { continue };
        let Ok(cap) = serde_json::from_str::<Value>(&old) else {
            continue;
        };
        let windows: Vec<&str> = cap["windows"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let mine: Vec<String> = o
            .webviews
            .iter()
            .filter(|w| !covered.contains(w) && windows.iter().any(|x| x == w))
            .cloned()
            .collect();
        if mine.is_empty() {
            continue;
        }
        let name = path.display();
        if cap.get("remote").is_some() {
            plan.manual.push(format!("{name} loads remote content: left untouched. Give \"ui-sdk:default\" to {mine:?} in a local-only capability."));
            continue;
        }
        covered.extend(mine.iter().cloned());
        let extra: Vec<&&str> = windows
            .iter()
            .filter(|w| !o.webviews.iter().any(|x| x == **w))
            .collect();
        if !extra.is_empty() {
            plan.manual.push(format!("{name} also covers {extra:?}: they get \"ui-sdk:default\" too, although the plugin only lets the listed ones connect."));
        }
        if cap["permissions"]
            .as_array()
            .is_some_and(|p| p.iter().any(granted))
        {
            continue;
        }
        // Text, not rewritten JSON: this way the diff is one line and the formatting is kept.
        let new = old.find("\"permissions\"").and_then(|at| {
            let open = at + old[at..].find('[')?;
            let new = format!(
                "{}\"ui-sdk:default\", {}",
                &old[..=open],
                old[open + 1..].trim_start()
            );
            let after: Value = serde_json::from_str(&new).ok()?;
            let ok = after["permissions"].as_array()?.iter().any(granted)
                && after["windows"] == cap["windows"];
            ok.then_some(new)
        });
        match new {
            Some(new) => {
                let howto = format!("Give \"ui-sdk:default\" to {mine:?} in a local capability.");
                plan.change(Some(&o.app), path, old, new, &howto);
            }
            None => plan.manual.push(format!(
                "Add \"ui-sdk:default\" to the permissions of {name}"
            )),
        }
    }
    let missing: Vec<&String> = o.webviews.iter().filter(|w| !covered.contains(w)).collect();
    if !missing.is_empty() {
        plan.manual.push(format!("No local capability in src-tauri/capabilities names {missing:?} (\"*\" does not count): give them one with \"ui-sdk:default\"."));
    }
    Ok(())
}

/// The app's UI SDK package (`vue`, `react`…), to import `createAgent`.
fn framework(package: &Value) -> Option<&'static str> {
    let deps = &package["dependencies"];
    ["vue", "react", "svelte", "solid", "web"]
        .into_iter()
        .find(|f| deps.get(format!("@ui-sdk/{f}")).is_some())
}

fn identifier(s: &str) -> bool {
    let mut chars = s.chars();
    chars
        .next()
        .is_some_and(|c| c.is_alphabetic() || c == '_' || c == '$')
        && chars.all(|c| c.is_alphanumeric() || c == '_' || c == '$')
}

/// The entry with `connect(agent)` at the end. Uses the top-level `const … = createAgent(` there
/// is; if there is none and `createAgent` does not appear, creates one. New imports go at the very
/// top (they are hoisted anyway), so multi-line ones need not be understood.
fn add_connect(old: &str, fw: &str) -> Result<String, String> {
    let api = "\"tauri-plugin-ui-sdk-api\"";
    let eol = eol(old);
    let agents: Vec<String> = old
        .lines()
        .filter_map(|l| {
            let rest = l
                .strip_prefix("export ")
                .unwrap_or(l)
                .strip_prefix("const ")?;
            let (name, value) = rest.split_once('=')?;
            let name = name.split(':').next()?.trim();
            (value.trim_start().starts_with("createAgent(") && identifier(name))
                .then(|| name.to_owned())
        })
        .collect();
    let mut imports = Vec::new();
    let agent = match agents.as_slice() {
        [name] => name.clone(),
        [] if !old.contains("createAgent") => {
            imports.push(format!(
                "import {{ createAgent }} from \"@ui-sdk/{fw}/agent\""
            ));
            "createAgent()".into()
        }
        _ => return Err("there is not exactly one top-level `const … = createAgent(`".into()),
    };
    let mut new = old.to_owned();
    // `connect` in a one-line import of the package, or in a new one.
    let line = old.lines().find(|l| {
        l.starts_with("import {")
            && l.trim_end()
                .trim_end_matches(';')
                .ends_with(&format!("from {api}"))
    });
    match line {
        Some(line) => {
            let inner = line
                .split_once('{')
                .and_then(|(_, r)| r.split_once('}'))
                .map(|(i, _)| i)
                .unwrap_or_default();
            let mut names: Vec<&str> = inner
                .split(',')
                .map(str::trim)
                .filter(|n| !n.is_empty())
                .collect();
            names.push("connect");
            new = new.replacen(
                line,
                &format!("import {{ {} }} from {api}", names.join(", ")),
                1,
            );
        }
        None if old.contains("tauri-plugin-ui-sdk-api") => {
            return Err("it already imports tauri-plugin-ui-sdk-api some other way".into());
        }
        None => imports.push(format!("import {{ connect }} from {api}")),
    }
    let mut top: String = imports.iter().map(|i| format!("{i}{eol}")).collect();
    top.push_str(&new);
    let mut new = top;
    if !new.ends_with('\n') {
        new.push_str(eol);
    }
    new.push_str(&format!(
        "connect({agent}).catch((e) => console.error(\"ui-sdk:\", e)){eol}"
    ));
    Ok(new)
}

fn frontend(o: &Options, plan: &mut Plan) -> Result<(), String> {
    let path = o.app.join("package.json");
    let guest = o.repo.as_ref().map(|r| r.join("guest-js"));
    let spec = guest
        .as_ref()
        .map_or(format!("^{VERSION}"), |g| format!("file:{}", slash(g)));
    let Some(old) = read(&path)? else {
        plan.manual.push("There is no package.json: add tauri-plugin-ui-sdk-api and call connect(agent) in the page.".into());
        return Ok(());
    };
    let Ok(package) = serde_json::from_str::<Value>(&old) else {
        plan.manual.push("Cannot read package.json as JSON: add tauri-plugin-ui-sdk-api and call connect(agent) in the page.".into());
        return Ok(());
    };
    if package["dependencies"]
        .get("tauri-plugin-ui-sdk-api")
        .is_none()
    {
        let dep = format!("    \"tauri-plugin-ui-sdk-api\": \"{spec}\",");
        let new = insert_after(
            &old,
            |l| l.trim() == "\"dependencies\": {",
            std::slice::from_ref(&dep),
        )
        .filter(|new| {
            serde_json::from_str::<Value>(new)
                .is_ok_and(|p| p["dependencies"].get("tauri-plugin-ui-sdk-api").is_some())
        });
        match new {
            Some(new) => {
                let howto =
                    format!("Add to its dependencies \"tauri-plugin-ui-sdk-api\": \"{spec}\".");
                plan.change(Some(&o.app), path, old, new, &howto);
            }
            None => plan.manual.push(format!(
                "Add to the dependencies in package.json: \"tauri-plugin-ui-sdk-api\": \"{spec}\""
            )),
        }
    }
    if let Some(guest) = guest.filter(|g| !g.join("dist/index.js").is_file()) {
        plan.manual.push(format!(
            "Build the page package: npm --prefix {} ci && npm --prefix {0} run build",
            slash(&guest)
        ));
    }

    let Some(fw) = framework(&package) else {
        plan.manual.push("package.json has none of @ui-sdk/vue, react, svelte, solid or web: install the one for your framework and call connect(createAgent()) in the page.".into());
        return Ok(());
    };
    let howto = format!(
        "Add to the page entry:\n  import {{ connect }} from \"tauri-plugin-ui-sdk-api\"\n  connect(agent)   // the `agent` from createAgent (from \"@ui-sdk/{fw}/agent\")"
    );
    let html = read(&o.app.join("index.html"))?.unwrap_or_default();
    let entry = html.find("<script type=\"module\" src=\"/").and_then(|at| {
        let rest = &html[at + "<script type=\"module\" src=\"/".len()..];
        Some(o.app.join(&rest[..rest.find('"')?]))
    });
    let Some(path) = entry.filter(|p| p.is_file()) else {
        plan.manual
            .push(format!("Found no page entry in index.html. {howto}"));
        return Ok(());
    };
    let old = read(&path)?.unwrap_or_default();
    if old.lines().any(|l| code(l) && l.contains("connect("))
        && old.contains("tauri-plugin-ui-sdk-api")
    {
        plan.manual.push(format!(
            "{} already calls connect(): left untouched.",
            path.display()
        ));
        return Ok(());
    }
    match add_connect(&old, fw) {
        Ok(new) => {
            let fresh = !old.contains("createAgent");
            let shown = path.display().to_string();
            if plan.change(Some(&o.app), path, old, new, &howto) && fresh {
                plan.manual.push(format!("{shown} created no agent: a new one is connected, without `allow`. If your app creates it in another file, connect that one."));
            }
        }
        Err(why) => plan
            .manual
            .push(format!("{}: {why}. {howto}", path.display())),
    }
    Ok(())
}

/// Line diff (LCS), with two lines of context. `None` if what changes, after removing the common
/// start and end, would need a table of more than 4 million cells (about 16 MB).
fn diff(old: &str, new: &str) -> Option<String> {
    let (all_a, all_b): (Vec<&str>, Vec<&str>) = (old.lines().collect(), new.lines().collect());
    let head = all_a.iter().zip(&all_b).take_while(|(x, y)| x == y).count();
    let tail = all_a[head..]
        .iter()
        .rev()
        .zip(all_b[head..].iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let (a, b) = (
        &all_a[head..all_a.len() - tail],
        &all_b[head..all_b.len() - tail],
    );
    if (a.len() + 1).saturating_mul(b.len() + 1) > 4_000_000 {
        return None;
    }
    let mut lcs = vec![vec![0u32; b.len() + 1]; a.len() + 1];
    for i in (0..a.len()).rev() {
        for j in (0..b.len()).rev() {
            lcs[i][j] = if a[i] == b[j] {
                lcs[i + 1][j + 1] + 1
            } else {
                lcs[i + 1][j].max(lcs[i][j + 1])
            };
        }
    }
    let mut ops: Vec<(char, &str)> = all_a[..head].iter().map(|l| (' ', *l)).collect();
    let (mut i, mut j) = (0, 0);
    while i < a.len() || j < b.len() {
        if i < a.len() && j < b.len() && a[i] == b[j] {
            ops.push((' ', a[i]));
            (i, j) = (i + 1, j + 1);
        } else if i < a.len() && (j == b.len() || lcs[i + 1][j] >= lcs[i][j + 1]) {
            ops.push(('-', a[i]));
            i += 1;
        } else {
            ops.push(('+', b[j]));
            j += 1;
        }
    }
    ops.extend(all_a[all_a.len() - tail..].iter().map(|l| (' ', *l)));
    let near = |k: usize| {
        ops[k.saturating_sub(2)..(k + 3).min(ops.len())]
            .iter()
            .any(|o| o.0 != ' ')
    };
    let mut out = String::new();
    let mut gap = false;
    for (k, (op, line)) in ops.iter().enumerate() {
        if near(k) {
            if gap {
                out.push_str("  …\n");
            }
            out.push_str(&format!("{op} {line}\n"));
            gap = false;
        } else {
            gap = !out.is_empty();
        }
    }
    Some(out)
}

/// Shows the changes and writes them if the user says yes (or with `--yes`).
fn apply(changes: &[Change], yes: bool, what: &str) -> Result<(), String> {
    if changes.is_empty() {
        println!("{what}: nothing to change.");
        return Ok(());
    }
    for c in changes {
        println!("--- {}\n{}", c.path.display(), c.diff);
    }
    if !yes {
        print!("Write these changes ({what})? [y/N] ");
        std::io::stdout().flush().ok();
        let mut answer = String::new();
        std::io::stdin().lock().read_line(&mut answer).ok();
        if !matches!(answer.trim(), "y" | "Y" | "yes" | "Yes") {
            println!("Nothing was written.");
            return Ok(());
        }
    }
    let mut written = Vec::new();
    for c in changes {
        // Again right before writing: something may have changed while asking (a window of
        // microseconds remains; closing it would need O_NOFOLLOW or openat).
        let done = match &c.within {
            Some(app) => inside(app, &c.path)
                .map_err(std::io::Error::other)
                .and_then(|()| std::fs::write(&c.path, &c.new)),
            None => c
                .path
                .parent()
                .map_or(Ok(()), std::fs::create_dir_all)
                .and_then(|()| std::fs::write(&c.path, &c.new)),
        };
        if let Err(e) = done {
            return Err(format!(
                "{}: {e}. Written before the failure: {written:?}",
                c.path.display()
            ));
        }
        written.push(c.path.display().to_string());
    }
    println!("Written.");
    Ok(())
}

/// The name the app announces itself with (`productName`), for `UI_SDK_APP`.
fn app_name(o: &Options) -> Option<String> {
    let conf: Value =
        serde_json::from_str(&read(&o.app.join("src-tauri/tauri.conf.json")).ok()??).ok()?;
    conf["productName"].as_str().map(str::to_owned)
}

/// An argument to paste in the terminal as is. With nothing unusual, as is: that way it works in
/// bash, PowerShell and `cmd.exe`. Otherwise single quotes, in which neither the Unix shell nor
/// PowerShell substitutes anything (`$(...)`, `$x`, backticks); PowerShell also closes them with
/// ‘ ’ ‚ ‛.
fn quote(s: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "_./:=@+-".contains(c);
    if !s.is_empty() && s.chars().all(plain) {
        s.to_owned()
    } else if cfg!(windows) {
        let mut out = String::from("'");
        for c in s.chars() {
            if matches!(c, '\'' | '\u{2018}' | '\u{2019}' | '\u{201a}' | '\u{201b}') {
                out.push(c);
            }
            out.push(c);
        }
        out + "'"
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}

fn mcp(o: &Options) -> Result<(), String> {
    // Installed with `cargo install`, it is on the PATH; the path on this machine, only with
    // `--repo`.
    let exe = match o.repo {
        Some(_) => slash(&std::env::current_exe().map_err(|e| e.to_string())?),
        None => "ui-sdk-mcp".to_owned(),
    };
    let name = app_name(o);
    println!("\nMCP configuration (pick an app with UI_SDK_APP if several are open):\n");
    let claude_env = name.as_ref().map_or(String::new(), |n| {
        format!(" -e {}", quote(&format!("UI_SDK_APP={n}")))
    });
    let line = format!("claude mcp add ui-sdk{claude_env} -- {}", quote(&exe));
    // With quotes, on Windows it works in PowerShell but not in `cmd.exe`.
    let shell = if cfg!(windows) && line.contains('\'') {
        " (PowerShell)"
    } else {
        ""
    };
    println!("Claude Code{shell}:\n  {line}\n");
    let mut server = json!({ "command": exe });
    if let Some(n) = &name {
        server["env"] = json!({ "UI_SDK_APP": n });
    }
    let codex_env = name.as_ref().map_or(String::new(), |n| {
        format!("env = {{ UI_SDK_APP = {} }}\n", json!(n))
    });
    let codex = format!(
        "[mcp_servers.ui-sdk]\ncommand = {}\n{codex_env}",
        json!(exe)
    );
    println!("Codex (~/.codex/config.toml):\n{codex}");

    let mut plan = Plan::default();
    for which in &o.write_mcp {
        if which == "claude" {
            let path = o.app.join(".mcp.json");
            let old = read(&path)?.unwrap_or_default();
            let mut config: Value = if old.trim().is_empty() {
                json!({})
            } else {
                serde_json::from_str(&old).map_err(|e| format!("{}: {e}", path.display()))?
            };
            let servers = config
                .as_object_mut()
                .map(|c| c.entry("mcpServers").or_insert_with(|| json!({})))
                .and_then(Value::as_object_mut)
                .ok_or_else(|| format!("{}: not an object with `mcpServers`", path.display()))?;
            if !servers.contains_key("ui-sdk") {
                servers.insert("ui-sdk".into(), server.clone());
                // With the line endings it had.
                let new = (serde_json::to_string_pretty(&config).unwrap_or_default() + "\n")
                    .replace('\n', eol(&old));
                let howto = format!("Add to its `mcpServers`: \"ui-sdk\": {server}");
                plan.change(Some(&o.app), path, old, new, &howto);
            }
        } else {
            let home = std::env::var_os("CODEX_HOME")
                .map(PathBuf::from)
                .or_else(|| {
                    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
                        .map(|h| PathBuf::from(h).join(".codex"))
                });
            let path = home
                .ok_or("cannot find the Codex folder (CODEX_HOME)")?
                .join("config.toml");
            let old = read(&path)?.unwrap_or_default();
            let has = old.lines().any(|l| {
                let l = l.trim().replace(['"', '\'', ' '], "");
                l == "[mcp_servers.ui-sdk]" || l.starts_with("[mcp_servers.ui-sdk.")
            });
            if !has {
                let eol = eol(&old);
                let sep = if old.is_empty() || old.ends_with("\n\n") || old.ends_with("\r\n\r\n") {
                    ""
                } else if old.ends_with('\n') {
                    eol
                } else {
                    "\n\n"
                };
                let new = format!("{old}{sep}{}", codex.replace('\n', eol));
                plan.change(None, path, old, new, "");
            }
        }
    }
    if !o.write_mcp.is_empty() {
        apply(&plan.changes, o.yes, "MCP configuration")?;
        for m in &plan.manual {
            println!("- {m}");
        }
    }
    Ok(())
}

pub fn run(args: &[String]) -> Result<(), String> {
    let o = options(args)?;
    let mut plan = Plan::default();
    cargo(&o, &mut plan)?;
    rust(&o, &mut plan)?;
    capabilities(&o, &mut plan)?;
    frontend(&o, &mut plan)?;
    apply(&plan.changes, o.yes, "app")?;
    if !plan.manual.is_empty() {
        println!("\nNotes and manual steps:");
        for m in &plan.manual {
            println!("- {m}");
        }
    }
    println!(
        "\nNext: `npm install` in the app and start it with UI_SDK_AGENT=1. To ask the person \
         before irreversible steps, use `allow` with `confirm` and \"ui-sdk:allow-confirm\" \
         (README, \"Confirm what cannot be undone\")."
    );
    println!(
        "\nImportant: with the `agent` feature compiled in, any process of your user can turn \
         the bridge on with UI_SDK_AGENT=1 and drive the app. Keep it out of the builds you \
         ship: declare the dependency without `features`, add to src-tauri/Cargo.toml\n  \
         [features]\n  agent = [\"tauri-plugin-ui-sdk/agent\"]\nand build with `--features agent` \
         only where you want the agent (README, \"What it does not protect\")."
    );
    mcp(&o)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plugin_is_not_inserted_in_comment_or_string() {
        let src = "// Here tauri::Builder::default()\nfn main() {\n    let s = \"uses tauri::Builder::default()\";\n    tauri::Builder::default()\n        .run(ctx);\n}\n";
        let new = add_plugin(src, &["main".into()]).unwrap();
        assert!(new.contains("    tauri::Builder::default()\n        .plugin(tauri_plugin_ui_sdk::init())\n        .run(ctx);"), "{new}");
        assert!(new.starts_with("// Here tauri::Builder::default()\nfn main() {\n    let s = \"uses tauri::Builder::default()\";\n"));
    }

    #[test]
    fn insert_keeps_crlf_line_endings() {
        let toml = "[package]\r\nname = \"app\"\r\n\r\n[dependencies]\r\ntauri = \"2\"\r\n";
        let new = insert_after(toml, |l| l == "[dependencies]", &["x = 1".into()]).unwrap();
        assert_eq!(
            new,
            "[package]\r\nname = \"app\"\r\n\r\n[dependencies]\r\nx = 1\r\ntauri = \"2\"\r\n"
        );
    }

    #[test]
    fn connect_uses_top_level_agent_or_leaves_it_manual() {
        let typed = "import { confirm } from \"tauri-plugin-ui-sdk-api\"\nexport const agent: Agent = createAgent({ allow })\n";
        let new = add_connect(typed, "vue").unwrap();
        assert!(
            new.contains("import { confirm, connect } from \"tauri-plugin-ui-sdk-api\""),
            "{new}"
        );
        assert!(
            new.ends_with("connect(agent).catch((e) => console.error(\"ui-sdk:\", e))\n"),
            "{new}"
        );
        assert_eq!(new.matches("createAgent").count(), 1);
        // Inside a function it is not top level: no guessing.
        let inner = "function start() {\n  const agent = createAgent()\n}\n";
        assert!(add_connect(inner, "vue").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn only_writes_inside_app_and_never_through_link() {
        let base = std::env::temp_dir().join(format!("ui-sdk-inside-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("app/src")).unwrap();
        std::fs::create_dir_all(base.join("outside")).unwrap();
        std::fs::write(base.join("outside/profile.sh"), "").unwrap();
        std::os::unix::fs::symlink(base.join("outside/profile.sh"), base.join("app/Cargo.toml"))
            .unwrap();
        std::os::unix::fs::symlink(base.join("outside"), base.join("app/dir")).unwrap();
        std::fs::hard_link(base.join("outside/profile.sh"), base.join("app/hard.json")).unwrap();
        let app = base.join("app").canonicalize().unwrap();
        assert!(inside(&app, &app.join("src/main.ts")).is_ok());
        assert!(inside(&app, &app.join("Cargo.toml")).is_err(), "symlink");
        assert!(
            inside(&app, &app.join("../outside/profile.sh")).is_err(),
            ".."
        );
        assert!(
            inside(&app, &app.join("dir/profile.sh")).is_err(),
            "symlinked folder"
        );
        assert!(inside(&app, &app.join("hard.json")).is_err(), "hard link");
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn diff_of_huge_file_does_not_need_huge_table() {
        let big: String = (0..30_000).map(|i| format!("line {i}\n")).collect();
        // One insertion in the middle: only what changes is compared.
        let one = big.replacen("line 15000\n", "line 15000\nnew\n", 1);
        let shown = diff(&big, &one).unwrap();
        assert_eq!(shown.lines().filter(|l| l.starts_with('+')).count(), 1);
        // Changes at the start and the end: the whole middle, too much for the table.
        assert!(diff(&big, &format!("top\n{big}bottom\n")).is_none());
    }

    proptest::proptest! {
        /// `capabilities` never grants `ui-sdk:default` to a capability with `remote` or only
        /// matching via `"*"`, regardless of the mix of capability files in the app.
        #[test]
        fn capabilities_never_grants_permission_to_remote_or_wildcard(
            has_remote_main in proptest::bool::ANY,
            has_wildcard in proptest::bool::ANY,
            has_local_overlay in proptest::bool::ANY,
            extra_windows in proptest::collection::vec("[a-z]{3,8}", 0..3),
        ) {
            let base = std::env::temp_dir().join(format!(
                "ui-sdk-cap-{}-{has_remote_main}-{has_wildcard}-{has_local_overlay}-{}",
                std::process::id(),
                extra_windows.len()
            ));
            let _ = std::fs::remove_dir_all(&base);
            let caps = base.join("src-tauri/capabilities");
            std::fs::create_dir_all(&caps).unwrap();
            if has_remote_main {
                let mut wins = vec!["main".to_owned()];
                wins.extend(extra_windows.iter().cloned());
                std::fs::write(
                    caps.join("01-remote.json"),
                    json!({
                        "identifier": "remote",
                        "windows": wins,
                        "remote": { "urls": ["https://example.com/*"] },
                        "permissions": ["core:default"]
                    })
                    .to_string(),
                )
                .unwrap();
            }
            if has_wildcard {
                std::fs::write(
                    caps.join("02-wild.json"),
                    json!({
                        "identifier": "wild",
                        "windows": ["*"],
                        "permissions": ["core:default"]
                    })
                    .to_string(),
                )
                .unwrap();
            }
            if has_local_overlay {
                std::fs::write(
                    caps.join("03-overlay.json"),
                    json!({
                        "identifier": "overlay",
                        "windows": ["overlay"],
                        "permissions": ["core:default"]
                    })
                    .to_string(),
                )
                .unwrap();
            }
            let app = base.canonicalize().unwrap();
            let opts = Options {
                app,
                webviews: vec!["main".into(), "overlay".into()],
                yes: true,
                write_mcp: Vec::new(),
                repo: None,
            };
            let mut plan = Plan::default();
            capabilities(&opts, &mut plan).unwrap();
            for change in &plan.changes {
                let name = change.path.file_name().unwrap().to_str().unwrap();
                proptest::prop_assert_ne!(name, "01-remote.json", "modified remote capability");
                proptest::prop_assert_ne!(name, "02-wild.json", "modified wildcard capability");
            }
            proptest::prop_assert_eq!(plan.changes.len(), usize::from(has_local_overlay));
            let _ = std::fs::remove_dir_all(&base);
        }

        /// `quote` keeps plain safe tokens unquoted and wraps anything else in single quotes
        /// that round-trip byte-for-byte without unescaped quotes or shell expansion.
        #[test]
        fn quote_neutralizes_shell_metacharacters_for_arbitrary_strings(
            s in "[a-zA-Z0-9 _./:=@+\\-'\"$`;&|<>\\\\\\n\\u{2018}\\u{2019}]{0,40}"
        ) {
            let q = quote(&s);
            let plain = !s.is_empty()
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "_./:=@+-".contains(c));
            if plain {
                proptest::prop_assert_eq!(&q, &s);
            } else {
                proptest::prop_assert!(q.starts_with('\'') && q.ends_with('\''), "{q}");
                #[cfg(not(windows))]
                {
                    let inner = &q[1..q.len() - 1];
                    // Every `'` inside POSIX single quotes must appear exclusively as `'\''`.
                    let unquoted = inner.replace(r"'\''", "\0");
                    proptest::prop_assert!(!unquoted.contains('\''), "raw single quote in {q}");
                    proptest::prop_assert_eq!(unquoted.replace('\0', "'"), s);
                }
            }
        }
    }
}
