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

**Phases 1 (foundation), 2 (developer tooling) and 3 (advanced IDE) are implemented.** See
[docs/ROADMAP.md](docs/ROADMAP.md) for what is done and what comes next (AI, plugins…).

* Modal Vim engine: motions, operators, text objects, counts, registers, macros, dot-repeat, undo groups
* Standard (mouse-first) editing engine
* Vim / Mouse / Hybrid interaction modes, toggled with **F2** or **Ctrl+Shift+M**
* Multi-cursor editing (Alt-n / Ctrl-d, Ctrl+click)
* Tabs, vertical and horizontal splits, mouse-resizable
* File explorer with create / rename / delete, `.gitignore`-aware
* Fuzzy file finder (Ctrl-P), command palette (F1), `:` commands with completion and history
* tree-sitter highlighting: Java, Python, PHP, JavaScript, TypeScript/TSX, C, C++, Rust, JSON, YAML, HTML, CSS, Bash, Markdown
* Regex search with incremental highlighting, `:s` substitution
* Language servers (Java, Python, PHP, JS/TS, C/C++, Rust, JSON, YAML, Bash, HTML, CSS…): completion,
  hover, signature help, go to definition/references, rename, code actions, formatting, inline diagnostics
* Code folding (indent-based)
* Project-wide search and replace with preview (Alt-F)
* Git screen in the spirit of GitHub Desktop (Alt-G): stage files, hunks or single lines, commit/amend,
  history graph, branches, stashes, cherry-pick, revert, merge/rebase with conflict resolution,
  push/pull/fetch, GitHub pull requests via `gh`; change signs in the editor gutter
* Integrated terminals (Alt-T): several PTYs, splits, shell picker, searchable scrollback
* Tasks detected from Maven, Gradle, npm/pnpm/yarn, uv/pip, composer, Cargo, CMake and Make, plus `.ez/tasks.toml`
* Bottom panel with Problems, Output, Terminal, Results, Debug and Console (Alt-J)
* Debugger (DAP): breakpoints, conditional / hit-count breakpoints and logpoints, stepping, call stack,
  variables, watches, a debug console; lldb-dap, gdb, debugpy, vscode-js-debug; `.ez/launch.toml` or `.vscode/launch.json`
* New projects from templates (`:newproject`): Spring Boot, FastAPI, Laravel, Angular, React+Vite, Next.js,
  CMake, Rust, Docker Compose, GitHub Actions, plus your own in `~/.config/ez/templates`
* Database explorer (`:db`): SQLite, PostgreSQL, MySQL/MariaDB, MongoDB; SQL from any buffer, results grid, export
* API client: `.http` files, environments, response chaining, cURL / OpenAPI / Postman import (Alt-Enter sends)
* Docker and Compose manager (`:docker`) with environment profiles (`.ez/profiles.toml`)
* Sessions: open files, layout, folds, terminals, marks and breakpoints come back when you reopen a workspace
* Layered TOML settings (global and per workspace), recent workspaces
* System clipboard via wl-clipboard, xclip/xsel or OSC 52

## Build and run

Requirements to build from source: **Rust >= 1.85** (edition 2024) and a **C compiler** (`cc`/`gcc`/`clang`, for bundled tree-sitter grammars and SQLite).

```sh
make doctor                         # verify toolchain & optional runtime tools
make                                # build release binary at target/release/ez
make install                        # install `ez` to ~/.local/bin (override with PREFIX=/usr/local)
make update                         # pull latest changes (fast-forward) and reinstall `ez`
./install.sh                        # one-step check + release build + install
```

Or using Cargo directly:

```sh
cargo build --release --locked
./target/release/ez                 # current folder as workspace
./target/release/ez ~/code/my-api   # a folder
./target/release/ez src/Main.java   # a file; its project root becomes the workspace
cargo install --path crates/ez-tui --locked
```

### Deploying to another machine

Run `make dist` to produce a portable archive (`dist/ez-<version>-<target>.tar.gz`) containing the release binary and `install.sh`. On any compatible machine (no Rust toolchain needed):

```sh
tar -xzf ez-*.tar.gz
cd ez-* && ./install.sh             # installs to ~/.local/bin (or PREFIX=/usr/local ./install.sh)
```

Inside ez: **F1** command palette · **Ctrl-P** open file · **F2** switch interaction
mode · **Alt-E** explorer · **Alt-F** search · **Alt-G** git · **Alt-T** terminal ·
**Alt-J** panel · **`:help`** full key reference ([docs/KEYBINDINGS.md](docs/KEYBINDINGS.md)).

## Configuration

`:config` opens `~/.config/ez/config.toml`; `:config workspace` opens
`<project>/.ez/settings.toml`, whose keys override the global file. Changes apply when
you save. `ez --print-config` prints the defaults.

## Language servers

ez starts the language server for a file's language when its command is on `PATH`
(for example `clangd`, `rust-analyzer`, `basedpyright-langserver`,
`typescript-language-server`, `jdtls`, `intelephense`). `:lsp` lists what is running and
what to install. Set `EZ_NO_LSP=1` to disable language servers.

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
