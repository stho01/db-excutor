mod app;
mod ui;

use ratatui::crossterm::{
    event::{DisableMouseCapture, EnableMouseCapture},
    execute,
};
use std::io::stdout;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // ratatui::init installs a panic hook that leaves raw mode and the alternate screen;
    // wrap it so mouse capture is switched off too.
    let mut terminal = ratatui::init();
    let ratatui_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = execute!(stdout(), DisableMouseCapture);
        ratatui_hook(info);
    }));
    let result = match execute!(stdout(), EnableMouseCapture) {
        Ok(()) => app::run(&mut terminal).await,
        Err(e) => Err(e.into()),
    };

    let _ = execute!(stdout(), DisableMouseCapture);
    ratatui::restore();
    result
}
