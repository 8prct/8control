use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand};
use serde::Serialize;
use std::io::{IsTerminal, Read, Write};

use crate::ctx::Ctx;
use crate::discover::{Inventory, discover};
use crate::model::{EnvVar, Location, Value};
use crate::ops::{self, Plan};
use crate::platform::secrets::{self, STORE};
use crate::{scan, tui, write};

#[derive(Parser)]
#[command(
    name = "8control",
    version,
    about = "See and manage the env vars that Claude Code, Claude Desktop, Codex and MCP servers use.\n\
             Run without a command to open the interactive view."
)]
pub struct Cli {
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// List every variable found
    List {
        #[arg(long)]
        json: bool,
        /// Only this source: settings, mcp, project-mcp, desktop, codex, codex-shell, shell, dotenv
        #[arg(long)]
        source: Option<String>,
        /// Only names containing this text
        #[arg(long)]
        name: Option<String>,
        /// Show secret values instead of masking them
        #[arg(long)]
        reveal: bool,
    },
    /// List the places a variable can be written to (ids for --target)
    Targets {
        #[arg(long)]
        json: bool,
    },
    /// Print a variable's value (read from the Keychain when it lives there)
    Get {
        name: String,
        #[arg(long, short)]
        target: Option<String>,
    },
    /// Print the path of the file a variable (or a --target) lives in
    Path {
        name: Option<String>,
        #[arg(long, short)]
        target: Option<String>,
        /// Also copy it to the clipboard
        #[arg(long, short)]
        copy: bool,
    },
    /// Create or update a variable. Leave out VALUE to type it hidden; use - to read stdin
    Set {
        name: String,
        value: Option<String>,
        #[command(flatten)]
        w: WriteOpts,
    },
    /// Delete a variable
    Rm {
        name: String,
        #[command(flatten)]
        w: WriteOpts,
    },
    /// Rename a variable
    Mv {
        name: String,
        new_name: String,
        #[command(flatten)]
        w: WriteOpts,
    },
    /// Move a plaintext value into the secret store (Keychain, Credential Manager, Secret Service)
    Secure {
        name: String,
        /// MCP servers that need it (repeat for several). For values in places
        /// that cannot read the store: Windows user variables, settings.json, codex-shell
        #[arg(long = "into", value_name = "SERVER")]
        into: Vec<String>,
        #[command(flatten)]
        w: WriteOpts,
    },
    /// Move a Keychain-backed value back into its file as plaintext
    Unsecure {
        name: String,
        #[command(flatten)]
        w: WriteOpts,
    },
    /// Report plaintext secrets, conflicting values and .env files git would commit
    Scan {
        #[arg(long)]
        json: bool,
    },
    /// Scan an extra env file (NAME=value lines) or project folder from now on
    Import {
        path: std::path::PathBuf,
        #[command(flatten)]
        w: ConfirmOpts,
    },
    /// Stop scanning a file or folder added with import
    Forget {
        path: std::path::PathBuf,
        #[command(flatten)]
        w: ConfirmOpts,
    },
    /// List the files and folders added with import
    Imported,
    /// Copy this 8control to a stable place and put it on your PATH
    Install {
        #[command(flatten)]
        w: ConfirmOpts,
    },
    /// Restore the files changed by the last write, from its backup
    Undo {
        #[arg(short = 'y', long)]
        yes: bool,
    },
    /// Run a command with Keychain values in its environment (wrapped MCP servers use this)
    Exec {
        #[arg(long = "key", required = true)]
        keys: Vec<String>,
        #[arg(last = true, required = true)]
        command: Vec<String>,
    },
}

#[derive(Args)]
struct ConfirmOpts {
    /// Apply without asking
    #[arg(short = 'y', long)]
    yes: bool,
    /// Show the changes without writing them
    #[arg(long)]
    dry_run: bool,
}

#[derive(Args)]
struct WriteOpts {
    /// Where: an id or number from `8control targets` (such as settings, mcp:github, shell)
    #[arg(long, short)]
    target: Option<String>,
    /// Apply to every place the variable is defined
    #[arg(long)]
    all: bool,
    /// Apply without asking
    #[arg(short = 'y', long)]
    yes: bool,
    /// Show the changes without writing them
    #[arg(long)]
    dry_run: bool,
}

