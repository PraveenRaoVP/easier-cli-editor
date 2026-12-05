//! System clipboard: wl-clipboard on Wayland, xclip/xsel on X11, and an
//! OSC 52 escape (write-only) plus in-memory fallback everywhere else.

use std::io::{Read, Write};
use std::process::{Command, Stdio};

use ez_core::Clipboard;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Backend {
    Wayland,
    Xclip,
    Xsel,
    Osc52,
}

pub struct SystemClipboard {
    backend: Backend,
    memory: Option<String>,
}

fn has(cmd: &str) -> bool {
    std::env::var_os("PATH").map(|paths| std::env::split_paths(&paths).any(|p| p.join(cmd).is_file())).unwrap_or(false)
}

impl SystemClipboard {
    pub fn detect() -> Self {
        let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some();
        let x11 = std::env::var_os("DISPLAY").is_some();
        let backend = if wayland && has("wl-copy") && has("wl-paste") {
            Backend::Wayland
        } else if x11 && has("xclip") {
            Backend::Xclip
        } else if x11 && has("xsel") {
            Backend::Xsel
        } else {
            Backend::Osc52
        };
        SystemClipboard { backend, memory: None }
    }

    pub fn backend_name(&self) -> &'static str {
        match self.backend {
            Backend::Wayland => "wl-clipboard",
            Backend::Xclip => "xclip",
            Backend::Xsel => "xsel",
            Backend::Osc52 => "osc52",
        }
    }
}

fn run_get(cmd: &str, args: &[&str]) -> Option<String> {
    let mut child = Command::new(cmd).args(args).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let mut s = String::new();
    child.stdout.take()?.read_to_string(&mut s).ok()?;
    child.wait().ok()?.success().then_some(s)
}

fn run_set(cmd: &str, args: &[&str], text: &str) -> bool {
    let Ok(mut child) =
        Command::new(cmd).args(args).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()
    else {
        return false;
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(text.as_bytes());
    }
    child.wait().map(|s| s.success()).unwrap_or(false)
}

fn base64(input: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if chunk.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}

impl Clipboard for SystemClipboard {
    fn get(&mut self) -> Option<String> {
        let got = match self.backend {
            Backend::Wayland => run_get("wl-paste", &["--no-newline"]),
            Backend::Xclip => run_get("xclip", &["-selection", "clipboard", "-o"]),
            Backend::Xsel => run_get("xsel", &["--clipboard", "--output"]),
            Backend::Osc52 => None,
        };
        got.or_else(|| self.memory.clone())
    }

    fn set(&mut self, text: &str) {
        self.memory = Some(text.to_string());
        let ok = match self.backend {
            Backend::Wayland => run_set("wl-copy", &[], text),
            Backend::Xclip => run_set("xclip", &["-selection", "clipboard"], text),
            Backend::Xsel => run_set("xsel", &["--clipboard", "--input"], text),
            Backend::Osc52 => false,
        };
        if !ok {
            let seq = format!("\x1b]52;c;{}\x07", base64(text.as_bytes()));
            let mut out = std::io::stdout();
            let _ = out.write_all(seq.as_bytes());
            let _ = out.flush();
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn base64_encodes() {
        assert_eq!(super::base64(b"hello"), "aGVsbG8=");
        assert_eq!(super::base64(b"hi!"), "aGkh");
    }
}
