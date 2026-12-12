//! Interactive view: list, filter, inspect, add, edit, delete, rename and
//! secure variables. Every write shows its diff first.

use anyhow::Result;
use ratatui::{
    DefaultTerminal, Frame,
    crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers},
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style, Stylize},
    text::{Line, Span},
    widgets::{Block, Cell, Clear, List, ListItem, ListState, Paragraph, Row, Table, TableState, Wrap},
};

use crate::platform::{self, secrets::STORE};
use crate::ctx::Ctx;
use crate::detect;
use crate::discover::{Inventory, discover};
use crate::lines;
use crate::model::{EnvVar, Location, Value};
use crate::ops::{self, Plan};

pub fn run(ctx: Ctx) -> Result<()> {
    let mut app = App::new(ctx);
    let mut terminal = ratatui::init();
    let res = app.run(&mut terminal);
    ratatui::restore();
    res
}

enum Purpose {
    Edit(EnvVar),
    AddName(Location),
    AddValue(Location, String),
    Rename(EnvVar),
    Import,
}

struct Input {
    title: String,
    buf: String,
    hidden: bool,
    purpose: Purpose,
}

enum Mode {
    Normal,
    Filter,
    Input(Input),
    Pick(ListState),
    /// Choose the MCP servers a key moves into (`secure --into`).
    Check { var: EnvVar, servers: Vec<Location>, picked: Vec<bool>, state: ListState },
    Confirm { plan: Plan, text: Vec<String>, scroll: u16 },
    Help,
}

struct App {
    ctx: Ctx,
    inv: Inventory,
    filter: String,
    rows: Vec<usize>,
    table: TableState,
    reveal: bool,
    mode: Mode,
    status: Option<(String, bool)>,
    quit: bool,
    /// Clipboard writer; tests swap in a fake.
    copy: fn(&str) -> Result<()>,
}

impl App {
    fn new(ctx: Ctx) -> Self {
        let inv = discover(&ctx);
        let mut app = App {
            ctx,
            inv,
            filter: String::new(),
            rows: Vec::new(),
            table: TableState::default(),
            reveal: false,
            mode: Mode::Normal,
            status: None,
            quit: false,
            copy: platform::copy_to_clipboard,
        };
        app.apply_filter();
        if let Some(w) = app.inv.warnings.first() {
            app.status = Some((format!("warning: {w}"), true));
        }
        app
    }

    fn run(&mut self, terminal: &mut DefaultTerminal) -> Result<()> {
        while !self.quit {
            terminal.draw(|f| self.draw(f))?;
            if let Event::Key(k) = event::read()?
                && k.kind == KeyEventKind::Press
            {
                self.key(k);
            }
        }
        Ok(())
    }

    // ---- state helpers ----

    fn apply_filter(&mut self) {
        let f = self.filter.to_lowercase();
        self.rows = (0..self.inv.vars.len())
            .filter(|&i| {
                let v = &self.inv.vars[i];
                f.is_empty()
                    || v.name.to_lowercase().contains(&f)
                    || v.loc.id.to_lowercase().contains(&f)
                    || v.loc.source.label().contains(&f)
            })
            .collect();
        let sel = self.table.selected().unwrap_or(0).min(self.rows.len().saturating_sub(1));
        self.table.select((!self.rows.is_empty()).then_some(sel));
    }

    fn reload(&mut self) {
        let keep = self.selected().map(|v| (v.name.clone(), v.loc.id.clone()));
        self.inv = discover(&self.ctx);
        self.apply_filter();
        if let Some((name, id)) = keep
            && let Some(pos) = self.rows.iter().position(|&i| {
                let v = &self.inv.vars[i];
                v.name == name && v.loc.id == id
            })
        {
            self.table.select(Some(pos));
        }
    }

    fn selected(&self) -> Option<&EnvVar> {
        self.table.selected().and_then(|i| self.rows.get(i)).map(|&j| &self.inv.vars[j])
    }

    fn move_by(&mut self, d: isize) {
        if self.rows.is_empty() {
            return;
        }
        let cur = self.table.selected().unwrap_or(0) as isize;
        let next = (cur + d).clamp(0, self.rows.len() as isize - 1);
        self.table.select(Some(next as usize));
    }

