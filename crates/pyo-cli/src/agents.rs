//! `pyo agents`: set up AI coding agents in this folder. It writes a Pyo
//! section in the agent instructions file (AGENTS.md, or CLAUDE.md when
//! that's the only one) and the Pyo MCP server in the clients' project
//! config. Nothing outside the folder is touched, and no secrets are
//! written: the clients sign in to the MCP server with OAuth themselves.

use std::{fs, io::IsTerminal, path::Path};

use anyhow::{Context, Result, bail};
use jsonc_parser::cst::{CstInputValue, CstRootNode};
use serde_json::{Map, Value};

use crate::{config, ui};

const START: &str = "<!-- pyo:start -->";
const END: &str = "<!-- pyo:end -->";
const DOCS: &str = "https://pyo.dev/llms.txt";

/// A coding agent whose MCP config `pyo agents` can write.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum Client {
    /// Claude Code: .mcp.json
    Claude,
    /// Cursor: .cursor/mcp.json
    Cursor,
    /// VS Code: .vscode/mcp.json
    Vscode,
    /// Codex: .codex/config.toml
    Codex,
}

const CLIENTS: [Client; 4] = [
    Client::Claude,
    Client::Cursor,
    Client::Vscode,
    Client::Codex,
];

impl Client {
    fn label(self) -> &'static str {
        match self {
            Client::Claude => "Claude Code",
            Client::Cursor => "Cursor",
            Client::Vscode => "VS Code",
            Client::Codex => "Codex",
        }
    }

    /// Its config file, in the project folder.
    fn file(self) -> &'static str {
        match self {
            Client::Claude => ".mcp.json",
            Client::Cursor => ".cursor/mcp.json",
            Client::Vscode => ".vscode/mcp.json",
            Client::Codex => ".codex/config.toml",
        }
    }
}

/// What goes into the files.
pub struct Setup<'a> {
    /// Pyo's address, without a trailing slash.
    pub url: &'a str,
    /// The service pyo.jsonc links, by id.
    pub service: Option<&'a str>,
    pub clients: &'a [Client],
}

impl Setup<'_> {
    fn mcp_url(&self) -> String {
        format!("{}/api/mcp", self.url)
    }
}

/// A file to write: its path in the folder, what it has now and what it gets.
#[derive(Debug)]
pub struct Write {
    pub path: String,
    pub before: Option<String>,
    pub after: String,
}

/// A file left as it is, with what to add to it by hand.
#[derive(Debug)]
pub struct Manual {
    pub path: String,
    pub why: String,
    pub add: String,
}

#[derive(Debug, Default)]
pub struct Plan {
    pub writes: Vec<Write>,
    pub manual: Vec<Manual>,
}

/// One client's config, worked out from its file's text.
#[derive(Debug, PartialEq)]
enum Edit {
    Write(String),
    Same,
    /// Left alone, and why.
    Manual(String),
}

pub fn run(url: Option<&str>, clients: Vec<Client>, yes: bool, dry_run: bool) -> Result<()> {
    let url = match url {
        Some(u) => u.to_owned(),
        None => config::Credentials::load()?
            .url
            .context("No Pyo to point agents to. Sign in first: pyo login, or pass --url.")?,
    };
    let url = url.trim_end_matches('/');
    let file = match config::find()? {
        Some(p) => Some(config::load(&p)?),
        None => None,
    };
    let service = file.as_ref().and_then(|f| f.service.as_deref());
    let picked = !clients.is_empty();
    let clients = if picked || yes || !std::io::stdin().is_terminal() {
        clients
    } else {
        pick()?
    };
    let clients: Vec<Client> = CLIENTS
        .into_iter()
        .filter(|c| clients.contains(c))
        .collect();
    let dir = std::env::current_dir().context("Can't read the current folder")?;
    let setup = Setup {
        url,
        service,
        clients: &clients,
    };
    run_in(&dir, &setup, yes, dry_run)?;
    if !picked && clients.is_empty() {
        println!(
            "{}",
            ui::dim("No MCP config written. Pass --client claude,cursor,vscode,codex to add it.")
        );
    }
    Ok(())
}