impl From<ConfirmOpts> for WriteOpts {
    fn from(c: ConfirmOpts) -> Self {
        WriteOpts { target: None, all: false, yes: c.yes, dry_run: c.dry_run }
    }
}

pub fn run(cli: Cli) -> Result<()> {
    let ctx = Ctx::from_env()?;
    let Some(cmd) = cli.cmd else { return tui::run(ctx) };
    if let Cmd::Exec { keys, command } = cmd {
        return exec(&keys, &command);
    }
    let inv = discover(&ctx);
    for w in &inv.warnings {
        eprintln!("warning: {w}");
    }
    match cmd {
        Cmd::List { json, source, name, reveal } => list(&ctx, &inv, json, source, name, reveal),
        Cmd::Targets { json } => targets(&ctx, &inv, json),
        Cmd::Get { name, target } => get(&ctx, &inv, &name, target.as_deref()),
        Cmd::Path { name, target, copy } => {
            let loc = match (&name, &target) {
                (Some(n), t) => &select(&ctx, &inv, n, t.as_deref(), false)?[0].loc,
                (None, Some(t)) => resolve_target(&ctx, &inv, t)?,
                (None, None) => bail!("give a variable name, --target, or both"),
            };
            // Registry variables live in no file: the key is printed instead.
            let text = match loc.target.file() {
                Some(f) => f.display().to_string(),
                None => loc.target.place(&ctx),
            };
            println!("{text}");
            if copy {
                crate::platform::copy_to_clipboard(&text)?;
                eprintln!("Copied to the clipboard.");
            }
            Ok(())
        }
        Cmd::Set { name, value, w } => {
            let value = read_value(&name, value)?;
            let mut plan = Plan::default();
            match &w.target {
                Some(t) => {
                    let loc = resolve_target(&ctx, &inv, t)?;
                    let existing = inv.at(&loc.id, &name).map(|v| v.value.clone());
                    ops::set(&mut plan, loc, &name, &value, existing.as_ref())?;
                }
                None => {
                    let vars = select(&ctx, &inv, &name, None, w.all).map_err(|e| {
                        e.context("pass --target to say where to create it (see `8control targets`)")
                    })?;
                    for v in vars {
                        ops::set(&mut plan, &v.loc, &name, &value, Some(&v.value))?;
                    }
                }
            }
            finish(&ctx, plan, &w)
        }
        Cmd::Rm { name, w } => {
            let mut plan = Plan::default();
            for v in select(&ctx, &inv, &name, w.target.as_deref(), w.all)? {
                ops::delete(&mut plan, &inv, v)?;
            }
            finish(&ctx, plan, &w)
        }
        Cmd::Mv { name, new_name, w } => {
            let mut plan = Plan::default();
            for v in select(&ctx, &inv, &name, w.target.as_deref(), w.all)? {
                ops::rename(&mut plan, &inv, v, &new_name)?;
            }
            finish(&ctx, plan, &w)
        }
        Cmd::Secure { name, into, w } => {
            let mut plan = Plan::default();
            let vars = select(&ctx, &inv, &name, w.target.as_deref(), w.all)?;
            let servers = into
                .iter()
                .map(|id| resolve_target(&ctx, &inv, id).cloned())
                .collect::<Result<Vec<Location>>>()?;
            for v in vars.into_iter().filter(|v| v.value != Value::Keychain) {
                if !servers.is_empty() || ops::movable(v) {
                    ops::secure_into(&mut plan, &ctx, &inv, v, &servers)?;
                } else {
                    ops::secure(&mut plan, &ctx, v)?;
                }
            }
            finish(&ctx, plan, &w)
        }
        Cmd::Unsecure { name, w } => {
            let mut plan = Plan::default();
            let vars = select(&ctx, &inv, &name, w.target.as_deref(), w.all)?;
            for v in vars.into_iter().filter(|v| v.value == Value::Keychain) {
                ops::unsecure(&mut plan, &inv, v)?;
            }
            finish(&ctx, plan, &w)
        }
        Cmd::Scan { json } => scan_cmd(&ctx, &inv, json),
        Cmd::Import { path, w } => {
            let mut plan = Plan::default();
            ops::import(&mut plan, &ctx, &inv, &path)?;
            finish(&ctx, plan, &w.into())
        }
        Cmd::Forget { path, w } => {
            let mut plan = Plan::default();
            ops::forget(&mut plan, &ctx, &path)?;
            finish(&ctx, plan, &w.into())
        }
        Cmd::Imported => {
            let all = ctx.imported();
            if all.is_empty() {
                println!("Nothing imported. Add a file or folder with `8control import PATH`.");
            }
            for p in all {
                let note = if p.exists() { "" } else { "  (missing)" };
                println!("{}{note}", ctx.tilde(&p));
            }
            Ok(())
        }
        Cmd::Install { w } => install(&ctx, &w.into()),
        Cmd::Undo { yes } => undo(&ctx, yes),
        Cmd::Exec { .. } => unreachable!(),
    }
}