    fn ok(&mut self, msg: impl Into<String>) {
        self.status = Some((msg.into(), false));
    }
    fn err(&mut self, e: impl std::fmt::Display) {
        self.status = Some((format!("{e:#}").replace('\n', " "), true));
    }

    /// Copy where something lives, to hand to an agent or paste in a terminal:
    /// a file's absolute path; for a Windows variable (no file) its name, or
    /// the registry key when no variable is chosen.
    fn copy_place(&mut self, loc: &Location, name: Option<&str>) {
        let (text, note) = match (loc.target.file(), name) {
            (Some(f), _) => {
                let note = if f.exists() { "" } else { " (file not created yet)" };
                (f.display().to_string(), note.to_string())
            }
            (None, Some(n)) => (n.to_string(), " (Windows user variable, no file)".into()),
            (None, None) => (loc.target.place(&self.ctx), String::new()),
        };
        match (self.copy)(&text) {
            Ok(()) => self.ok(format!("Copied {text}{note}")),
            Err(e) => self.err(e),
        }
    }

    /// Build a plan and open the confirm dialog.
    fn propose(&mut self, f: impl FnOnce(&mut Plan, &Inventory, &Ctx) -> Result<()>) {
        let mut plan = Plan::default();
        match f(&mut plan, &self.inv, &self.ctx) {
            Err(e) => self.err(format!("{e:#}")),
            Ok(()) if plan.is_empty() => self.ok("Nothing to change."),
            Ok(()) => {
                let text = plan.preview(&self.ctx).lines().map(String::from).collect();
                self.mode = Mode::Confirm { plan, text, scroll: 0 };
            }
        }
    }

    // ---- keys ----

    fn key(&mut self, k: KeyEvent) {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && k.code == KeyCode::Char('c') {
            self.quit = true;
            return;
        }
        match std::mem::replace(&mut self.mode, Mode::Normal) {
            Mode::Normal => self.key_normal(k),
            Mode::Help => {}
            Mode::Filter => match k.code {
                KeyCode::Esc => {
                    self.filter.clear();
                    self.apply_filter();
                }
                KeyCode::Enter => {}
                KeyCode::Backspace => {
                    self.filter.pop();
                    self.apply_filter();
                    self.mode = Mode::Filter;
                }
                KeyCode::Down => {
                    self.move_by(1);
                    self.mode = Mode::Filter;
                }
                KeyCode::Up => {
                    self.move_by(-1);
                    self.mode = Mode::Filter;
                }
                KeyCode::Char(c) => {
                    self.filter.push(c);
                    self.apply_filter();
                    self.mode = Mode::Filter;
                }
                _ => self.mode = Mode::Filter,
            },
            Mode::Input(mut inp) => match k.code {
                KeyCode::Esc => {}
                KeyCode::Enter => self.submit(inp),
                KeyCode::Tab => {
                    inp.hidden = !inp.hidden;
                    self.mode = Mode::Input(inp);
                }
                KeyCode::Backspace => {
                    inp.buf.pop();
                    self.mode = Mode::Input(inp);
                }
                KeyCode::Char('u') if ctrl => {
                    inp.buf.clear();
                    self.mode = Mode::Input(inp);
                }
                KeyCode::Char(c) => {
                    inp.buf.push(c);
                    self.mode = Mode::Input(inp);
                }
                _ => self.mode = Mode::Input(inp),
            },
            Mode::Pick(mut st) => {
                let n = self.inv.targets.len();
                let cur = st.selected().unwrap_or(0);
                match k.code {
                    KeyCode::Esc | KeyCode::Char('q') => return,
                    KeyCode::Down | KeyCode::Char('j') => st.select(Some((cur + 1).min(n - 1))),
                    KeyCode::Up | KeyCode::Char('k') => st.select(Some(cur.saturating_sub(1))),
                    KeyCode::Char('c') => {
                        let loc = self.inv.targets[cur].clone();
                        self.copy_place(&loc, None);
                    }
                    KeyCode::Enter => {
                        let loc = self.inv.targets[cur].clone();
                        self.mode = Mode::Input(Input {
                            title: format!(" New variable in {} — name ", loc.id),
                            buf: String::new(),
                            hidden: false,
                            purpose: Purpose::AddName(loc),
                        });
                        return;
                    }
                    _ => {}
                }
                self.mode = Mode::Pick(st);
            }
            Mode::Check { var, servers, mut picked, mut state } => {
                let cur = state.selected().unwrap_or(0);
                match k.code {
                    KeyCode::Esc | KeyCode::Char('q') => return,
                    KeyCode::Down | KeyCode::Char('j') => state.select(Some((cur + 1).min(servers.len() - 1))),
                    KeyCode::Up | KeyCode::Char('k') => state.select(Some(cur.saturating_sub(1))),
                    KeyCode::Char(' ') => picked[cur] = !picked[cur],
                    KeyCode::Enter => {
                        let chosen: Vec<Location> =
                            servers.iter().zip(&picked).filter(|(_, p)| **p).map(|(s, _)| s.clone()).collect();
                        if chosen.is_empty() {
                            self.err("Tick at least one server (Space), then press Enter.");
                        } else {
                            self.propose(|p, inv, ctx| ops::secure_into(p, ctx, inv, &var, &chosen));
                            return;
                        }
                    }
                    _ => {}
                }
                self.mode = Mode::Check { var, servers, picked, state };
            }
            Mode::Confirm { plan, text, scroll } => match k.code {
                KeyCode::Char('y') | KeyCode::Char('Y') => match plan.apply(&self.ctx) {
                    Ok(b) => {
                        self.reload();
                        let where_ = b.map(|b| format!(" Backup in {}.", self.ctx.tilde(&b))).unwrap_or_default();
                        self.ok(format!("Saved.{where_}"));
                    }
                    Err(e) => self.err(format!("Not saved: {e:#}")),
                },
                KeyCode::Char('n') | KeyCode::Esc | KeyCode::Char('q') => self.ok("Cancelled."),
                KeyCode::Down | KeyCode::Char('j') => self.mode = Mode::Confirm { plan, text, scroll: scroll + 1 },
                KeyCode::Up | KeyCode::Char('k') => {
                    self.mode = Mode::Confirm { plan, text, scroll: scroll.saturating_sub(1) }
                }
                KeyCode::PageDown => self.mode = Mode::Confirm { plan, text, scroll: scroll + 10 },
                KeyCode::PageUp => self.mode = Mode::Confirm { plan, text, scroll: scroll.saturating_sub(10) },
                _ => self.mode = Mode::Confirm { plan, text, scroll },
            },
        }
    }

