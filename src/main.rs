mod app;
mod form;
mod line_edit;
mod ui;

use ratatui::crossterm::{
    event::{
        DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
        KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
    },
    execute,
    terminal::supports_keyboard_enhancement,
};
use std::io::stdout;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    if std::env::args().nth(1).as_deref() == Some("--version") {
        println!("db-xctr {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    if std::env::args().nth(1).as_deref() == Some("--update") {
        return update();
    }
    // ratatui::init installs a panic hook that leaves raw mode and the alternate screen;
    // wrap it so mouse capture, bracketed paste and the keyboard protocol are switched off too.
    let mut terminal = ratatui::init();
    // Kitty keyboard protocol where the terminal has it: Ctrl-Backspace, Ctrl-Enter, Ctrl-/
    // and Ctrl-Shift-Z arrive as themselves. Never on Windows: crossterm reports no support.
    let kitty = matches!(supports_keyboard_enhancement(), Ok(true))
        && execute!(
            stdout(),
            PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
        )
        .is_ok();
    let ratatui_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if kitty {
            let _ = execute!(stdout(), PopKeyboardEnhancementFlags);
        }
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

    if kitty {
        let _ = execute!(stdout(), PopKeyboardEnhancementFlags);
    }
    let _ = execute!(stdout(), DisableMouseCapture);
    let _ = execute!(stdout(), DisableBracketedPaste);
    ratatui::restore();
    result
}

/// Hands over to the installer script next to the installed exe; it fetches the latest
/// GitHub release. The script can replace this exe while it runs (it renames it first).
#[cfg(windows)]
fn update() -> anyhow::Result<()> {
    let exe = std::env::current_exe()?;
    let dir = exe.parent().unwrap_or(std::path::Path::new("."));
    let script = dir.join("install.ps1");
    anyhow::ensure!(
        script.exists(),
        "no install.ps1 next to {}: this copy was not installed with install.ps1",
        exe.display()
    );
    let status = std::process::Command::new("powershell.exe")
        // Started from PowerShell 7 we inherit its module path, and Windows PowerShell then
        // loads the wrong modules (Get-FileHash goes missing). Let it build its own.
        .env_remove("PSModulePath")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(&script)
        .arg("-Update")
        .arg("-Dir")
        .arg(dir)
        .status()?;
    anyhow::ensure!(status.success(), "update failed");
    Ok(())
}

#[cfg(not(windows))]
fn update() -> anyhow::Result<()> {
    anyhow::bail!(
        "--update is Windows only; download the latest release from {}/releases",
        env!("CARGO_PKG_REPOSITORY")
    )
}
