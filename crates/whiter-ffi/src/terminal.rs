//! Shells in containers, and serial consoles of VMs.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use whiter_client::{ClientError, Console, Guarded};
use whiter_console::{Cell, Color as CellColor, Terminal};

use crate::actions::{ActionWatcher, CONSENT};
use crate::keys::{HeldKeys, SpecialKey};
use crate::{BridgeError, Cluster};

/// Output that arrives together is shown together.
const COLLECT: Duration = Duration::from_millis(8);
const COLLECT_BYTES: usize = 256 * 1024;

/// Letters that look the same.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct TerminalRun {
    pub text: String,
    pub column: u16,
    /// Cells that it covers.
    pub cells: u16,
    /// `0xRRGGBB`. Without it, that of the theme.
    pub color: Option<u32>,
    pub background: Option<u32>,
    pub bold: bool,
    pub dim: bool,
    pub italic: bool,
    pub underlined: bool,
    /// Both colors are exchanged.
    pub inverse: bool,
}

#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct TerminalLine {
    pub runs: Vec<TerminalRun>,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct TerminalView {
    pub columns: u16,
    pub rows: u16,
    pub lines: Vec<TerminalLine>,
    /// `None` while it is hidden.
    pub cursor_row: Option<u16>,
    pub cursor_column: u16,
    pub title: Option<String>,
    /// How many lines someone has scrolled back.
    pub scrolled: u32,
}

#[derive(Debug, Clone, PartialEq, uniffi::Enum)]
pub enum TerminalStatus {
    Live {
        revision: u64,
    },
    /// With the reason, unless it is the usual end.
    Ended {
        reason: Option<String>,
    },
}

enum Input {
    Data(Vec<u8>),
    Size(u16, u16),
}

struct Shared {
    terminal: Mutex<Terminal>,
    status: watch::Sender<TerminalStatus>,
}

impl Shared {
    fn with<T>(&self, use_it: impl FnOnce(&mut Terminal) -> T) -> T {
        use_it(&mut self.terminal.lock().unwrap_or_else(PoisonError::into_inner))
    }

    fn changed(&self) {
        self.status.send_modify(|status| {
            if let TerminalStatus::Live { revision } = status {
                *revision += 1;
            }
        });
    }
}

/// Connected as long as it exists.
#[derive(uniffi::Object)]
pub struct TerminalConsole {
    shared: Arc<Shared>,
    input: mpsc::UnboundedSender<Input>,
    connection: JoinHandle<()>,
}

impl Drop for TerminalConsole {
    fn drop(&mut self) {
        self.connection.abort();
    }
}

impl TerminalConsole {
    fn start(console: Console, columns: u16, rows: u16) -> Self {
        let shared = Arc::new(Shared {
            terminal: Mutex::new(Terminal::new(columns, rows)),
            status: watch::Sender::new(TerminalStatus::Live { revision: 0 }),
        });
        let (input, inputs) = mpsc::unbounded_channel();
        let shown = Arc::clone(&shared);
        let connection = tokio::spawn(async move {
            let end = connect(&shown, console, inputs).await;
            let reason = end.err().map(|err| err.explain());
            shown.status.send_replace(TerminalStatus::Ended { reason });
        });
        Self {
            shared,
            input,
            connection,
        }
    }

    /// Whoever types wants to see what happens.
    fn send(&self, data: Vec<u8>) {
        self.shared.with(Terminal::scroll_to_end);
        let _ = self.input.send(Input::Data(data));
    }
}

async fn connect(
    shared: &Shared,
    mut console: Console,
    mut inputs: mpsc::UnboundedReceiver<Input>,
) -> Result<(), ClientError> {
    loop {
        tokio::select! {
            data = console.output.next() => {
                let Some(mut data) = data? else {
                    return Ok(());
                };
                let collected = async {
                    while data.len() < COLLECT_BYTES {
                        match console.output.next().await {
                            Ok(Some(more)) => data.extend(more),
                            end => return Some(end),
                        }
                    }
                    None
                };
                let end = tokio::time::timeout(COLLECT, collected).await.ok().flatten();
                let answer = shared.with(|terminal| terminal.feed(&data));
                shared.changed();
                if !answer.is_empty() {
                    console.input.send(&answer).await?;
                }
                if let Some(end) = end {
                    return end.map(|_| ());
                }
            }
            input = inputs.recv() => match input {
                Some(Input::Data(data)) => console.input.send(&data).await?,
                Some(Input::Size(columns, rows)) => console.input.resize(columns, rows).await?,
                None => return Ok(()),
            },
        }
    }
}

