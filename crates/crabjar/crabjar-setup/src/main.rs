use anyhow::{Context, Result};
use crossterm::{
    event::{self, Event, KeyCode},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{
    backend::CrosstermBackend,
    layout::{Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, List, ListItem, ListState, Paragraph},
    Terminal,
};

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};

/// Known CrabJar MCP servers with metadata.
#[derive(Debug)]
struct ToolDef {
    name: &'static str,
    binary: &'static str,
    description: &'static str,
    default_timeout: u64,
    default_connect_timeout: Option<u64>,
}

const KNOWN_TOOLS: &[ToolDef] = &[
    ToolDef {
        name: "crabjar-core",
        binary: "crabjar-core-mcp",
        description: "Core tools: state management, exec pipeline, guard gating, trust layers",
        default_timeout: 120,
        default_connect_timeout: Some(30),
    },
    ToolDef {
        name: "analyze",
        binary: "analyze-mcp-server",
        description: "Code/JS/firmware/HAR/APK binary analysis (8 specialized analyzers)",
        default_timeout: 300,
        default_connect_timeout: Some(60),
    },
    ToolDef {
        name: "compress",
        binary: "crabjar-compress-mcp",
        description: "Knowledge compression pipeline",
        default_timeout: 120,
        default_connect_timeout: None,
    },
    ToolDef {
        name: "unsloth",
        binary: "crabjar-unsloth-mcp",
        description: "Training data management and fine-tuning job control",
        default_timeout: 300,
        default_connect_timeout: Some(60),
    },
    ToolDef {
        name: "code-audit",
        binary: "crabjar-code-audit-mcp",
        description: "Security audit of code, binaries, and web applications",
        default_timeout: 600,
        default_connect_timeout: Some(60),
    },
    ToolDef {
        name: "herdr",
        binary: "crabjar-herdr-mcp",
        description: "Terminal multiplexer control (sessions, panes, machines)",
        default_timeout: 120,
        default_connect_timeout: None,
    },
    ToolDef {
        name: "usage-history",
        binary: "crabjar-usage-history-mcp",
        description: "Tool usage telemetry and history tracking",
        default_timeout: 60,
        default_connect_timeout: None,
    },
    ToolDef {
        name: "kdeconnect",
        binary: "kdeconnect-mcp",
        description: "KDE Connect device integration (notifications, files)",
        default_timeout: 60,
        default_connect_timeout: None,
    },
    ToolDef {
        name: "ssh-file",
        binary: "ssh-file-mcp",
        description: "Remote file operations over SSH",
        default_timeout: 120,
        default_connect_timeout: None,
    },
    ToolDef {
        name: "bitwarden",
        binary: "bitwarden-mcp",
        description: "Password manager integration (Vaultwarden)",
        default_timeout: 60,
        default_connect_timeout: None,
    },
    ToolDef {
        name: "phone",
        binary: "phone-mcp",
        description: "Phone device control (Pixel 9a via KDE Connect)",
        default_timeout: 120,
        default_connect_timeout: None,
    },
];

/// A discovered tool with its resolved binary path.
#[derive(Debug, Clone)]
struct DiscoveredTool {
    def: &'static ToolDef,
    path: PathBuf,
    selected: bool,
}

enum Step {
    Discovery,
    Selection,
    Preview,
    Done,
}

struct App {
    step: Step,
    discovered: Vec<DiscoveredTool>,
    not_found: Vec<&'static ToolDef>,
    list_state: ListState,
    hermes_config_path: PathBuf,
    generated_yaml: String,
    error: Option<String>,
    should_quit: bool,
}

impl App {
    fn new() -> Result<Self> {
        let home = Self::dirs_home()?;
        let hermes_config_path = home.join(".hermes/config.yaml");

        Ok(Self {
            step: Step::Discovery,
            discovered: Vec::new(),
            not_found: Vec::new(),
            list_state: ListState::default(),
            hermes_config_path,
            generated_yaml: String::new(),
            error: None,
            should_quit: false,
        })
    }

    fn dirs_home() -> Result<PathBuf> {
        let home = std::env::var("HOME").context("HOME environment variable not set")?;
        Ok(PathBuf::from(home))
    }

