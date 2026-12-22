use crate::{
    cli::{Options, Protocol},
    display::escape,
};
use std::{
    env,
    io::{self, IsTerminal},
};

pub struct Terminal {
    pub tty: bool,
    pub kitty: bool,
    /// SSH_CONNECTION, SSH_CLIENT or SSH_TTY is present.
    pub ssh: bool,
    pub reason: &'static str,
    pub name: String,
    pub version: String,
    pub cols: usize,
    pub rows: usize,
    pub cell_width: u32,
    pub cell_height: u32,
    pub estimated_cell: bool,
}

impl Terminal {
    pub fn detect(opts: &Options) -> Self {
        let tty = io::stdout().is_terminal();
        let name = env::var_os("TERM_PROGRAM").unwrap_or_default();
        let term = env::var_os("TERM").unwrap_or_default();
        let mux = ["TMUX", "STY", "ZELLIJ"]
            .iter()
            .any(|key| env::var_os(key).is_some())
            || term.as_encoded_bytes().starts_with(b"screen")
            || term.as_encoded_bytes().starts_with(b"tmux");
        let known =
            known_graphics(|key| env::var_os(key).map(|v| v.to_string_lossy().into_owned()));
        let ssh = ["SSH_CONNECTION", "SSH_CLIENT", "SSH_TTY"]
            .iter()
            .any(|key| env::var_os(key).is_some());
        let (kitty, reason) = select(tty, opts, mux, ssh, known);
        let mut result = Self {
            tty,
            kitty,
            ssh,
            reason,
            name: escape(&name),
            version: escape(&env::var_os("TERM_PROGRAM_VERSION").unwrap_or_default()),
            cols: 80,
            rows: 24,
            cell_width: 8,
            cell_height: 16,
            estimated_cell: true,
        };
        if tty {
            let mut size = std::mem::MaybeUninit::<libc::winsize>::zeroed();
            // SAFETY: ioctl writes a winsize to a valid pointer; no terminal mode changes.
            if unsafe { libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, size.as_mut_ptr()) } == 0
            {
                let size = unsafe { size.assume_init() };
                if size.ws_col > 0 {
                    result.cols = usize::from(size.ws_col);
                }
                if size.ws_row > 0 {
                    result.rows = usize::from(size.ws_row);
                }
                if size.ws_col > 0
                    && size.ws_row > 0
                    && size.ws_xpixel >= size.ws_col
                    && size.ws_ypixel >= size.ws_row
                {
                    result.cell_width = u32::from(size.ws_xpixel) / u32::from(size.ws_col);
                    result.cell_height = u32::from(size.ws_ypixel) / u32::from(size.ws_row);
                    result.estimated_cell = false;
                }
            }
        }
        if let Some(width) = opts.width {
            result.cols = width;
        }
        result
    }
}

