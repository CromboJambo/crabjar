//! Ratatui TUI for `crabjar models tui` — model discovery in a herdr pane.
//!
//! Layout: endpoint list (left) with status glyphs; model detail (right) for
//! the selected endpoint. Keys: j/k or arrows to move, Tab/Enter to switch
//! panes, `/` to filter models, `r` to re-probe, `q`/Esc to quit.
//!
//! Probing runs on a background tokio task so the UI stays responsive;
//! results are delivered through an unbounded channel and merged into app
//! state on each event-loop tick. Rendering lives in [`render`].

mod render;

use std::time::Duration;

use crossterm::{
    event::{self, Event, KeyCode, KeyEventKind},
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use ratatui::{Terminal, backend::CrosstermBackend, widgets::ListState};

use super::models::{EndpointConfig, ModelEntry, ProbeResult, probe_all};

/// App state for the TUI. Fields are crate-visible so [`render`] can draw.
pub(crate) struct App {
    pub(crate) endpoints: Vec<EndpointConfig>,
    client: reqwest::Client,
    pub(crate) results: Vec<Option<ProbeResult>>,
    pub(crate) endpoint_state: ListState,
    pub(crate) model_state: ListState,
    pub(crate) focus_models: bool,
    pub(crate) filter: String,
    pub(crate) filtering: bool,
    pub(crate) probing: bool,
    pub(crate) last_refresh: Option<String>,
    pub(crate) should_quit: bool,
    /// Receiver for background probe results (Some while a probe is running).
    rx: Option<tokio::sync::mpsc::UnboundedReceiver<Vec<ProbeResult>>>,
}

impl App {
    fn new(endpoints: Vec<EndpointConfig>, client: reqwest::Client) -> Self {
        let mut endpoint_state = ListState::default();
        endpoint_state.select(Some(0));
        Self {
            endpoints,
            client,
            results: Vec::new(),
            endpoint_state,
            model_state: ListState::default(),
            focus_models: false,
            filter: String::new(),
            filtering: false,
            probing: false,
            last_refresh: None,
            should_quit: false,
            rx: None,
        }
    }

    pub(crate) fn selected_endpoint(&self) -> Option<usize> {
        self.endpoint_state.selected()
    }

    /// Spawn a background re-probe; the UI keeps rendering while it runs.
    fn start_probe(&mut self) {
        // A probe is already in flight — ignore.
        if self.rx.is_some() {
            return;
        }
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        self.rx = Some(rx);
        self.probing = true;
        // results placeholder sized to endpoints so the left pane shows ◌
        self.results = vec![None; self.endpoints.len()];

        let client = self.client.clone();
        let endpoints = self.endpoints.clone();
        match tokio::runtime::Handle::try_current() {
            Ok(handle) => {
                handle.spawn(async move {
                    let results = probe_all(&endpoints, &client).await;
                    let _ = tx.send(results);
                });
            }
            Err(_) => {
                // No runtime context (shouldn't happen under #[tokio::main]):
                // don't leave the UI stuck on "probing…".
                self.probing = false;
                self.rx = None;
            }
        }
    }

    /// Drain any finished probe results into app state.
    fn drain_probe_results(&mut self) {
        // Take the receiver out so we can mutate self while draining.
        let Some(mut rx) = self.rx.take() else {
            return;
        };
        // Unbounded channel written only by the probe task; try_recv loop is safe.
        let mut drained = false;
        loop {
            match rx.try_recv() {
                Ok(results) => {
                    for (i, result) in results.into_iter().enumerate() {
                        if i < self.results.len() {
                            self.results[i] = Some(result);
                        }
                    }
                    drained = true;
                }
                Err(tokio::sync::mpsc::error::TryRecvError::Empty) => break,
                // Probe task died (panic/cancel): stop showing "probing…".
                Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => {
                    drained = true;
                    break;
                }
            }
        }
        if drained {
            self.probing = false;
            self.last_refresh = Some(chrono::Local::now().format("%H:%M:%S").to_string());
        } else {
            // Still in flight — put the receiver back.
            self.rx = Some(rx);
        }
    }

    /// Filtered model list for the selected endpoint.
    pub(crate) fn visible_models(&self) -> Vec<&ModelEntry> {
        let Some(idx) = self.selected_endpoint() else {
            return Vec::new();
        };
        let Some(Some(result)) = self.results.get(idx) else {
            return Vec::new();
        };
        let filter_lower = self.filter.to_lowercase();
        result
            .models
            .iter()
            .filter(|m| {
                filter_lower.is_empty()
                    || m.id.to_lowercase().contains(&filter_lower)
                    || m.quant
                        .as_deref()
                        .is_some_and(|q| q.to_lowercase().contains(&filter_lower))
            })
            .collect()
    }
}

/// Run the TUI until quit. Terminal state is restored on every exit path.
pub async fn run(endpoints: Vec<EndpointConfig>, client: reqwest::Client) -> Result<(), String> {
    enable_raw_mode().map_err(|e| format!("raw mode: {}", e))?;
    let mut stdout = std::io::stdout();
    execute!(stdout, EnterAlternateScreen).map_err(|e| format!("alt screen: {}", e))?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend).map_err(|e| format!("terminal: {}", e))?;

    let mut app = App::new(endpoints, client);
    app.start_probe();

    let result = run_loop(&mut terminal, &mut app);

    disable_raw_mode().ok();
    execute!(terminal.backend_mut(), LeaveAlternateScreen).ok();
    terminal.show_cursor().ok();
    result
}