    fn key_normal(&mut self, k: KeyEvent) {
        self.status = None;
        match k.code {
            KeyCode::Char('q') => self.quit = true,
            KeyCode::Esc if !self.filter.is_empty() => {
                self.filter.clear();
                self.apply_filter();
            }
            KeyCode::Esc => self.quit = true,
            KeyCode::Down | KeyCode::Char('j') => self.move_by(1),
            KeyCode::Up | KeyCode::Char('k') => self.move_by(-1),
            KeyCode::PageDown => self.move_by(10),
            KeyCode::PageUp => self.move_by(-10),
            KeyCode::Home | KeyCode::Char('g') => self.move_by(-(self.rows.len() as isize)),
            KeyCode::End | KeyCode::Char('G') => self.move_by(self.rows.len() as isize),
            KeyCode::Char('/') => self.mode = Mode::Filter,
            KeyCode::Char('?') => self.mode = Mode::Help,
            KeyCode::Char('v') => {
                self.reveal = !self.reveal;
                self.ok(if self.reveal { "Showing secret values." } else { "Hiding secret values." });
            }
            KeyCode::Char('r') => {
                self.reload();
                self.ok("Reloaded.");
            }
            KeyCode::Char('a') => {
                if self.inv.targets.is_empty() {
                    self.err("No place to add a variable.");
                } else {
                    self.mode = Mode::Pick(ListState::default().with_selected(Some(0)));
                }
            }
            KeyCode::Enter | KeyCode::Char('e') => {
                let Some(v) = self.selected().cloned() else { return };
                let (buf, hidden, note) = match &v.value {
                    Value::Plain(s) => (s.clone(), v.secret, ""),
                    Value::Expansion(s) => (s.clone(), false, " (written as-is)"),
                    Value::Keychain => (String::new(), true, " (Keychain: every place that reads it)"),
                };
                self.mode = Mode::Input(Input {
                    title: format!(" {} in {}{note} ", v.name, v.loc.id),
                    buf,
                    hidden,
                    purpose: Purpose::Edit(v),
                });
            }
            KeyCode::Char('c') => {
                let Some(v) = self.selected().cloned() else { return };
                self.copy_place(&v.loc, Some(&v.name));
            }
            KeyCode::Char('i') => {
                self.mode = Mode::Input(Input {
                    title: " Import an env file or project folder (path) ".into(),
                    buf: String::new(),
                    hidden: false,
                    purpose: Purpose::Import,
                });
            }
            KeyCode::Char('n') => {
                let Some(v) = self.selected().cloned() else { return };
                self.mode = Mode::Input(Input {
                    title: format!(" Rename {} in {} ", v.name, v.loc.id),
                    buf: v.name.clone(),
                    hidden: false,
                    purpose: Purpose::Rename(v),
                });
            }
            KeyCode::Char('d') => {
                let Some(v) = self.selected().cloned() else { return };
                self.propose(|p, inv, _| ops::delete(p, inv, &v));
            }
            KeyCode::Char('s') => {
                let Some(v) = self.selected().cloned() else { return };
                if !ops::movable(&v) {
                    self.propose(|p, _, ctx| ops::secure(p, ctx, &v));
                    return;
                }
                // It can't read the store where it is: choose the MCP servers that need it.
                let servers: Vec<Location> = self.inv.targets.iter().filter(|t| t.source.is_mcp()).cloned().collect();
                if servers.is_empty() {
                    self.err(format!("{} can't read the {STORE} where it is, and there are no MCP servers to move it into.", v.loc.id));
                    return;
                }
                let picked = vec![false; servers.len()];
                self.mode = Mode::Check { var: v, servers, picked, state: ListState::default().with_selected(Some(0)) };
            }
            KeyCode::Char('u') => {
                let Some(v) = self.selected().cloned() else { return };
                self.propose(|p, inv, _| ops::unsecure(p, inv, &v));
            }
            _ => {}
        }
    }