/// Whether the environment names a terminal that draws lsa's Kitty graphics.
/// Ghostty and Rex were checked by eye; the others claim support, from the
/// version whose source handles anonymous, chunked placements that stay with
/// their row. Nothing is ever sent to ask the terminal: reading a reply would
/// mean raw mode and input handling.
fn known_graphics(var: impl Fn(&str) -> Option<String>) -> bool {
    let term = var("TERM").unwrap_or_default();
    // Programs with a built-in terminal pass on the variables of the one they
    // were started from. Emacs alone may really be Ghostty's own terminal core.
    if ["NVIM", "VIM_TERMINAL"]
        .iter()
        .any(|key| var(key).is_some())
    {
        return false;
    }
    if ["xterm-ghostty", "xterm-kitty", "xterm-rex"].contains(&term.as_str()) {
        return true;
    }
    // xterm also claims plain TERM values but leaves TERM_PROGRAM as it was.
    let inherited = ["INSIDE_EMACS", "TERMINAL_EMULATOR", "XTERM_VERSION"]
        .iter()
        .any(|key| var(key).is_some());
    // Alacritty, foot and others inherit TERM_PROGRAM but set their own TERM.
    let own_term = ["xterm", "ghostty", "kitty", "rex", "wezterm", "rio"]
        .iter()
        .any(|prefix| term.starts_with(prefix));
    if inherited || !own_term {
        return false;
    }
    let program = var("TERM_PROGRAM").unwrap_or_default();
    if ["ghostty", "kitty", "rex"].contains(&program.as_str()) {
        return true;
    }
    // Windows terminals forward their name into WSL, but its console layer
    // does not reliably pass images through.
    if var("WSL_DISTRO_NAME").is_some() {
        return false;
    }
    let version = var("TERM_PROGRAM_VERSION").unwrap_or_default();
    let since = |minimum: [u32; 3]| numbers(&version) >= minimum;
    match program.as_str() {
        // Release and nightly builds start with a date; distributions may not.
        "WezTerm" => {
            let date = numbers(&version)[0];
            !(10_000_000..20_240_128).contains(&date)
        }
        "Kaku" => true,
        "iTerm.app" => since([3, 6, 7]),
        "WarpTerminal" => since([0, 2025, 3]),
        "rio" => since([0, 4, 12]),
        // Konsole sets no TERM_PROGRAM. Neither do GNOME Terminal and others
        // built on VTE, which may have been started from it.
        "" => {
            var("VTE_VERSION").is_none()
                && var("KONSOLE_VERSION").is_some_and(|v| numbers(&v)[0] >= 22_04_00)
        }
        _ => false,
    }
}

/// The first three numbers of a version such as `v0.2026.04.29` or `3.6.7beta1`.
fn numbers(version: &str) -> [u32; 3] {
    let mut parts = version.trim_start_matches('v').split('.').map(|part| {
        let digits = part.bytes().take_while(u8::is_ascii_digit).count();
        part[..digits].parse().unwrap_or(0)
    });
    std::array::from_fn(|_| parts.next().unwrap_or(0))
}