fn run_loop(
    terminal: &mut Terminal<CrosstermBackend<std::io::Stdout>>,
    app: &mut App,
) -> Result<(), String> {
    loop {
        if app.should_quit {
            return Ok(());
        }
        app.drain_probe_results();
        terminal
            .draw(|f| render::ui(f, app))
            .map_err(|e| format!("draw: {}", e))?;

        // 100ms poll keeps drain + redraw fresh without burning CPU.
        if event::poll(Duration::from_millis(100)).map_err(|e| format!("poll: {}", e))?
            && let Event::Key(key) = event::read().map_err(|e| format!("read: {}", e))?
            && key.kind == KeyEventKind::Press
        {
            handle_key(app, key.code);
        }
    }
}

fn handle_key(app: &mut App, code: KeyCode) {
    // Filter mode swallows everything except Enter/Esc/backspace/chars.
    if app.filtering {
        match code {
            KeyCode::Esc => {
                app.filtering = false;
                app.filter.clear();
                app.model_state.select(Some(0));
            }
            KeyCode::Enter => app.filtering = false,
            KeyCode::Backspace => {
                app.filter.pop();
            }
            KeyCode::Char(c) => app.filter.push(c),
            _ => {}
        }
        return;
    }

    match code {
        KeyCode::Char('q') | KeyCode::Esc => app.should_quit = true,
        KeyCode::Char('r') => app.start_probe(),
        KeyCode::Char('/') => {
            app.filtering = true;
            app.focus_models = true;
        }
        KeyCode::Tab | KeyCode::Enter => app.focus_models = !app.focus_models,
        KeyCode::Char('j') | KeyCode::Down => move_selection(app, 1),
        KeyCode::Char('k') | KeyCode::Up => move_selection(app, -1),
        KeyCode::Char('g') => select_edge(app, true),
        KeyCode::Char('G') => select_edge(app, false),
        _ => {}
    }
}

fn move_selection(app: &mut App, delta: i32) {
    if app.focus_models {
        let len = app.visible_models().len();
        if len == 0 {
            return;
        }
        let cur = app.model_state.selected().unwrap_or(0) as i32;
        let next = (cur + delta).clamp(0, len as i32 - 1);
        app.model_state.select(Some(next as usize));
    } else {
        let len = app.endpoints.len();
        if len == 0 {
            return;
        }
        let cur = app.endpoint_state.selected().unwrap_or(0) as i32;
        let next = (cur + delta).clamp(0, len as i32 - 1);
        app.endpoint_state.select(Some(next as usize));
        app.model_state.select(Some(0));
    }
}

fn select_edge(app: &mut App, first: bool) {
    if app.focus_models {
        let len = app.visible_models().len();
        if len > 0 {
            app.model_state
                .select(Some(if first { 0 } else { len - 1 }));
        }
    } else {
        let len = app.endpoints.len();
        if len > 0 {
            app.endpoint_state
                .select(Some(if first { 0 } else { len - 1 }));
        }
    }
}
