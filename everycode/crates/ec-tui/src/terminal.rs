//! The one way into and out of the interface's terminal modes, shared by the
//! main loop, the panic hook and foreground commands.

use ratatui::crossterm::{
    cursor::Show,
    event::{
        DisableBracketedPaste, DisableFocusChange, DisableMouseCapture, EnableBracketedPaste,
        EnableFocusChange, EnableMouseCapture, KeyboardEnhancementFlags,
        PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
    },
    execute,
    terminal::{
        EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
        supports_keyboard_enhancement,
    },
};
use std::io::{self, Write};
use std::sync::atomic::{AtomicU8, Ordering::SeqCst};

/// What has to be undone: nothing, the screen modes, or those and the
/// keyboard flags.
static STATE: AtomicU8 = AtomicU8::new(OUT);
const OUT: u8 = 0;
const IN: u8 = 1;
const ENHANCED: u8 = 2;

pub fn enter(out: &mut impl Write) -> io::Result<()> {
    // Set first, so a failure half way is still undone by `leave`.
    STATE.store(IN, SeqCst);
    enable_raw_mode()?;
    execute!(
        out,
        EnterAlternateScreen,
        EnableMouseCapture,
        EnableBracketedPaste,
        EnableFocusChange
    )?;
    if supports_keyboard_enhancement().unwrap_or(false) {
        STATE.store(ENHANCED, SeqCst);
        execute!(
            out,
            PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
        )?;
    }
    Ok(())
}

/// Does nothing when the terminal is not entered, so it is safe to call twice
/// and from a panic hook. Every step is tried; the first failure is returned.
pub fn leave(out: &mut impl Write) -> io::Result<()> {
    let state = STATE.swap(OUT, SeqCst);
    if state == OUT {
        return Ok(());
    }
    // The flags belong to the alternate screen: pop them before leaving it.
    let popped = if state == ENHANCED {
        execute!(out, PopKeyboardEnhancementFlags)
    } else {
        Ok(())
    };
    let screen = execute!(
        out,
        DisableFocusChange,
        DisableBracketedPaste,
        DisableMouseCapture,
        LeaveAlternateScreen,
        Show
    );
    let raw = disable_raw_mode();
    popped.and(screen).and(raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leave_undoes_once() {
        for (state, pops) in [(IN, false), (ENHANCED, true)] {
            STATE.store(state, SeqCst);
            let mut out = Vec::new();
            leave(&mut out).unwrap();
            let text = String::from_utf8(out).unwrap();
            let alt = text.find("\x1b[?1049l").unwrap();
            assert!(text.contains("\x1b[?1004l"), "focus reporting off");
            assert_eq!(text.find("\x1b[<1u").is_some_and(|p| p < alt), pops);
            let mut again = Vec::new();
            leave(&mut again).unwrap();
            assert!(again.is_empty());
        }
    }
}