// SSH follows the hyperlink policy: a forwarded TERM=xterm-ghostty would
// otherwise stream up to the whole image budget over the connection unasked.
fn select(tty: bool, opts: &Options, mux: bool, ssh: bool, known: bool) -> (bool, &'static str) {
    if !tty {
        (false, "stdout is not a terminal")
    } else if opts.no_images || opts.one || opts.protocol == Protocol::None {
        (false, "text requested")
    } else if opts.protocol == Protocol::Kitty {
        (true, "explicit Kitty override")
    } else if mux {
        (false, "multiplexer: graphics not auto-enabled")
    } else if ssh {
        (false, "SSH session: graphics not auto-enabled")
    } else if known {
        (true, "environment names a Kitty graphics terminal")
    } else {
        (false, "unknown terminal")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn conservative_detection() {
        let mut opts = Options::default();
        assert!(!select(false, &opts, false, false, true).0);
        assert!(!select(true, &opts, true, false, true).0);
        assert!(!select(true, &opts, false, false, false).0);
        assert!(select(true, &opts, false, false, true).0);
        // A forwarded Ghostty TERM over SSH stays text unless forced.
        assert_eq!(
            select(true, &opts, false, true, true),
            (false, "SSH session: graphics not auto-enabled")
        );
        opts.protocol = Protocol::Kitty;
        assert!(select(true, &opts, true, false, false).0);
        assert!(select(true, &opts, false, true, false).0);
        assert!(!select(false, &opts, false, false, true).0);
        opts.no_images = true;
        assert!(!select(true, &opts, false, false, true).0);
    }
    #[test]
    fn graphics_hints_name_supporting_terminals() {
        let known = |vars: &str| {
            known_graphics(|key| {
                vars.split(' ')
                    .filter_map(|pair| pair.split_once('='))
                    .find(|(name, _)| *name == key)
                    .map(|(_, value)| value.to_owned())
            })
        };
        for vars in [
            "TERM=xterm-256color TERM_PROGRAM=ghostty",
            "TERM=xterm-256color TERM_PROGRAM=kitty",
            "TERM=xterm-256color TERM_PROGRAM=rex",
            "TERM=xterm-ghostty",
            "TERM=xterm-kitty",
            "TERM=xterm-rex TERM_PROGRAM=other",
            "TERM=xterm-ghostty INSIDE_EMACS=30.1,ghostel",
            "TERM=xterm-ghostty XTERM_VERSION=XTerm(390)",
            "TERM=xterm-ghostty TERM_PROGRAM=ghostty WSL_DISTRO_NAME=Debian",
            "TERM=xterm-256color TERM_PROGRAM=WezTerm TERM_PROGRAM_VERSION=20240203-110809-5046fc22",
            "TERM=wezterm TERM_PROGRAM=WezTerm TERM_PROGRAM_VERSION=20240128-202157-1e552d76",
            "TERM=xterm-256color TERM_PROGRAM=WezTerm TERM_PROGRAM_VERSION=0-unstable-2026-12-10",
            "TERM=xterm-256color TERM_PROGRAM=iTerm.app TERM_PROGRAM_VERSION=3.6.7",
            "TERM=xterm-256color TERM_PROGRAM=iTerm.app TERM_PROGRAM_VERSION=3.10.0beta1",
            "TERM=xterm-256color TERM_PROGRAM=WarpTerminal TERM_PROGRAM_VERSION=v0.2026.04.29.08.56.stable_01",
            "TERM=rio TERM_PROGRAM=rio TERM_PROGRAM_VERSION=0.4.12",
            "TERM=xterm-256color TERM_PROGRAM=Kaku",
            "TERM=xterm-256color KONSOLE_VERSION=220400",
            "TERM=xterm-256color KONSOLE_VERSION=251201",
        ] {
            assert!(known(vars), "{vars}");
        }
        for vars in [
            "",
            "TERM=xterm-256color",
            "TERM=dumb TERM_PROGRAM=rex",
            "TERM=xterm-256color TERM_PROGRAM=Rex",
            "TERM=xterm-256color TERM_PROGRAM=rexterm",
            "TERM=tmux-256color TERM_PROGRAM=tmux",
            // Too old to draw these images, or to keep them in place.
            "TERM=xterm-256color TERM_PROGRAM=WezTerm TERM_PROGRAM_VERSION=20230712-072601-f4abf8fd",
            "TERM=xterm-256color TERM_PROGRAM=iTerm.app TERM_PROGRAM_VERSION=3.6.6",
            "TERM=xterm-256color TERM_PROGRAM=iTerm.app",
            "TERM=xterm-256color TERM_PROGRAM=WarpTerminal TERM_PROGRAM_VERSION=v0.2024.12.18.08.02.stable_04",
            "TERM=rio TERM_PROGRAM=rio TERM_PROGRAM_VERSION=0.4.9",
            "TERM=xterm-256color KONSOLE_VERSION=210802",
            // Started from a supporting terminal, but not one.
            "TERM=alacritty TERM_PROGRAM=WezTerm TERM_PROGRAM_VERSION=20240203-110809-5046fc22",
            "TERM=foot KONSOLE_VERSION=251201",
            "TERM=xterm XTERM_VERSION=XTerm(390) KONSOLE_VERSION=251201",
            "TERM=xterm-256color VTE_VERSION=7600 KONSOLE_VERSION=251201",
            "TERM=xterm-256color XTERM_VERSION=XTerm(390) TERM_PROGRAM=WezTerm TERM_PROGRAM_VERSION=20240203-110809-5046fc22",
            "TERM=xterm-256color TERM_PROGRAM=vscode KONSOLE_VERSION=251201",
            "TERM=xterm-256color TERM_PROGRAM=ghostty NVIM=/run/user/1000/nvim.1.0",
            "TERM=xterm-ghostty TERM_PROGRAM=ghostty VIM_TERMINAL=901",
            "TERM=xterm-256color TERM_PROGRAM=ghostty INSIDE_EMACS=30.1,vterm",
            "TERM=xterm-256color KONSOLE_VERSION=251201 TERMINAL_EMULATOR=JetBrains-JediTerm",
            "TERM=xterm-256color TERM_PROGRAM=WezTerm WSL_DISTRO_NAME=Debian",
        ] {
            assert!(!known(vars), "{vars}");
        }
    }
}