/// Ask which clients to set up, by number.
fn pick() -> Result<Vec<Client>> {
    println!(
        "{}",
        ui::bold("Set up the Pyo MCP server for which clients?")
    );
    for (i, c) in CLIENTS.iter().enumerate() {
        println!(
            "  {} {} {}",
            ui::dim(&format!("{:>2}.", i + 1)),
            c.label(),
            ui::dim(c.file())
        );
    }
    loop {
        let a = ui::ask("Numbers, like 1,3 (Enter for none): ")?;
        match picks(&a) {
            Some(v) => return Ok(v),
            None => println!("{}", ui::yellow("Pick from the numbers, split by commas.")),
        }
    }
}

/// "1, 3" as clients. None when a number isn't in the list.
fn picks(a: &str) -> Option<Vec<Client>> {
    a.split([',', ' '])
        .filter(|s| !s.is_empty())
        .map(|s| {
            let n: usize = s.parse().ok()?;
            CLIENTS.get(n.checked_sub(1)?).copied()
        })
        .collect()
}

/// Show what changes in `dir`, ask, and write it.
pub fn run_in(dir: &Path, setup: &Setup, yes: bool, dry_run: bool) -> Result<()> {
    let plan = plan(dir, setup)?;
    for w in &plan.writes {
        let what = if w.before.is_some() { "changes" } else { "new" };
        println!("{} {}", ui::bold(&w.path), ui::dim(&format!("({what})")));
        for line in diff(w.before.as_deref().unwrap_or(""), &w.after) {
            let shown = if line.starts_with('-') {
                ui::red(&line)
            } else {
                ui::green(&line)
            };
            println!("  {shown}");
        }
    }
    for m in &plan.manual {
        println!(
            "{} {}: {}. Add this to it yourself:",
            ui::yellow("!"),
            ui::bold(&m.path),
            m.why
        );
        for line in m.add.lines() {
            println!("    {line}");
        }
    }
    if plan.writes.is_empty() {
        ui::ok("Nothing to change.");
    } else if dry_run {
        println!("{}", ui::dim("Dry run: nothing written."));
        return Ok(());
    } else {
        if !yes && !ui::ask("Write these changes? [y/N] ")?.eq_ignore_ascii_case("y") {
            println!("Nothing written.");
            return Ok(());
        }
        for w in &plan.writes {
            let path = dir.join(&w.path);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(&path, &w.after).with_context(|| format!("Can't write {}", w.path))?;
            ui::ok(&format!("Wrote {}", w.path));
        }
    }
    if setup.clients.contains(&Client::Codex) && !dry_run {
        println!(
            "{}",
            ui::dim(
                "Codex reads .codex/config.toml in trusted projects only. Sign it in with: codex mcp login pyo"
            )
        );
    }
    Ok(())
}

/// What `pyo agents` would write in `dir`.
pub fn plan(dir: &Path, setup: &Setup) -> Result<Plan> {
    let mut plan = Plan::default();
    let name = instructions_file(dir);
    let before = read(&dir.join(name))?;
    let after = with_section(before.as_deref(), &section(setup))
        .with_context(|| format!("{name} isn't changed"))?;
    if before.as_deref() != Some(after.as_str()) {
        plan.writes.push(Write {
            path: name.to_owned(),
            before,
            after,
        });
    }
    let url = setup.mcp_url();
    for &c in setup.clients {
        let path = c.file();
        let before = read(&dir.join(path))?;
        let edit = match c {
            Client::Claude => merge_json(
                before.as_deref(),
                "mcpServers",
                &[("type", "http"), ("url", &url)],
            ),
            Client::Cursor => merge_json(before.as_deref(), "mcpServers", &[("url", &url)]),
            Client::Vscode => merge_json(
                before.as_deref(),
                "servers",
                &[("type", "http"), ("url", &url)],
            ),
            Client::Codex => merge_toml(before.as_deref(), &url),
        };
        match edit {
            Edit::Write(after) => plan.writes.push(Write {
                path: path.to_owned(),
                before,
                after,
            }),
            Edit::Same => {}
            Edit::Manual(why) => plan.manual.push(Manual {
                path: path.to_owned(),
                why,
                add: snippet(c, &url),
            }),
        }
    }
    Ok(plan)
}

/// A file's text, or None when there's no file.
fn read(path: &Path) -> Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(s) => Ok(Some(s)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("Can't read {}", path.display())),
    }
}

/// AGENTS.md, or CLAUDE.md when that's there and AGENTS.md isn't.
fn instructions_file(dir: &Path) -> &'static str {
    if !dir.join("AGENTS.md").exists() && dir.join("CLAUDE.md").exists() {
        "CLAUDE.md"
    } else {
        "AGENTS.md"
    }
}