    fn submit(&mut self, inp: Input) {
        let buf = inp.buf;
        match inp.purpose {
            Purpose::Edit(v) => self.propose(|p, _, _| ops::set(p, &v.loc, &v.name, &buf, Some(&v.value))),
            Purpose::Rename(v) => self.propose(|p, inv, _| ops::rename(p, inv, &v, buf.trim())),
            Purpose::Import => self.propose(|p, inv, ctx| ops::import(p, ctx, inv, std::path::Path::new(buf.trim()))),
            Purpose::AddValue(loc, name) => self.propose(|p, _, _| ops::set(p, &loc, &name, &buf, None)),
            Purpose::AddName(loc) => {
                let name = buf.trim().to_string();
                if !lines::valid_name(&name) {
                    self.err(format!("`{name}` is not a valid name: use letters, digits and _, not starting with a digit."));
                    self.mode = Mode::Input(Input { title: format!(" New variable in {} — name ", loc.id), buf: name, hidden: false, purpose: Purpose::AddName(loc) });
                } else if self.inv.at(&loc.id, &name).is_some() {
                    self.err(format!("{name} already exists in {}; edit it instead.", loc.id));
                } else {
                    self.mode = Mode::Input(Input {
                        title: format!(" {name} in {} — value ", loc.id),
                        buf: String::new(),
                        hidden: detect::name_hint(&name),
                        purpose: Purpose::AddValue(loc, name),
                    });
                }
            }
        }
    }

    // ---- drawing ----