    fn discover_tools(&mut self) {
        // Search paths: PATH, then common build locations
        let mut search_dirs: Vec<PathBuf> = vec![
            PathBuf::from("/home/crombo/projects/active/crabjar/target/release"),
            PathBuf::from("./target/release"),
        ];

        // Also check PATH
        if let Some(path) = std::env::var_os("PATH") {
            for dir in std::env::split_paths(&path) {
                search_dirs.push(dir);
            }
        }

        for def in KNOWN_TOOLS {
            let mut found_path: Option<PathBuf> = None;

            for dir in &search_dirs {
                let candidate = dir.join(def.binary);
                if candidate.is_file() && is_executable(&candidate) {
                    found_path = Some(candidate);
                    break;
                }
            }

            match found_path {
                Some(path) => {
                    // Pre-select core tools by default
                    let selected = matches!(def.name, "crabjar-core" | "analyze" | "herdr");
                    self.discovered.push(DiscoveredTool {
                        def,
                        path,
                        selected,
                    });
                }
                None => {
                    self.not_found.push(def);
                }
            }
        }

        // Select all discovered by default if we found anything
        if !self.discovered.is_empty() {
            for tool in &mut self.discovered {
                tool.selected = true;
            }
        }
    }

    fn generate_config(&mut self) -> Result<()> {
        let selected: Vec<&DiscoveredTool> = self
            .discovered
            .iter()
            .filter(|t| t.selected)
            .collect();

        if selected.is_empty() {
            self.error = Some("No tools selected.".to_string());
            return Err(anyhow::anyhow!("no tools selected"));
        }

        // Build mcp_servers config
        let mut servers: HashMap<String, serde_yaml::Mapping> = HashMap::new();

        for tool in &selected {
            let mut server_config = serde_yaml::Mapping::new();
            server_config.insert(
                "command".into(),
                format!("{}", tool.path.display()).into(),
            );
            server_config.insert(
                "timeout".into(),
                tool.def.default_timeout.into(),
            );
            if let Some(ct) = tool.def.default_connect_timeout {
                server_config.insert("connect_timeout".into(), ct.into());
            }

            // Special env for unsloth
            if tool.def.name == "unsloth" {
                let mut env = serde_yaml::Mapping::new();
                env.insert(
                    "UNSLOTH_API_URL".into(),
                    "http://ftw3:8081".into(),
                );
                server_config.insert("env".into(), env.into());
            }

            servers.insert(tool.def.name.to_string(), server_config);
        }

        // Generate YAML string for preview
        let mut lines = Vec::new();
        lines.push("# Generated by crabjar-setup".to_string());
        lines.push("# CrabJar MCP servers for Hermes Agent".to_string());
        lines.push(String::new());
        lines.push("mcp_servers:".to_string());

        for tool in &selected {
            let name = tool.def.name;
            if servers.contains_key(name) {

                // Manually format for readability
                lines.push(format!("  {}:", name));
                lines.push(format!(
                    "    command: \"{}\"",
                    tool.path.display()
                ));
                lines.push(format!("    timeout: {}", tool.def.default_timeout));
                if let Some(ct) = tool.def.default_connect_timeout {
                    lines.push(format!("    connect_timeout: {}", ct));
                }
                if name == "unsloth" {
                    lines.push("    env:".to_string());
                    lines.push("      UNSLOTH_API_URL: \"http://ftw3:8081\"".to_string());
                }
                lines.push(String::new());
            }
        }

        self.generated_yaml = lines.join("\n");
        Ok(())
    }

    fn write_config(&mut self) -> Result<()> {
        let config_path = &self.hermes_config_path;

        // Read existing config if it exists
        let mut existing: serde_yaml::Mapping = if config_path.exists() {
            let content = std::fs::read_to_string(config_path)
                .with_context(|| format!("Failed to read {}", config_path.display()))?;
            let parsed: serde_yaml::Value = serde_yaml::from_str(&content)
                .with_context(|| format!("Failed to parse YAML in {}", config_path.display()))?;
            match parsed {
                serde_yaml::Value::Mapping(m) => m,
                _ => serde_yaml::Mapping::new(),
            }
        } else {
            // Create parent directory if needed
            if let Some(parent) = config_path.parent() {
                std::fs::create_dir_all(parent)
                    .with_context(|| format!("Failed to create {}", parent.display()))?;
            }
            serde_yaml::Mapping::new()
        };

        // Parse our generated config and merge
        let new_config: serde_yaml::Value =
            serde_yaml::from_str(&self.generated_yaml).context("Failed to parse generated config")?;

        if let serde_yaml::Value::Mapping(new_map) = new_config {
            for (key, value) in new_map {
                existing.insert(key, value);
            }
        }

        // Write back
        let output = serde_yaml::to_string(&existing).context("Failed to serialize config")?;
        std::fs::write(config_path, &output)
            .with_context(|| format!("Failed to write {}", config_path.display()))?;

        Ok(())
    }
}

fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    if let Ok(metadata) = std::fs::metadata(path) {
        return metadata.permissions().mode() & 0o111 != 0;
    }
    false
}

fn main() -> Result<()> {
    // Set up terminal
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    // Create app and discover tools
    let mut app = App::new()?;
    app.discover_tools();

    // Main loop
    let result = run_app(&mut terminal, &mut app);

    // Restore terminal
    disable_raw_mode()?;
    execute!(terminal.backend_mut(), LeaveAlternateScreen)?;
    terminal.show_cursor()?;

    result
}

fn run_app(terminal: &mut Terminal<CrosstermBackend<io::Stdout>>, app: &mut App) -> Result<()> {
    while !app.should_quit {
        terminal.draw(|f| ui(f, app)).context("Failed to draw UI")?;

        if event::poll(std::time::Duration::from_millis(100))? {
            if let Event::Key(key) = event::read()? {
                handle_key(app, key);
            }
        }
    }
    Ok(())
}

fn handle_key(app: &mut App, key: crossterm::event::KeyEvent) {
    match app.step {
        Step::Discovery => match key.code {
            KeyCode::Enter | KeyCode::Char(' ') => {
                if !app.discovered.is_empty() {
                    app.list_state.select(Some(0));
                    app.step = Step::Selection;
                }
            }
            KeyCode::Esc | KeyCode::Char('q') => app.should_quit = true,
            _ => {}
        },
        Step::Selection => match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                let i = match app.list_state.selected() {
                    Some(i) if i > 0 => i - 1,
                    _ => 0,
                };
                app.list_state.select(Some(i));
            }
            KeyCode::Down | KeyCode::Char('j') => {
                let i = match app.list_state.selected() {
                    Some(i) if i + 1 < app.discovered.len() => i + 1,
                    _ => 0,
                };
                app.list_state.select(Some(i));
            }
            KeyCode::Char(' ') => {
                if let Some(i) = app.list_state.selected() {
                    if i < app.discovered.len() {
                        app.discovered[i].selected = !app.discovered[i].selected;
                    }
                }
            }
            KeyCode::Enter => {
                if app.generate_config().is_ok() {
                    app.step = Step::Preview;
                }
            }
            KeyCode::Esc => app.step = Step::Discovery,
            KeyCode::Char('q') => app.should_quit = true,
            _ => {}
        },
        Step::Preview => match key.code {
            KeyCode::Enter | KeyCode::Char('y') => {
                match app.write_config() {
                    Ok(()) => app.step = Step::Done,
                    Err(e) => app.error = Some(e.to_string()),
                }
            }
            KeyCode::Esc | KeyCode::Char('n') => app.step = Step::Selection,
            KeyCode::Char('q') => app.should_quit = true,
            _ => {}
        },
        Step::Done => match key.code {
            KeyCode::Enter | KeyCode::Char('q') | KeyCode::Esc => app.should_quit = true,
            _ => {}
        },
    }
}

fn ui(f: &mut ratatui::Frame, app: &App) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(3), Constraint::Min(10), Constraint::Length(3)].as_ref())
        .split(f.area());

    draw_header(f, chunks[0], app);
    draw_body(f, chunks[1], app);
    draw_footer(f, chunks[2], app);
}

fn draw_header(f: &mut ratatui::Frame, area: Rect, app: &App) {
    let step_label = match app.step {
        Step::Discovery => "DISCOVERY",
        Step::Selection => "SELECT TOOLS",
        Step::Preview => "PREVIEW CONFIG",
        Step::Done => "COMPLETE",
    };

    let title = Line::from(vec![
        Span::styled(" crabjar-setup ", Style::default().fg(Color::Black).bg(Color::Cyan)),
        Span::styled(format!("  {}  ", step_label), Style::default().fg(Color::Cyan)),
    ]);

    f.render_widget(Paragraph::new(title).block(Block::default()), area);
}

fn draw_body(f: &mut ratatui::Frame, area: Rect, app: &App) {
    match app.step {
        Step::Discovery => draw_discovery(f, area, app),
        Step::Selection => draw_selection(f, area, app),
        Step::Preview => draw_preview(f, area, app),
        Step::Done => draw_done(f, area, app),
    }
}