/// The Pyo section, markers included.
pub fn section(setup: &Setup) -> String {
    let mut s = vec![
        START.to_owned(),
        "## Pyo".into(),
        String::new(),
        format!("This folder deploys to Pyo at {}.", setup.url),
    ];
    s.push(match setup.service {
        Some(id) => format!("pyo.jsonc links it to the service {id}."),
        None => "No service is linked yet. `pyo link` links one. `pyo deploy` makes one from this folder and links it.".into(),
    });
    s.extend(
        [
            "",
            "- Deploy: `pyo deploy`. It applies pyo.jsonc, deploys, and follows the deployment to the end.",
            "- Status: `pyo status` shows the state, live version and domains. `pyo status --json` prints the whole service as JSON.",
            "- Logs: `pyo logs`. Add `-f` to follow, or `--since 10m` for recent lines.",
            "- Build log: `pyo logs --build` shows the latest deployment's build and deploy log.",
            "- Variables: `pyo env list`, `pyo env set KEY=value`, `pyo env set --secret KEY=value`.",
            "- Roll back: `pyo rollback` puts the previous version back.",
            "",
            "When a deploy fails, read `pyo logs --build`, fix the cause in the code or in pyo.jsonc, and run `pyo deploy` again.",
            "",
            "pyo.jsonc has a JSON Schema at https://pyo.dev/schema/pyo.json. Keep secrets out of it: the file is committed.",
        ]
        .map(str::to_owned),
    );
    if !setup.clients.is_empty() {
        let names: Vec<&str> = setup.clients.iter().map(|c| c.label()).collect();
        s.push(String::new());
        s.push(format!(
            "The Pyo MCP server at {} is set up for {}. It signs in with OAuth on first use.",
            setup.mcp_url(),
            and_list(&names)
        ));
    }
    s.push(String::new());
    s.push(format!("Docs: {DOCS}"));
    s.push(END.to_owned());
    s.join("\n")
}