/// Replace this process with `command`, adding the Keychain values.
fn exec(keys: &[String], command: &[String]) -> Result<()> {
    let mut env = Vec::new();
    for k in keys {
        match secrets::get(k)? {
            Some(v) => env.push((k.clone(), v)),
            None => bail!("the {STORE} has no item for {k}; store it with `8control set {k}`"),
        }
    }
    match crate::platform::exec::run(command, &env)? {}
}

fn resolve_target<'a>(ctx: &Ctx, inv: &'a Inventory, spec: &str) -> Result<&'a Location> {
    if let Ok(i) = spec.parse::<usize>() {
        return inv.targets.get(i).with_context(|| format!("no target number {i} (see `8control targets`)"));
    }
    // An exact id wins: `settings` is the user file, `settings@~/proj` a project's.
    if let Some(l) = inv.targets.iter().find(|l| l.id == spec) {
        return Ok(l);
    }
    let found: Vec<&Location> = inv.targets.iter().filter(|l| l.matches(spec, &ctx.cwd)).collect();
    match found.as_slice() {
        [one] => Ok(one),
        [] => bail!("no target `{spec}` (see `8control targets`)"),
        many => bail!(
            "`{spec}` matches several targets; use one of:\n{}",
            many.iter().map(|l| format!("  {}", l.id)).collect::<Vec<_>>().join("\n")
        ),
    }
}

/// The definitions of `name` to act on.
fn select<'a>(ctx: &Ctx, inv: &'a Inventory, name: &str, target: Option<&str>, all: bool) -> Result<Vec<&'a EnvVar>> {
    let mut vars: Vec<&EnvVar> = inv.vars.iter().filter(|v| v.name == name).collect();
    if vars.is_empty() {
        bail!("{name} is not defined anywhere 8control looks");
    }
    if let Some(t) = target {
        let loc = resolve_target(ctx, inv, t)?;
        vars.retain(|v| v.loc.id == loc.id);
        if vars.is_empty() {
            bail!("{name} is not defined in {}", loc.id);
        }
    }
    if vars.len() > 1 && !all {
        bail!(
            "{name} is defined in {} places; pick one with --target or use --all:\n{}",
            vars.len(),
            vars.iter().map(|v| format!("  {}", v.loc.id)).collect::<Vec<_>>().join("\n")
        );
    }
    Ok(vars)
}

fn read_value(name: &str, value: Option<String>) -> Result<String> {
    match value.as_deref() {
        Some("-") => {
            let mut s = String::new();
            std::io::stdin().read_to_string(&mut s)?;
            Ok(s.trim_end_matches(['\n', '\r']).to_string())
        }
        Some(v) => Ok(v.to_string()),
        None => prompt_hidden(&format!("Value for {name} (hidden): ")),
    }
}