    fn draw(&mut self, f: &mut Frame) {
        let [head, body, detail, foot] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(5),
            Constraint::Length(8),
            Constraint::Length(1),
        ])
        .areas(f.area());

        let secrets = self.inv.vars.iter().filter(|v| v.plaintext_secret()).count();
        let mut h = vec![
            " 8control ".bold().reversed(),
            format!("  {} variables in {} places", self.inv.vars.len(), self.inv.targets.len()).into(),
        ];
        if secrets > 0 {
            h.push(format!("  ·  {secrets} plaintext secret(s)").yellow());
        }
        if !self.filter.is_empty() || matches!(self.mode, Mode::Filter) {
            h.push(format!("  ·  filter: {}", self.filter).cyan());
            if matches!(self.mode, Mode::Filter) {
                h.push("▏".cyan());
            }
        }
        f.render_widget(Line::from(h), head);

        self.draw_table(f, body);
        self.draw_detail(f, detail);

        let footer = match &self.status {
            Some((m, true)) => Line::from(m.clone().red()),
            Some((m, false)) => Line::from(m.clone().green()),
            None => Line::from(
                " ↑↓ move  / filter  e edit  a add  d delete  n rename  i import  c copy path  s secure  u unsecure  v reveal  r reload  ? help  q quit"
                    .dark_gray(),
            ),
        };
        f.render_widget(footer, foot);

        match &mut self.mode {
            Mode::Input(inp) => draw_input(f, inp),
            Mode::Pick(st) => {
                let items: Vec<ListItem> = self
                    .inv
                    .targets
                    .iter()
                    .map(|l| {
                        let file = l.target.place(&self.ctx);
                        let new = if l.target.is_new_file() { "  (new file)" } else { "" };
                        ListItem::new(Line::from(vec![l.id.clone().bold(), format!("   {file}{new}").dark_gray()]))
                    })
                    .collect();
                let r = popup(f.area(), 90, 70);
                f.render_widget(Clear, r);
                let list = List::new(items)
                    .block(Block::bordered().title(" Add a variable to… ").title_bottom(" Enter choose · c copy path · Esc cancel "))
                    .highlight_style(Style::new().add_modifier(Modifier::REVERSED))
                    .highlight_symbol("▶ ");
                f.render_stateful_widget(list, r, st);
            }
            Mode::Check { var, servers, picked, state } => {
                let items: Vec<ListItem> = servers
                    .iter()
                    .zip(picked.iter())
                    .map(|(l, p)| {
                        let mark = if *p { "[x] " } else { "[ ] " };
                        ListItem::new(Line::from(vec![
                            format!("{mark}{}", l.id).bold(),
                            format!("   {}", l.target.place(&self.ctx)).dark_gray(),
                        ]))
                    })
                    .collect();
                let r = popup(f.area(), 90, 70);
                f.render_widget(Clear, r);
                let title = format!(" Which MCP servers need {}? It moves into the {STORE} ", var.name);
                let list = List::new(items)
                    .block(Block::bordered().title(title).title_bottom(" Space tick · Enter review · Esc cancel "))
                    .highlight_style(Style::new().add_modifier(Modifier::REVERSED))
                    .highlight_symbol("▶ ");
                f.render_stateful_widget(list, r, state);
            }
            Mode::Confirm { text, scroll, .. } => {
                let lines: Vec<Line> = text.iter().map(|l| diff_line(l)).collect();
                let r = popup(f.area(), 90, 85);
                f.render_widget(Clear, r);
                f.render_widget(
                    Paragraph::new(lines)
                        .block(Block::bordered().title(" Review changes ").title_bottom(" y apply · n cancel · ↑↓ scroll "))
                        .wrap(Wrap { trim: false })
                        .scroll((*scroll, 0)),
                    r,
                );
            }
            Mode::Help => draw_help(f),
            Mode::Normal | Mode::Filter => {}
        }
    }

    fn draw_table(&mut self, f: &mut Frame, area: Rect) {
        let name_w = self.rows.iter().map(|&i| self.inv.vars[i].name.len()).max().unwrap_or(4).clamp(4, 36) as u16;
        let loc_w = self.rows.iter().map(|&i| self.inv.vars[i].loc.id.chars().count()).max().unwrap_or(8).clamp(8, 40) as u16;
        let rows: Vec<Row> = self
            .rows
            .iter()
            .map(|&i| {
                let v = &self.inv.vars[i];
                let flag = if v.plaintext_secret() { Cell::from("⚠".yellow()) } else { Cell::from(" ") };
                let value = match &v.value {
                    Value::Keychain => Cell::from("[keychain]".green()),
                    Value::Expansion(s) => Cell::from(s.clone().cyan()),
                    _ => Cell::from(v.display(self.reveal)),
                };
                Row::new(vec![flag, Cell::from(v.name.clone()), Cell::from(v.loc.id.clone().dark_gray()), value])
            })
            .collect();
        let empty = rows.is_empty();
        let table = Table::new(
            rows,
            [Constraint::Length(1), Constraint::Length(name_w), Constraint::Length(loc_w), Constraint::Fill(1)],
        )
        .header(Row::new(vec!["", "NAME", "LOCATION", "VALUE"]).bold())
        .block(Block::bordered())
        .row_highlight_style(Style::new().add_modifier(Modifier::REVERSED));
        f.render_stateful_widget(table, area, &mut self.table);
        if empty {
            let msg = if self.filter.is_empty() {
                "No variables yet. Press a to add one."
            } else {
                "Nothing matches the filter. Press Esc to clear it."
            };
            let inner = Rect { x: area.x + 2, y: area.y + 2, width: area.width.saturating_sub(4), height: 1 };
            f.render_widget(Line::from(msg.dark_gray()), inner);
        }
    }

    fn draw_detail(&self, f: &mut Frame, area: Rect) {
        let block = Block::bordered().title(" Details ");
        let Some(v) = self.selected() else {
            f.render_widget(block, area);
            return;
        };
        let mut lines = vec![
            Line::from(vec![v.name.clone().bold(), format!("  in {}", v.loc.id).into()]),
            Line::from(vec!["File: ".dark_gray(), v.loc.target.place(&self.ctx).into()]),
        ];
        if let Some(s) = &v.loc.server {
            lines.push(Line::from(vec!["MCP server: ".dark_gray(), s.clone().into()]));
        }
        let value = match &v.value {
            Value::Keychain => "stored in the macOS Keychain (service 8control)".to_string(),
            _ => v.display(self.reveal),
        };
        lines.push(Line::from(vec!["Value: ".dark_gray(), value.into()]));
        if v.plaintext_secret() {
            lines.push(Line::from(format!("Looks like a secret stored as plaintext. Press s to move it to the {STORE}.").yellow()));
        }
        let others: Vec<&EnvVar> = self.inv.named(&v.name).filter(|o| o.loc.id != v.loc.id).collect();
        if !others.is_empty() {
            let mut spans = vec!["Also in: ".dark_gray()];
            for (i, o) in others.iter().enumerate() {
                if i > 0 {
                    spans.push(", ".into());
                }
                let same = o.value == v.value || o.value == Value::Keychain || v.value == Value::Keychain;
                spans.push(if same { o.loc.id.clone().into() } else { format!("{} (different value)", o.loc.id).red() });
            }
            lines.push(Line::from(spans));
        }
        f.render_widget(Paragraph::new(lines).block(block).wrap(Wrap { trim: false }), area);
    }
}