#[uniffi::export(async_runtime = "tokio")]
impl TerminalConsole {
    /// Waits until something is different than at `revision`.
    pub async fn wait(&self, revision: u64) -> TerminalStatus {
        let mut status = self.shared.status.subscribe();
        let seen = TerminalStatus::Live { revision };
        let status = status.wait_for(|status| *status != seen).await;
        status.map_or(TerminalStatus::Ended { reason: None }, |status| {
            status.clone()
        })
    }

    pub fn view(&self) -> TerminalView {
        self.shared.with(|terminal| view(terminal))
    }

    /// The shell is told as well.
    pub fn resize(&self, columns: u16, rows: u16) {
        self.shared.with(|terminal| terminal.resize(columns, rows));
        self.shared.changed();
        let _ = self.input.send(Input::Size(columns, rows));
    }

    /// Goes back to earlier output, or forward again.
    pub fn scroll(&self, lines: i32) {
        self.shared.with(|terminal| terminal.scroll(lines));
        self.shared.changed();
    }

    pub fn type_text(&self, text: String, held: HeldKeys) {
        let encode = |terminal: &mut Terminal| terminal.encode_text(&text, held.modifiers());
        self.send(self.shared.with(encode));
    }

    pub fn press(&self, key: SpecialKey, held: HeldKeys) {
        if let Some(key) = key.terminal_key() {
            let encode = |terminal: &mut Terminal| terminal.encode_key(key, held.modifiers());
            self.send(self.shared.with(encode));
        }
    }

    /// Programs that ask for it are told that nobody has typed this.
    pub fn paste(&self, text: String) {
        self.send(self.shared.with(|terminal| terminal.encode_paste(&text)));
    }
}

#[uniffi::export(async_runtime = "tokio")]
impl Cluster {
    /// It may need an approval. `service` is one of a stack.
    pub async fn open_terminal(
        &self,
        vmid: u32,
        service: Option<String>,
        columns: u16,
        rows: u16,
        watcher: Arc<dyn ActionWatcher>,
    ) -> Result<Arc<TerminalConsole>, BridgeError> {
        let workload = self.client().workload(vmid).await?;
        let guarded = Guarded::terminal(&workload, service.as_deref(), columns, rows);
        let ask = |_: &_| watcher.awaits_approval();
        let permission = self.client().call_guarded(&guarded, CONSENT, ask).await?;
        let console = self.client().open_terminal(&permission).await?;
        Ok(Arc::new(TerminalConsole::start(console, columns, rows)))
    }
}

fn view(terminal: &Terminal) -> TerminalView {
    let screen = terminal.screen();
    let (rows, columns) = screen.size();
    let (rows, columns) = (rows.get(), columns.get());
    let scrolled = screen.scrollback();
    let (row, column) = screen.cursor_position();
    let is_shown = !screen.hide_cursor() && scrolled == 0;
    let line = |row| {
        let cells = (0..columns).filter_map(|column| Some((column, screen.cell(row, column)?)));
        TerminalLine { runs: runs(cells) }
    };
    TerminalView {
        columns,
        rows,
        lines: (0..rows).map(line).collect(),
        cursor_row: is_shown.then_some(row),
        cursor_column: column.min(columns.saturating_sub(1)),
        title: terminal.title().map(str::to_owned),
        scrolled: u32::try_from(scrolled).unwrap_or(u32::MAX),
    }
}

