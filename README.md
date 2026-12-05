# ez

A local-first, terminal-native IDE written in Rust. Vim-grade modal editing and
GUI-style mouse editing are both first-class, and you can switch between them at
any moment.

```
 EXPLORER: DEMO               │▎ UserService.java ● ×   app.py ×
 ▾ src                        │  3  package com.acme;
   ▾ main                     │  2
     ▾ java                   │  1  import java.util.List;
       ▾ com                  │  4  public class UserService {
         ▾ acme               │  1      private final UserRepository repo;
             UserService.java │  2
 ▸ target                     │  3      public List<User> findAll() {
   pom.xml                    │  4          return repo.findAll();
 NORMAL  HYBRID  src/main/java/com/acme/UserService.java ●     Ln 4, Col 8  Spaces: 4  UTF-8  LF  Java
```

## Status

**Phase 1 (foundation) is implemented.** See [docs/ROADMAP.md](docs/ROADMAP.md) for
what is done and what comes next (LSP, Git, terminal, tasks, AI, debugging, templates…).

* Modal Vim engine: motions, operators, text objects, counts, registers, macros, dot-repeat, undo groups
* Standard (mouse-first) editing engine
* Vim / Mouse / Hybrid interaction modes, toggled with **F2** or **Ctrl+Shift+M**
* Multi-cursor editing (Alt-n / Ctrl-d, Ctrl+click)
* Tabs, vertical and horizontal splits, mouse-resizable
* File explorer with create / rename / delete, `.gitignore`-aware
* Fuzzy file finder (Ctrl-P), command palette (F1), `:` commands with completion and history
* tree-sitter highlighting: Java, Python, PHP, JavaScript, TypeScript/TSX, C, C++, Rust, JSON, YAML, HTML, CSS, Bash, Markdown
* Regex search with incremental highlighting, `:s` substitution
* Buffer-word autocompletion
* Layered TOML settings (global and per workspace), recent workspaces
* System clipboard via wl-clipboard, xclip/xsel or OSC 52

## Build and run

```sh
cargo build --release
./target/release/ez                 # current folder as workspace
./target/release/ez ~/code/my-api   # a folder
./target/release/ez src/Main.java   # a file; its project root becomes the workspace
cargo install --path crates/ez-tui  # install `ez` into ~/.cargo/bin
```

Inside ez: **F1** command palette · **Ctrl-P** open file · **F2** switch interaction
mode · **Alt-E** explorer · **`:help`** full key reference ([docs/KEYBINDINGS.md](docs/KEYBINDINGS.md)).

## Configuration

`:config` opens `~/.config/ez/config.toml`; `:config workspace` opens
`<project>/.ez/settings.toml`, whose keys override the global file. Changes apply when
you save. `ez --print-config` prints the defaults.

## Terminal support

* Mouse: SGR mouse reporting (every modern terminal).
* **Ctrl+Shift+M** needs the kitty keyboard protocol (kitty, ghostty, foot, WezTerm,
  Alacritty ≥ 0.13). Everywhere else use **F2** or `:mode`. `:info` shows what was detected.
* Truecolor theme `tokyonight` by default; `:theme terminal` uses your terminal's palette.

## Development

```sh
cargo test --workspace      # unit and behaviour tests (the Vim engine is tested key by key)
cargo clippy --workspace --all-targets
cargo fmt
```

The architecture is described in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md). Agent
instructions for AI-assisted development live in [AGENTS.md](AGENTS.md) (imported by
`CLAUDE.md` and `GEMINI.md`).