/// "a", "a and b", "a, b and c".
fn and_list(items: &[&str]) -> String {
    match items {
        [] => String::new(),
        [one] => (*one).to_owned(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// `text` with the Pyo section put in: in place of the old one, or at
/// the end. Everything else stays as it is.
fn with_section(text: Option<&str>, section: &str) -> Result<String> {
    let text = text.unwrap_or("");
    if let Some(start) = text.find(START) {
        let Some(end) = text[start..].find(END) else {
            bail!(
                "it has {START} without {END} after it. Add the end marker or remove the start one, then run pyo agents again"
            );
        };
        let end = start + end + END.len();
        return Ok(format!("{}{section}{}", &text[..start], &text[end..]));
    }
    if text.trim().is_empty() {
        return Ok(format!("{section}\n"));
    }
    let sep = if text.ends_with("\n\n") {
        ""
    } else if text.ends_with('\n') {
        "\n"
    } else {
        "\n\n"
    };
    Ok(format!("{text}{sep}{section}\n"))
}

/// The `pyo` server as JSON: `{ "type": "http", "url": ... }`.
fn entry(fields: &[(&str, &str)]) -> Value {
    Value::Object(
        fields
            .iter()
            .map(|(k, v)| ((*k).to_owned(), Value::from(*v)))
            .collect(),
    )
}

/// A JSON config with `<key>.pyo` set to `fields`, keeping every other
/// key and the file's layout. A file that isn't plain JSON is left alone.
fn merge_json(text: Option<&str>, key: &str, fields: &[(&str, &str)]) -> Edit {
    let want = entry(fields);
    let Some(text) = text.filter(|t| !t.trim().is_empty()) else {
        let mut servers = Map::new();
        servers.insert("pyo".into(), want);
        let mut root = Map::new();
        root.insert(key.into(), Value::Object(servers));
        let json = serde_json::to_string_pretty(&Value::Object(root)).unwrap_or_default();
        return Edit::Write(format!("{json}\n"));
    };
    let Ok(v) = serde_json::from_str::<Value>(text) else {
        return Edit::Manual(
            "it isn't plain JSON (it may have comments), so it's left as it is".into(),
        );
    };
    if !v.is_object() || v.get(key).is_some_and(|s| !s.is_object()) {
        return Edit::Manual(format!("its {key} isn't an object, so it's left as it is"));
    }
    if v[key]["pyo"] == want {
        return Edit::Same;
    }
    let Ok(root) = CstRootNode::parse(text, &jsonc_parser::ParseOptions::default()) else {
        return Edit::Manual("it can't be read, so it's left as it is".into());
    };
    let Some(servers) = root
        .object_value()
        .and_then(|o| o.object_value_or_create(key))
    else {
        return Edit::Manual(format!("its {key} isn't an object, so it's left as it is"));
    };
    let value = CstInputValue::Object(
        fields
            .iter()
            .map(|(k, v)| ((*k).to_owned(), CstInputValue::String((*v).to_owned())))
            .collect(),
    );
    match servers.get("pyo") {
        Some(prop) => prop.set_value(value),
        None => {
            servers.append("pyo", value);
        }
    }
    let mut out = root.to_string();
    if !out.ends_with('\n') {
        out.push('\n');
    }
    Edit::Write(out)
}

/// Codex's `[mcp_servers.pyo]`, added at the end of its config. A file
/// that isn't TOML, or names another URL for pyo, is left alone.
fn merge_toml(text: Option<&str>, url: &str) -> Edit {
    let table = codex_table(url);
    let Some(text) = text.filter(|t| !t.trim().is_empty()) else {
        return Edit::Write(table);
    };
    let Ok(have) = toml::from_str::<toml::Table>(text) else {
        return Edit::Manual("it isn't valid TOML, so it's left as it is".into());
    };
    if let Some(pyo) = have.get("mcp_servers").and_then(|m| m.get("pyo")) {
        return match pyo.get("url").and_then(|u| u.as_str()) {
            Some(u) if u == url => Edit::Same,
            _ => Edit::Manual(
                "it has [mcp_servers.pyo] already, with another URL, so it's left as it is".into(),
            ),
        };
    }
    let sep = if text.ends_with('\n') { "\n" } else { "\n\n" };
    let out = format!("{text}{sep}{table}");
    if toml::from_str::<toml::Table>(&out).is_err() {
        return Edit::Manual(
            "its mcp_servers can't take another table, so it's left as it is".into(),
        );
    }
    Edit::Write(out)
}

fn codex_table(url: &str) -> String {
    format!("[mcp_servers.pyo]\nurl = {}\n", Value::from(url))
}

/// What to add by hand to a client's file.
fn snippet(c: Client, url: &str) -> String {
    let json = |key: &str, fields: &[(&str, &str)]| {
        let mut servers = Map::new();
        servers.insert("pyo".into(), entry(fields));
        let mut root = Map::new();
        root.insert(key.into(), Value::Object(servers));
        serde_json::to_string_pretty(&Value::Object(root)).unwrap_or_default()
    };
    match c {
        Client::Claude => json("mcpServers", &[("type", "http"), ("url", url)]),
        Client::Cursor => json("mcpServers", &[("url", url)]),
        Client::Vscode => json("servers", &[("type", "http"), ("url", url)]),
        Client::Codex => format!(
            "{}\nOr add it for every project: codex mcp add pyo --url {url}",
            codex_table(url).trim_end()
        ),
    }
}

/// The lines that change from `before` to `after`: one changed run, as
/// - and + lines.
fn diff(before: &str, after: &str) -> Vec<String> {
    let a: Vec<&str> = before.lines().collect();
    let b: Vec<&str> = after.lines().collect();
    let pre = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let room = a.len().min(b.len()) - pre;
    let suf = a
        .iter()
        .rev()
        .zip(b.iter().rev())
        .take(room)
        .take_while(|(x, y)| x == y)
        .count();
    let removed = a[pre..a.len() - suf].iter().map(|l| format!("- {l}"));
    let added = b[pre..b.len() - suf].iter().map(|l| format!("+ {l}"));
    removed.chain(added).collect()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    const URL: &str = "https://pyo.example.com";

    fn temp(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("pyo-cli-agents-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn setup<'a>(url: &'a str, clients: &'a [Client]) -> Setup<'a> {
        Setup {
            url,
            service: Some("svc_abc"),
            clients,
        }
    }

    fn json(path: &Path) -> Value {
        serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
    }

    #[test]
    fn fresh_folder() {
        let dir = temp("fresh");
        run_in(&dir, &setup(URL, &CLIENTS), true, false).unwrap();
        let md = fs::read_to_string(dir.join("AGENTS.md")).unwrap();
        assert!(
            md.starts_with(START) && md.ends_with(&format!("{END}\n")),
            "{md}"
        );
        assert!(md.contains("Pyo at https://pyo.example.com."), "{md}");
        assert!(md.contains("the service svc_abc"), "{md}");
        assert!(md.contains("pyo logs --build") && md.contains(DOCS), "{md}");
        assert!(
            md.contains("https://pyo.example.com/api/mcp is set up for Claude Code, Cursor, VS Code and Codex"),
            "{md}"
        );
        let mcp = "https://pyo.example.com/api/mcp";
        assert_eq!(
            json(&dir.join(".mcp.json")),
            serde_json::json!({ "mcpServers": { "pyo": { "type": "http", "url": mcp } } })
        );
        assert_eq!(
            json(&dir.join(".cursor/mcp.json")),
            serde_json::json!({ "mcpServers": { "pyo": { "url": mcp } } })
        );
        assert_eq!(
            json(&dir.join(".vscode/mcp.json")),
            serde_json::json!({ "servers": { "pyo": { "type": "http", "url": mcp } } })
        );
        let codex: toml::Table =
            toml::from_str(&fs::read_to_string(dir.join(".codex/config.toml")).unwrap()).unwrap();
        let url = codex
            .get("mcp_servers")
            .and_then(|m| m.get("pyo"))
            .and_then(|p| p.get("url"))
            .and_then(|u| u.as_str());
        assert_eq!(url, Some(mcp));
        // Not linked: says how to link.
        let s = section(&Setup {
            url: URL,
            service: None,
            clients: &[],
        });
        assert!(s.contains("`pyo link`") && !s.contains("MCP"), "{s}");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn keeps_the_users_text() {
        let dir = temp("keep");
        let mine = "# Shop\n\nRun the tests with make test.\n";
        fs::write(dir.join("AGENTS.md"), mine).unwrap();
        run_in(&dir, &setup(URL, &[]), true, false).unwrap();
        let md = fs::read_to_string(dir.join("AGENTS.md")).unwrap();
        assert!(md.starts_with(&format!("{mine}\n{START}")), "{md}");
        assert!(md.ends_with(&format!("{END}\n")), "{md}");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_second_run_replaces_only_the_section() {
        let dir = temp("again");
        fs::write(dir.join("AGENTS.md"), "# Shop\n").unwrap();
        run_in(&dir, &setup("https://old.example.com", &[]), true, false).unwrap();
        let path = dir.join("AGENTS.md");
        let mut md = fs::read_to_string(&path).unwrap();
        md.push_str("\nMore of my notes.\n");
        fs::write(&path, &md).unwrap();
        run_in(&dir, &setup(URL, &[]), true, false).unwrap();
        let md = fs::read_to_string(&path).unwrap();
        assert!(md.starts_with("# Shop\n\n<!-- pyo:start -->"), "{md}");
        assert!(
            md.ends_with("<!-- pyo:end -->\n\nMore of my notes.\n"),
            "{md}"
        );
        assert!(md.contains(URL) && !md.contains("old.example.com"), "{md}");
        assert_eq!(md.matches(START).count(), 1, "{md}");
        // The same again: nothing to write.
        assert!(plan(&dir, &setup(URL, &[])).unwrap().writes.is_empty());
        // A start marker without an end: the file is left alone.
        fs::write(&path, format!("# Shop\n{START}\nhalf\n")).unwrap();
        assert!(plan(&dir, &setup(URL, &[])).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn claude_md_when_its_the_only_one() {
        let dir = temp("claude-md");
        fs::write(dir.join("CLAUDE.md"), "# Notes\n").unwrap();
        run_in(&dir, &setup(URL, &[]), true, false).unwrap();
        assert!(!dir.join("AGENTS.md").exists());
        let md = fs::read_to_string(dir.join("CLAUDE.md")).unwrap();
        assert!(md.starts_with("# Notes\n\n<!-- pyo:start -->"), "{md}");
        // With both, AGENTS.md.
        fs::write(dir.join("AGENTS.md"), "").unwrap();
        assert_eq!(instructions_file(&dir), "AGENTS.md");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn json_merge_keeps_other_servers() {
        let dir = temp("merge");
        let text = "{\n  \"mcpServers\": {\n    \"other\": { \"command\": \"x\", \"args\": [\"-y\"] }\n  },\n  \"zzz\": 1,\n  \"aaa\": true\n}\n";
        fs::write(dir.join(".mcp.json"), text).unwrap();
        run_in(&dir, &setup(URL, &[Client::Claude]), true, false).unwrap();
        let out = fs::read_to_string(dir.join(".mcp.json")).unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["mcpServers"]["other"]["args"][0], "-y");
        assert_eq!(
            v["mcpServers"]["pyo"]["url"],
            "https://pyo.example.com/api/mcp"
        );
        assert_eq!(v["zzz"], 1);
        assert_eq!(v["aaa"], true);
        // Keys keep their order: other servers first, zzz before aaa.
        assert!(
            out.find("\"other\"").unwrap() < out.find("\"pyo\"").unwrap(),
            "{out}"
        );
        assert!(
            out.find("\"zzz\"").unwrap() < out.find("\"aaa\"").unwrap(),
            "{out}"
        );
        // A pyo entry of another Pyo is replaced.
        let edit = merge_json(
            Some(&out),
            "mcpServers",
            &[("type", "http"), ("url", "https://new.example.com/api/mcp")],
        );
        let Edit::Write(out) = edit else {
            panic!("not written")
        };
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(
            v["mcpServers"]["pyo"]["url"],
            "https://new.example.com/api/mcp"
        );
        assert_eq!(v["mcpServers"]["other"]["command"], "x");
        // Codex: other tables stay, pyo goes at the end.
        let toml = "model = \"o4\"\n\n[mcp_servers.docs]\nurl = \"https://docs.example.com/mcp\"\n";
        let Edit::Write(out) = merge_toml(Some(toml), "https://pyo.example.com/api/mcp") else {
            panic!("codex")
        };
        assert!(out.starts_with(toml), "{out}");
        assert_eq!(
            merge_toml(Some(&out), "https://pyo.example.com/api/mcp"),
            Edit::Same
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn unparsable_files_are_left_alone() {
        let dir = temp("unparsable");
        fs::create_dir_all(dir.join(".vscode")).unwrap();
        let text = "{\n  // mine\n  \"servers\": {},\n}\n";
        fs::write(dir.join(".vscode/mcp.json"), text).unwrap();
        fs::create_dir_all(dir.join(".codex")).unwrap();
        fs::write(dir.join(".codex/config.toml"), "[mcp_servers\n").unwrap();
        let s = setup(URL, &[Client::Vscode, Client::Codex]);
        let p = plan(&dir, &s).unwrap();
        let manual: Vec<&str> = p.manual.iter().map(|m| m.path.as_str()).collect();
        assert_eq!(manual, [".vscode/mcp.json", ".codex/config.toml"]);
        assert!(
            p.manual[0].add.contains("\"servers\""),
            "{}",
            p.manual[0].add
        );
        assert!(
            p.manual[1]
                .add
                .contains("codex mcp add pyo --url https://pyo.example.com/api/mcp")
        );
        run_in(&dir, &s, true, false).unwrap();
        assert_eq!(
            fs::read_to_string(dir.join(".vscode/mcp.json")).unwrap(),
            text
        );
        assert_eq!(
            fs::read_to_string(dir.join(".codex/config.toml")).unwrap(),
            "[mcp_servers\n"
        );
        assert!(dir.join("AGENTS.md").exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_dry_run_writes_nothing() {
        let dir = temp("dry");
        fs::write(dir.join("AGENTS.md"), "# Shop\n").unwrap();
        run_in(&dir, &setup(URL, &CLIENTS), false, true).unwrap();
        let mut left: Vec<String> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(left, ["AGENTS.md"]);
        assert_eq!(
            fs::read_to_string(dir.join("AGENTS.md")).unwrap(),
            "# Shop\n"
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn picks_and_diffs() {
        assert_eq!(picks("1,3"), Some(vec![Client::Claude, Client::Vscode]));
        assert_eq!(picks(" 4 "), Some(vec![Client::Codex]));
        assert_eq!(picks(""), Some(vec![]));
        assert_eq!(picks("0"), None);
        assert_eq!(picks("5"), None);
        assert_eq!(picks("a"), None);
        assert_eq!(diff("a\nb\nc\n", "a\nx\nc\n"), ["- b", "+ x"]);
        assert_eq!(diff("", "a\n"), ["+ a"]);
        assert_eq!(diff("a\n", "a\nb\n"), ["+ b"]);
    }
}