fn runs<'a>(cells: impl Iterator<Item = (u16, &'a Cell)>) -> Vec<TerminalRun> {
    let mut runs: Vec<TerminalRun> = Vec::new();
    // Letters that may come from another font can be wider than a cell, and must not move the
    // others.
    let mut can_grow = false;
    for (column, cell) in cells {
        if cell.is_wide_continuation() {
            continue;
        }
        let text = if cell.has_contents() {
            cell.contents()
        } else {
            " "
        };
        let mut letters = text.chars();
        let is_simple = letters.next().is_some_and(|c| c < '\u{2600}') && letters.next().is_none();
        let run = TerminalRun {
            text: text.to_owned(),
            column,
            cells: if cell.is_wide() { 2 } else { 1 },
            color: color(cell.fgcolor(), cell.bold()),
            background: color(cell.bgcolor(), false),
            bold: cell.bold(),
            dim: cell.dim(),
            italic: cell.italic(),
            underlined: cell.underline(),
            inverse: cell.inverse(),
        };
        match runs.last_mut() {
            Some(last) if can_grow && is_simple && looks_like(last, &run) => {
                last.text.push_str(text);
                last.cells += run.cells;
            }
            _ => runs.push(run),
        }
        can_grow = is_simple && !cell.is_wide();
    }
    // Nothing is drawn for blanks at the end.
    while let Some(last) = runs.pop_if(|last| is_plain(last)) {
        let text = last.text.trim_end_matches(' ');
        if !text.is_empty() {
            let blanks = u16::try_from(last.text.len() - text.len()).unwrap_or_default();
            runs.push(TerminalRun {
                text: text.to_owned(),
                cells: last.cells.saturating_sub(blanks),
                ..last
            });
            break;
        }
    }
    runs
}

/// Whether only its letters are visible.
fn is_plain(run: &TerminalRun) -> bool {
    run.background.is_none() && !run.inverse && !run.underlined
}

fn looks_like(run: &TerminalRun, other: &TerminalRun) -> bool {
    let look = |run: &TerminalRun| {
        (
            (run.color, run.background, run.inverse),
            (run.bold, run.dim, run.italic, run.underlined),
        )
    };
    look(run) == look(other)
}

/// The same colors as in the desktop client.
fn color(color: CellColor, is_bright: bool) -> Option<u32> {
    const NAMED: [u32; 16] = [
        0x1A_1A1A, 0xEF_4444, 0x10_B981, 0xF5_9E0B, 0x3B_82F6, 0xA7_8BFA, 0x22_D3EE, 0xD4_D4D4,
        0x6B_7280, 0xF8_7171, 0x34_D399, 0xFB_BF24, 0x60_A5FA, 0xC4_B5FD, 0x67_E8F9, 0xFF_FFFF,
    ];
    let rgb = |r, g, b| u32::from_be_bytes([0, r, g, b]);
    match color {
        CellColor::Default => None,
        CellColor::Rgb(r, g, b) => Some(rgb(r, g, b)),
        CellColor::Idx(index @ 0..=15) => {
            let index = if is_bright && index < 8 {
                index + 8
            } else {
                index
            };
            NAMED.get(usize::from(index)).copied()
        }
        // Six steps for each of the three colors.
        CellColor::Idx(index @ 16..=231) => {
            let index = index - 16;
            let step = |step: u8| if step == 0 { 0 } else { 55 + 40 * step };
            Some(rgb(step(index / 36), step(index / 6 % 6), step(index % 6)))
        }
        CellColor::Idx(index) => {
            let gray = 8 + 10 * (index - 232);
            Some(rgb(gray, gray, gray))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equal_letters_are_drawn_together() {
        let mut terminal = Terminal::new(20, 3);
        terminal.feed("ab \x1b[31mred\x1b[0m\r\n\u{6f22}x\r\n\x1b[7m \x1b[0m".as_bytes());
        let view = view(&terminal);
        assert_eq!((view.columns, view.rows), (20, 3));
        let shown = |row: usize| -> Vec<(String, u16, u16)> {
            let line = view.lines.get(row);
            let runs = line.map(|line| line.runs.clone()).unwrap_or_default();
            let runs = runs.into_iter();
            runs.map(|run| (run.text, run.column, run.cells)).collect()
        };
        let run = |text: &str, column, cells| (text.to_owned(), column, cells);
        assert_eq!(shown(0), [run("ab ", 0, 3), run("red", 3, 3)]);
        // The one after a wide letter is where it belongs.
        assert_eq!(shown(1), [run("\u{6f22}", 0, 2), run("x", 2, 1)]);
        assert_eq!(shown(2), [run(" ", 0, 1)]);
        assert_eq!((view.cursor_row, view.cursor_column), (Some(2), 1));
    }
}