fn popup(area: Rect, pct_w: u16, pct_h: u16) -> Rect {
    let w = area.width * pct_w / 100;
    let h = area.height * pct_h / 100;
    Rect { x: area.x + (area.width - w) / 2, y: area.y + (area.height - h) / 2, width: w, height: h }
}

fn fixed_popup(area: Rect, w: u16, h: u16) -> Rect {
    let w = w.min(area.width);
    let h = h.min(area.height);
    Rect { x: area.x + (area.width - w) / 2, y: area.y + (area.height - h) / 2, width: w, height: h }
}

fn draw_input(f: &mut Frame, inp: &Input) {
    let r = fixed_popup(f.area(), 80, 5);
    f.render_widget(Clear, r);
    let shown = if inp.hidden { "•".repeat(inp.buf.chars().count()) } else { inp.buf.clone() };
    let lines = vec![Line::from(vec![shown.into(), "▏".cyan()]), Line::from("")];
    f.render_widget(
        Paragraph::new(lines).block(
            Block::bordered()
                .title(inp.title.clone())
                .title_bottom(" Enter save · Esc cancel · Tab show/hide · Ctrl-U clear "),
        ),
        r,
    );
}

fn draw_help(f: &mut Frame) {
    let keys = [
        ("↑↓ j k", "move"),
        ("/", "filter by name, location or source"),
        ("e, Enter", "edit the value"),
        ("a", "add a variable (choose where first)"),
        ("d", "delete"),
        ("n", "rename"),
        ("i", "import an env file or project folder 8control missed"),
        ("c", "copy the file's path (also in the add list), to hand to an agent"),
        ("s", &*format!("secure into the {STORE} (user/settings vars: choose MCP servers)")),
        ("u", &*format!("move a {STORE} value back to plaintext")),
        ("v", "show or hide secret values"),
        ("r", "reload from disk"),
        ("q, Esc", "quit"),
    ];
    let mut lines: Vec<Line> = keys
        .iter()
        .map(|(k, d)| Line::from(vec![Span::styled(format!("{k:>10}  "), Style::new().bold()), (*d).into()]))
        .collect();
    lines.push(Line::from(""));
    lines.push(Line::from("Every change shows a diff first and is backed up to ~/.config/8control/backups.".dark_gray()));
    lines.push(Line::from("Run `8control undo` to restore the last change.".dark_gray()));
    let r = fixed_popup(f.area(), 76, lines.len() as u16 + 2);
    f.render_widget(Clear, r);
    f.render_widget(Paragraph::new(lines).block(Block::bordered().title(" Keys ").title_bottom(" any key to close ")), r);
}