fn draw_discovery(f: &mut ratatui::Frame, area: Rect, app: &App) {
    let mut items = Vec::new();

    if app.discovered.is_empty() {
        items.push(ListItem::new(
            "No CrabJar MCP server binaries found.\n\n\
             Build them first:\n\
             \x20 cargo build --release -p crabjar-core-mcp -p analyze-mcp-server\n\n\
             Press q to exit.",
        ));
    } else {
        items.push(ListItem::new(format!(
            "Found {} CrabJar MCP server(s):",
            app.discovered.len()
        )));
        items.push(ListItem::new(""));

        for tool in &app.discovered {
            items.push(ListItem::new(format!(
                "  [{}] {} — {}",
                "x",
                tool.def.name,
                tool.def.description
            )));
            items.push(ListItem::new(format!(
                "      binary: {}",
                tool.path.display()
            )));
        }

        if !app.not_found.is_empty() {
            items.push(ListItem::new(""));
            items.push(ListItem::new(format!(
                "{} not found (not built or not on PATH):",
                app.not_found.len()
            )));
            for def in &app.not_found {
                items.push(ListItem::new(format!("  [ ] {} ({})", def.name, def.binary)));
            }
        }

        items.push(ListItem::new(""));
        items.push(ListItem::new(
            "Press Enter to continue to tool selection",
        ));
    }

    if let Some(err) = &app.error {
        items.push(ListItem::new(format!("\nERROR: {}", err)));
    }

    f.render_widget(
        List::new(items).block(
            Block::default()
                .borders(Borders::ALL)
                .title(" Tool Discovery "),
        ),
        area,
    );
}

fn draw_selection(f: &mut ratatui::Frame, area: Rect, app: &App) {
    let items: Vec<ListItem> = app
        .discovered
        .iter()
        .map(|tool| {
            let check = if tool.selected { "x" } else { " " };
            ListItem::new(format!(
                "[{}] {} — {}\n    {}",
                check, tool.def.name, tool.def.description, tool.path.display()
            ))
        })
        .collect();

    f.render_stateful_widget(
        List::new(items).block(
            Block::default()
                .borders(Borders::ALL)
                .title(format!(
                    " Select Tools ({}/{} selected) ",
                    app.discovered.iter().filter(|t| t.selected).count(),
                    app.discovered.len()
                )),
        ),
        area,
        &mut app.list_state.clone(),
    );
}

fn draw_preview(f: &mut ratatui::Frame, area: Rect, app: &App) {
    let mut lines = vec![
        Line::from(format!(
            "Target: {}",
            app.hermes_config_path.display()
        )),
        Line::from(""),
    ];

    for line in app.generated_yaml.lines() {
        lines.push(Line::from(line));
    }

    lines.push(Line::from(""));
    lines.push(Line::from(
        "Press Enter/y to write config, Esc/n to go back",
    ));

    if let Some(err) = &app.error {
        lines.push(Line::from(format!("ERROR: {}", err)));
    }

    f.render_widget(
        Paragraph::new(lines).block(
            Block::default()
                .borders(Borders::ALL)
                .title(" Config Preview "),
        ),
        area,
    );
}

fn draw_done(f: &mut ratatui::Frame, area: Rect, app: &App) {
    let count = app.discovered.iter().filter(|t| t.selected).count();
    let lines = vec![
        Line::from(""),
        Line::from(Span::styled(
            format!("  Successfully configured {} CrabJar MCP server(s)", count),
            Style::default().fg(Color::Green).add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
        Line::from(format!(
            "  Config written to: {}",
            app.hermes_config_path.display()
        )),
        Line::from(""),
        Line::from("  Next steps:"),
        Line::from("    1. Restart Hermes Agent"),
        Line::from("    2. Tools will be available as mcp_{server}_{tool}"),
        Line::from("    3. Verify with: hermes doctor --mcp"),
        Line::from(""),
        Line::from("  Press Enter or q to exit"),
    ];

    f.render_widget(
        Paragraph::new(lines).block(
            Block::default()
                .borders(Borders::ALL)
                .title(" Setup Complete "),
        ),
        area,
    );
}

fn draw_footer(f: &mut ratatui::Frame, area: Rect, app: &App) {
    let help = match app.step {
        Step::Discovery => "Enter: continue | q: quit",
        Step::Selection => "↑/j: down | ↓/k: up | space: toggle | Enter: next | Esc: back | q: quit",
        Step::Preview => "Enter/y: write | Esc/n: back | q: quit",
        Step::Done => "Enter/q: exit",
    };

    f.render_widget(Paragraph::new(help), area);
}