fn prompt_hidden(msg: &str) -> Result<String> {
    use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
    use ratatui::crossterm::terminal;
    if !std::io::stdin().is_terminal() {
        bail!("no value given; pass VALUE, or - to read it from stdin");
    }
    eprint!("{msg}");
    std::io::stderr().flush()?;
    terminal::enable_raw_mode()?;
    let mut buf = String::new();
    let res = loop {
        match event::read() {
            Ok(Event::Key(k)) if k.kind == KeyEventKind::Press => match k.code {
                KeyCode::Enter => break Ok(()),
                KeyCode::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => break Err(anyhow::anyhow!("cancelled")),
                KeyCode::Esc => break Err(anyhow::anyhow!("cancelled")),
                KeyCode::Backspace => {
                    buf.pop();
                }
                KeyCode::Char(c) => buf.push(c),
                _ => {}
            },
            Ok(Event::Paste(s)) => buf.push_str(&s),
            Ok(_) => {}
            Err(e) => break Err(e.into()),
        }
    };
    terminal::disable_raw_mode()?;
    eprintln!();
    res.map(|_| buf)
}

fn confirm(msg: &str) -> Result<bool> {
    eprint!("{msg} [y/N] ");
    std::io::stderr().flush()?;
    let mut s = String::new();
    std::io::stdin().read_line(&mut s)?;
    Ok(matches!(s.trim(), "y" | "Y" | "yes"))
}