fn diff_line(l: &str) -> Line<'static> {
    let s = l.to_string();
    let style = if l.starts_with("+++") || l.starts_with("---") {
        Style::new().bold()
    } else if l.starts_with('+') {
        Style::new().fg(Color::Green)
    } else if l.starts_with('-') {
        Style::new().fg(Color::Red)
    } else if l.starts_with("@@") {
        Style::new().fg(Color::Cyan)
    } else if l.starts_with("Note:") {
        Style::new().fg(Color::Yellow)
    } else {
        Style::new()
    };
    Line::styled(s, style)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};

    fn screen(app: &mut App) -> String {
        let mut t = Terminal::new(TestBackend::new(140, 30)).unwrap();
        t.draw(|f| app.draw(f)).unwrap();
        let buf = t.backend().buffer().clone();
        (0..buf.area.height)
            .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol().to_string()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn press(app: &mut App, c: KeyCode) {
        app.key(KeyEvent::new(c, KeyModifiers::NONE));
    }
    fn typ(app: &mut App, s: &str) {
        s.chars().for_each(|c| press(app, KeyCode::Char(c)));
    }

    static COPIED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
    fn fake_copy(s: &str) -> Result<()> {
        COPIED.lock().unwrap().push(s.to_string());
        Ok(())
    }

    #[test]
    fn s_on_settings_var_opens_server_checklist() {
        let dir = tempfile::tempdir().unwrap();
        let h = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(h.join(".claude")).unwrap();
        std::fs::write(h.join(".claude/settings.json"), r#"{"env":{"OPENAI_API_KEY":"sk-proj-abcdefghijklmnop"}}"#).unwrap();
        std::fs::write(
            h.join(".claude.json"),
            r#"{"mcpServers":{"blender":{"command":"uvx","args":["blender-mcp"]},"studio":{"command":"rbx-mcp"}}}"#,
        )
        .unwrap();
        // Only reads the store (for a clashing value); use the throwaway service.
        unsafe { std::env::set_var("EIGHTCONTROL_KEYCHAIN_SERVICE", "8control-test") };
        let mut app = App::new(Ctx::new(h.clone(), h.clone(), "/bin/8control".into()));
        app.copy = fake_copy;
        assert_eq!(app.selected().unwrap().name, "OPENAI_API_KEY");

        press(&mut app, KeyCode::Char('s'));
        assert!(matches!(app.mode, Mode::Check { .. }), "s opens the checklist");
        let s = screen(&mut app);
        assert!(s.contains("[ ] mcp:blender") && s.contains("[ ] mcp:studio"), "{s}");

        // Nothing ticked: Enter explains instead of reviewing.
        press(&mut app, KeyCode::Enter);
        assert!(matches!(app.mode, Mode::Check { .. }));
        assert!(screen(&mut app).contains("Tick at least one server"));

        press(&mut app, KeyCode::Char(' '));
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Char(' '));
        assert!(screen(&mut app).contains("[x] mcp:studio"));
        // Without a secret store (Linux CI has no Secret Service) the review
        // can't check for a clashing value; the checklist part is covered.
        if crate::platform::secrets::get("OPENAI_API_KEY").is_err() {
            return;
        }
        press(&mut app, KeyCode::Enter);
        let Mode::Confirm { text, .. } = &app.mode else { panic!("expected the review") };
        let text = text.join("\n");
        assert!(text.contains("mcp:blender") && text.contains("mcp:studio"), "{text}");
        assert!(!text.contains("sk-proj-abcdefghijklmnop"), "secret masked");
        // Nothing is stored or written before `y`.
        assert!(std::fs::read_to_string(h.join(".claude/settings.json")).unwrap().contains("OPENAI_API_KEY"));
        press(&mut app, KeyCode::Esc);
    }

    #[test]
    fn c_copies_the_file_path() {
        let dir = tempfile::tempdir().unwrap();
        let h = dir.path().canonicalize().unwrap();
        let proj = h.join("app");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::write(proj.join(".env.local"), "PORT=1\n").unwrap();
        let mut app = App::new(Ctx::new(h.clone(), proj.clone(), "/bin/8control".into()));
        app.copy = fake_copy;

        press(&mut app, KeyCode::Char('c'));
        let want = proj.join(".env.local").display().to_string();
        assert!(COPIED.lock().unwrap().contains(&want));
        assert!(screen(&mut app).contains("Copied "), "status shows the copy");

        // In the add list, `c` copies the highlighted place's file, even before it exists.
        press(&mut app, KeyCode::Char('a'));
        let first = app.inv.targets[0].target.file().unwrap().display().to_string();
        press(&mut app, KeyCode::Char('c'));
        assert!(matches!(app.mode, Mode::Pick(_)), "stays in the list");
        assert!(COPIED.lock().unwrap().contains(&first));
    }

    #[test]
    fn add_edit_delete_through_the_ui() {
        let dir = tempfile::tempdir().unwrap();
        let h = dir.path().canonicalize().unwrap();
        std::fs::write(h.join(".zshrc"), "export API_TOKEN=abcdefghijklmnopqrstuvwx\nexport EDITOR=vim\n").unwrap();
        let mut app = App::new(Ctx::new(h.clone(), h.clone(), "/bin/8control".into()));

        let s = screen(&mut app);
        assert!(s.contains("API_TOKEN") && s.contains("EDITOR"), "{s}");
        assert!(!s.contains("abcdefghijklmnopqrstuvwx"), "secret is masked:\n{s}");
        assert!(s.contains("1 plaintext secret"));

        // Filter.
        press(&mut app, KeyCode::Char('/'));
        typ(&mut app, "edit");
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.rows.len(), 1);
        assert_eq!(app.selected().unwrap().name, "EDITOR");

        // Edit EDITOR → nano, review, apply.
        press(&mut app, KeyCode::Char('e'));
        press(&mut app, KeyCode::Char('u')); // plain 'u' types a letter in the input
        app.key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        typ(&mut app, "nano");
        press(&mut app, KeyCode::Enter);
        assert!(matches!(app.mode, Mode::Confirm { .. }));
        assert!(screen(&mut app).contains("+export EDITOR=nano"));
        press(&mut app, KeyCode::Char('y'));
        assert!(std::fs::read_to_string(h.join(".zshrc")).unwrap().contains("export EDITOR=nano\n"));
        assert!(matches!(app.status, Some((_, false))), "{:?}", app.status);

        // Add a variable to .zshrc.
        press(&mut app, KeyCode::Esc); // clear filter
        press(&mut app, KeyCode::Char('a'));
        assert!(screen(&mut app).contains("Add a variable to"));
        let idx = app.inv.targets.iter().position(|t| t.id == "shell:.zshrc").unwrap();
        for _ in 0..idx {
            press(&mut app, KeyCode::Down);
        }
        press(&mut app, KeyCode::Enter);
        typ(&mut app, "NEW_ONE");
        press(&mut app, KeyCode::Enter);
        typ(&mut app, "hello");
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Char('y'));
        assert!(std::fs::read_to_string(h.join(".zshrc")).unwrap().contains("export NEW_ONE=hello\n"));

        // Delete it again.
        let pos = app.rows.iter().position(|&i| app.inv.vars[i].name == "NEW_ONE").unwrap();
        app.table.select(Some(pos));
        press(&mut app, KeyCode::Char('d'));
        press(&mut app, KeyCode::Char('y'));
        assert!(!std::fs::read_to_string(h.join(".zshrc")).unwrap().contains("NEW_ONE"));

        // Help opens and closes; settings.json secure is refused with a message.
        press(&mut app, KeyCode::Char('?'));
        assert!(screen(&mut app).contains("Keys"));
        press(&mut app, KeyCode::Char('x'));
        assert!(matches!(app.mode, Mode::Normal));
    }
}
