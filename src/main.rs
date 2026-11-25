mod app;
mod form;
mod ui;

use ratatui::crossterm::{
    event::{DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture},
    execute,
};
use std::io::stdout;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // ratatui::init installs a panic hook that leaves raw mode and the alternate screen;
    // wrap it so mouse capture and bracketed paste are switched off too.
    let mut terminal = ratatui::init();
    let ratatui_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = execute!(stdout(), DisableMouseCapture);
        let _ = execute!(stdout(), DisableBracketedPaste);
        ratatui_hook(info);
    }));
    // Bracketed paste is optional: the legacy Windows console has none (paste arrives as keys).
    let _ = execute!(stdout(), EnableBracketedPaste);
    let result = match execute!(stdout(), EnableMouseCapture) {
        Ok(()) => app::run(&mut terminal).await,
        Err(e) => Err(e.into()),
    };

    let _ = execute!(stdout(), DisableMouseCapture);
    let _ = execute!(stdout(), DisableBracketedPaste);
    ratatui::restore();
    result
}