fn colorize(text: &str) -> String {
    if !std::io::stderr().is_terminal() {
        return text.to_string();
    }
    text.lines()
        .map(|l| {
            if l.starts_with("+++") || l.starts_with("---") {
                format!("\x1b[1m{l}\x1b[0m")
            } else if l.starts_with('+') {
                format!("\x1b[32m{l}\x1b[0m")
            } else if l.starts_with('-') {
                format!("\x1b[31m{l}\x1b[0m")
            } else if l.starts_with("@@") {
                format!("\x1b[36m{l}\x1b[0m")
            } else {
                l.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn finish(ctx: &Ctx, plan: Plan, w: &WriteOpts) -> Result<()> {
    if plan.is_empty() {
        eprintln!("Nothing to change.");
        return Ok(());
    }
    eprintln!("{}\n", colorize(&plan.preview(ctx)));
    if w.dry_run {
        eprintln!("Dry run: nothing was written.");
        return Ok(());
    }
    if !w.yes {
        if !std::io::stdin().is_terminal() {
            bail!("not applied: pass -y to apply without a prompt");
        }
        if !confirm("Apply these changes?")? {
            eprintln!("Cancelled.");
            return Ok(());
        }
    }
    let backup = plan.apply(ctx)?;
    match backup {
        Some(b) => eprintln!("Done. Backup in {} (undo with `8control undo`).", ctx.tilde(&b)),
        None => eprintln!("Done."),
    }
    Ok(())
}

#[derive(Serialize)]
struct ListItem<'a> {
    name: &'a str,
    source: &'static str,
    location: &'a str,
    file: String,
    server: Option<&'a str>,
    kind: &'static str,
    /// Masked unless --reveal; null for Keychain values.
    value: Option<String>,
    plaintext_secret: bool,
}

fn list(ctx: &Ctx, inv: &Inventory, json: bool, source: Option<String>, name: Option<String>, reveal: bool) -> Result<()> {
    let name = name.map(|n| n.to_lowercase());
    let vars: Vec<&EnvVar> = inv
        .vars
        .iter()
        .filter(|v| source.as_deref().is_none_or(|s| v.loc.source.label() == s))
        .filter(|v| name.as_deref().is_none_or(|n| v.name.to_lowercase().contains(n)))
        .collect();
    if json {
        let items: Vec<ListItem> = vars
            .iter()
            .map(|v| ListItem {
                name: &v.name,
                source: v.loc.source.label(),
                location: &v.loc.id,
                file: v.loc.target.place(ctx),
                server: v.loc.server.as_deref(),
                kind: match v.value {
                    Value::Plain(_) => "plain",
                    Value::Keychain => "keychain",
                    Value::Expansion(_) => "expansion",
                },
                value: (v.value != Value::Keychain).then(|| v.display(reveal)),
                plaintext_secret: v.plaintext_secret(),
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&items)?);
        return Ok(());
    }
    if vars.is_empty() {
        println!("No variables found.");
        return Ok(());
    }
    let w_name = vars.iter().map(|v| v.name.len()).max().unwrap_or(4).max(4);
    let w_loc = vars.iter().map(|v| v.loc.id.chars().count()).max().unwrap_or(8).max(8);
    println!("  {:w_name$}  {:w_loc$}  VALUE", "NAME", "LOCATION");
    for v in &vars {
        let flag = if v.plaintext_secret() { "!" } else { " " };
        println!("{flag} {:w_name$}  {:w_loc$}  {}", v.name, v.loc.id, v.display(reveal));
    }
    let n = vars.iter().filter(|v| v.plaintext_secret()).count();
    if n > 0 {
        println!("\n! = plaintext secret ({n}). Move one to the {STORE} with `8control secure NAME`.");
    }
    Ok(())
}

fn targets(ctx: &Ctx, inv: &Inventory, json: bool) -> Result<()> {
    if json {
        println!("{}", serde_json::to_string_pretty(&inv.targets)?);
        return Ok(());
    }
    let w = inv.targets.iter().map(|l| l.id.chars().count()).max().unwrap_or(2);
    for (i, l) in inv.targets.iter().enumerate() {
        let new = if l.target.is_new_file() { "  (new file)" } else { "" };
        println!("{i:>3}  {:w$}  {}{new}", l.id, l.target.place(ctx));
    }
    Ok(())
}

fn get(ctx: &Ctx, inv: &Inventory, name: &str, target: Option<&str>) -> Result<()> {
    let mut vars: Vec<&EnvVar> = inv.named(name).collect();
    if let Some(t) = target {
        let loc = resolve_target(ctx, inv, t)?;
        vars.retain(|v| v.loc.id == loc.id);
    }
    if vars.is_empty() {
        bail!("{name} is not defined{}", target.map(|t| format!(" in {t}")).unwrap_or_default());
    }
    let mut values = Vec::new();
    for v in &vars {
        let val = match &v.value {
            Value::Plain(s) | Value::Expansion(s) => s.clone(),
            Value::Keychain => secrets::get(name)?.with_context(|| format!("the Keychain has no item for {name}"))?,
        };
        values.push((v.loc.id.as_str(), val));
    }
    if values.iter().all(|(_, v)| *v == values[0].1) {
        println!("{}", values[0].1);
        return Ok(());
    }
    bail!(
        "{name} has different values in {} places; pick one with --target:\n{}",
        values.len(),
        values.iter().map(|(id, _)| format!("  {id}")).collect::<Vec<_>>().join("\n")
    )
}

fn scan_cmd(ctx: &Ctx, inv: &Inventory, json: bool) -> Result<()> {
    let r = scan::scan(inv);
    if json {
        println!("{}", serde_json::to_string_pretty(&r)?);
        return Ok(());
    }
    println!("{} variables in {} places.\n", inv.vars.len(), inv.targets.len());
    if r.is_clean() && r.duplicates.is_empty() {
        println!("No problems found.");
        return Ok(());
    }
    if !r.plaintext_secrets.is_empty() {
        println!("Plaintext secrets ({}):", r.plaintext_secrets.len());
        for (n, id) in &r.plaintext_secrets {
            let hint = if id.starts_with("dotenv:~") {
                "a tool's own key file, read directly; keep it private (chmod 600)"
            } else if id.starts_with("dotenv:") {
                "read by the app directly; keep the file out of git"
            } else if id.starts_with("settings") || id.starts_with("codex-shell") || id == "user-env" {
                "move it into the MCP servers that need it: `8control secure NAME --into <server>`"
            } else {
                "move it with `8control secure NAME --target ID`"
            };
            println!("  {n}  in {id}  ({hint})");
        }
        println!();
    }
    if !r.conflicts.is_empty() {
        println!("Same name, different values:");
        for (n, ids) in &r.conflicts {
            println!("  {n}  in {}", ids.join(", "));
        }
        println!();
    }
    if !r.duplicates.is_empty() {
        println!("Same value in several places:");
        for (n, ids) in &r.duplicates {
            println!("  {n}  in {}", ids.join(", "));
        }
        println!();
    }
    if !r.unignored_env_files.is_empty() {
        println!(".env files with secrets that git would commit (add them to .gitignore):");
        for f in &r.unignored_env_files {
            println!("  {}", ctx.tilde(f));
        }
    }
    Ok(())
}

/// Copy the running binary to the install folder and (Windows) add the folder
/// to the user's Path. Wrapped MCP servers then point at this stable copy.
fn install(ctx: &Ctx, w: &WriteOpts) -> Result<()> {
    let src = std::env::current_exe().context("could not find this program's file")?;
    let dir = crate::platform::install_dir(&ctx.home);
    let dest = dir.join(crate::platform::EXE_NAME);
    let mut plan = Plan::default();
    ops::install(&mut plan, ctx)?;
    eprintln!("{}\n", colorize(&plan.preview(ctx)));
    if w.dry_run {
        eprintln!("Dry run: nothing was written.");
        return Ok(());
    }
    if !w.yes {
        if !std::io::stdin().is_terminal() {
            bail!("not installed: pass -y to install without a prompt");
        }
        if !confirm("Install?")? {
            eprintln!("Cancelled.");
            return Ok(());
        }
    }
    let same = src.canonicalize().ok().zip(dest.canonicalize().ok()).is_some_and(|(a, b)| a == b);
    if !same {
        std::fs::create_dir_all(&dir).with_context(|| format!("could not create {}", dir.display()))?;
        if cfg!(windows) && dest.exists() {
            // A running .exe can't be overwritten, but it can be renamed aside.
            let old = dir.join("8control.old.exe");
            let _ = std::fs::remove_file(&old);
            std::fs::rename(&dest, &old).with_context(|| format!("could not move the old {} aside", dest.display()))?;
        }
        // Copy next to the target, then rename, so a half-written binary never sits at `dest`.
        let tmp = dir.join(format!(".{}.new", crate::platform::EXE_NAME));
        std::fs::copy(&src, &tmp).with_context(|| format!("could not copy to {}", dir.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))?;
        }
        std::fs::rename(&tmp, &dest).with_context(|| format!("could not write {}", dest.display()))?;
    }
    if !plan.is_empty()
        && let Some(b) = plan.apply(ctx)?
    {
        eprintln!("Backup in {} (undo with `8control undo`).", ctx.tilde(&b));
    }
    eprintln!("Installed {}.", dest.display());
    let path_var = std::env::var("PATH").unwrap_or_default();
    let pathext = std::env::var("PATHEXT").unwrap_or_default();
    if let Some(first) = crate::platform::exec::resolve_command("8control", &path_var, &pathext, |p| p.is_file())
        && first.canonicalize().ok() != dest.canonicalize().ok()
    {
        eprintln!("Note: another 8control comes first on your PATH: {}", first.display());
    }
    if cfg!(windows) {
        eprintln!("Open a new terminal, then run `8control`.");
    } else if let Some(hint) = ops::path_hint(&path_var, &dir, ':') {
        eprintln!("{hint}");
    }
    Ok(())
}

fn undo(ctx: &Ctx, yes: bool) -> Result<()> {
    let Some(u) = write::undo_preview(ctx)? else {
        eprintln!("There is nothing to undo.");
        return Ok(());
    };
    eprintln!("Restore from backup {}:", ctx.tilde(&u.dir));
    for (f, created) in &u.files {
        eprintln!("  {}{}", ctx.tilde(f), if *created { " (delete: 8control created it)" } else { "" });
    }
    for n in &u.registry {
        eprintln!("  user-env: {n}");
    }
    eprintln!("{STORE} items are not changed by undo.");
    if !yes {
        if !std::io::stdin().is_terminal() {
            bail!("not applied: pass -y to undo without a prompt");
        }
        if !confirm("Undo?")? {
            eprintln!("Cancelled.");
            return Ok(());
        }
    }
    write::undo(ctx)?;
    eprintln!("Done.");
    Ok(())
}
