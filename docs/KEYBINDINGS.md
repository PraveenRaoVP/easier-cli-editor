# ez key reference

Close this tab with `:q`. Switch interaction mode any time with **F2**,
**Ctrl+Shift+M** (terminals with the kitty keyboard protocol) or `:mode vim|mouse|hybrid`.

| Mode | Keyboard | Mouse |
|------|----------|-------|
| HYBRID (default) | Vim modal editing | click, drag, wheel, menus; dragging enters Visual mode |
| VIM | Vim modal editing | left to the terminal (native text selection) |
| MOUSE | GUI-style: typing inserts, Shift+arrows select | click, drag, double/triple-click, Ctrl+click adds cursors |

## Global

| Key | Action |
|-----|--------|
| F1 / Ctrl+Shift+P | Command palette |
| Ctrl-P | File finder dialog (`Ctrl-B` switches between workspace search and folder browser; `Ctrl-V` opens in a split) |
| F2 | Cycle interaction mode |
| Alt-E | Show / focus / hide the explorer |
| Alt-W | Close tab |
| Alt-. / Alt-, | Next / previous tab |
| Alt-F | Project search and replace (sidebar) |
| Alt-J | Show / hide the bottom panel (Problems, Output, Terminal) |
| Alt-M | Problems |
| Alt-T | Focus a terminal (opens one if needed); again to return to the editor |
| Alt-G | Git screen |
| `:` | Command line (Tab completes, Up/Down history) |

## Vim (Normal mode)

**Motions**: `h j k l` `w b e ge` `W B E gE` `0 ^ $ g_` `gg G` `{count}G`
`f t F T ; ,` `%` `{ }` `H M L` `+ - _` `n N * #` `Ctrl-d Ctrl-u Ctrl-f Ctrl-b`
`'{mark}` (line) `` `{mark} `` (exact)

**Operators**: `d c y > < gu gU g~ gc`, doubled for whole lines (`dd`, `>>`, `gUU`, `gcc`),
combined with counts (`2d3w`), registers (`"ayy`) and motions or text objects.

**Text objects**: `iw aw iW aW ip ap i( a( ib i{ a{ iB i[ a[ i< a< i" a" i' a' i\` a\``

**Actions**: `i a I A o O` · `x X s S C D Y` · `p P` · `J` · `r{c}` · `R` · `~` ·
`u Ctrl-r` · `.` · `Ctrl-a Ctrl-x` · `v V Ctrl-v` · `zz zt zb` · `Ctrl-e Ctrl-y`

**Comments**: `gcc` toggles the line (`3gcc` three lines), `gc{motion}` a range, `gc` in Visual mode the selection.
Uncomments when every non-blank line is commented, otherwise comments them at the smallest indentation.

**Marks**: `m{a-z}` sets a mark in this file (it follows edits), `m{A-Z}` a global mark.
`'x` jumps to the mark's line, `` `x `` to its exact position; both work after operators (`d'a`, `` y`a ``).
`''` / ``` `` ``` go back to the position before the latest jump; `'<` `'>` are the last Visual selection.

**Jump list**: `Ctrl-o` older position · `Ctrl-i` / Tab newer position. `G gg / ? n N * # % { } H M L`, mark jumps, `:{n}` and go to definition are recorded. Uppercase marks (`mA`, `'A`) work across files.

**Visual mode**: `o` other end · `v V Ctrl-v` switch kind · operators apply to the selection, and `.` repeats them
on an area of the same size at the cursor. **Block (`Ctrl-v`)**: `$` extends to every line end · `O` other corner ·
`d x y c s r{c} > < ~ u U gu gU J gc` · `D C` to line end · `I` / `A` insert or append on every line · yanked blocks paste as blocks.

**Macros**: `q{a-z}` … `q` to record, `@{a-z}` to play, `@@` to repeat, `@:` repeats the last `:` command.

**Registers**: `"a`–`"z` (uppercase appends), `"0` last yank, `"1`–`"9` deletes,
`"-` small delete, `"_` black hole, `"+` / `"*` system clipboard.

**Windows**: `Ctrl-w v` split right · `Ctrl-w s` split down · `Ctrl-w h/j/k/l` move
(moving left from the leftmost pane focuses the explorer) · `Ctrl-w w` next ·
`Ctrl-w q` close · `Ctrl-w o` only · `gt gT` next/previous tab

**Multi-cursor**: `Alt-n` selects the word under the cursor, then adds the next match;
Ctrl/Alt+click adds or removes a cursor (Hybrid/Mouse). Edits apply to every cursor; Esc returns to one.

**Insert mode**: `Ctrl-w` delete word · `Ctrl-u` delete to indent · `Ctrl-r{reg}` insert register ·
`Ctrl-t Ctrl-d` indent/dedent · `Ctrl-Space` trigger completion ·
`Ctrl-n Ctrl-p Tab Enter` drive the completion popup.

**Language server**: `gd` definition · `gr` references · `K` / `gh` hover (`K` again or j/k scrolls) ·
`gR` rename · `ga` code action · `]d [d` next/previous diagnostic. Signature help appears after `(` and `,`.
Right-click in the editor for the same actions.

**Folding** (indent-based): `zc` close · `zo` / `zv` open · `za` toggle · `zM` close all · `zR` open all.
Click the `▸` marker in the gutter to toggle. `j`/`k` skip closed folds.

**Git**: `]c [c` next/previous changed hunk (signs in the gutter).

## Mouse mode keys

| Key | Action |
|-----|--------|
| Ctrl-S | Save |
| Ctrl-Z / Ctrl-Y (Ctrl+Shift+Z) | Undo / redo |
| Ctrl-C / Ctrl-X / Ctrl-V | Copy / cut / paste (no selection = whole line) |
| Ctrl-A | Select all |
| Ctrl-D / Alt-N | Select word, then add the next occurrence |
| Ctrl-L | Select line |
| Ctrl-K | Delete line |
| Ctrl-F, F3 / Shift-F3 | Find, next / previous match |
| Ctrl+Shift+H | Replace (`:%s/`) |
| Ctrl-G | Go to line (`:` then a number) |
| Alt-Up / Alt-Down | Move line(s) |
| Alt+Shift+Up / Down | Duplicate line(s) |
| Tab / Shift-Tab | Indent / dedent (selection) |
| Ctrl-/ | Toggle line comments (line or selection) |
| Ctrl-Left / Ctrl-Right | Word left / right (add Shift to select) |
| Home | Toggle first non-blank / line start |
| Ctrl-O / Ctrl-W / Ctrl-N / Ctrl-Q | File finder / close tab / new file / quit |

## Explorer (when focused)

`j k` move · `l` / Enter open or expand · `h` collapse or go to parent · `a` new file
(end with `/` for a folder) · `A` new folder · `r` rename · `d` delete (to trash when
`gio`/`trash-put` exists) · `y` copy path · `R` refresh · `/` find file · `q` hide · Esc back to editor.
Right-click a row for the same actions.

## Project search (Alt-F)

Type to search as you go. Tab / Shift-Tab move between find, replace, include and exclude
(comma-separated globs) and the results. Alt-C case-sensitive · Alt-B whole word · Alt-R regex.
In the results: `j k` move · Enter open · Space preview · `h l` collapse/expand a file ·
`R` replace all (asks first) · `/` back to the find field · Esc to the editor.
Open buffers are changed in place (undoable); other files are written directly.

## Bottom panel (Alt-J)

Tabs: **Problems** (all diagnostics, Enter jumps), **Output** (LSP, git, task and SQL messages), **Terminal**,
**Results** (query results), **Debug** and **Console** (debugger).
With the panel focused, Tab / Shift-Tab (or `h l`) cycle tabs; click a tab to switch; drag the top border to resize; `×` closes.

## Terminal (Alt-T)

A focused terminal receives every key except Alt-E, Alt-. and Alt-,.
Ctrl-\ Ctrl-n returns to the editor · Shift-PgUp / Shift-PgDn scroll history ·
Alt-/ find in scrollback, then Alt-N / Alt-P for next / previous match.
Click `+` for a new terminal, `◫` to split, `×` to close; a finished terminal closes on any key.

## Git screen (Alt-G)

Press `?` inside it for this list.

| Where | Keys |
|-------|------|
| Everywhere | `1`–`5` / `[ ]` tabs · Tab next pane · `F` fetch · `p` pull · `P` push · `b` branches · `z` stash · `c` commit box · `r` refresh · Esc/`q` close |
| Changes | Space/`s` stage or unstage file · `S` stage all · `U` unstage all · `d` discard · `o` open · Enter diff · `A` amend |
| Diff | `j k` move · `n N` next/previous hunk · `s` stage / `u` unstage hunk · `v` select lines, then `s u d` act on them · `d` discard hunk |
| Commit box | type the summary · Tab description · Enter commits |
| History | Enter diff · `y` copy hash · `C` cherry-pick · `R` revert · `x` reset · `B` branch here |
| Branches | Enter switch · `n` new · `m` merge into current · `e` rebase onto · `D` delete · `R` rename |
| Stashes | Enter diff · `a` apply · `O` pop · `D` drop |
| Pull requests | Enter diff · `o` open in browser · `C` check out · `m` merge · `a` approve · `n` new PR (needs `gh auth login`) |
| Conflicts | open the file, `:conflict ours\|theirs\|both` (or click the hint), save, stage; `A` abort, `X` continue |

Everything is clickable as well: tabs, checkboxes, hunk Stage/Discard buttons, Fetch/Pull/Push and the branch menu.

## Debugging

| Key | Action |
|-----|--------|
| F5 | Start (picks a configuration from `.ez/launch.toml`, `.vscode/launch.json` or a default) / continue |
| Shift-F5 · Ctrl-Shift-F5 | Stop · restart |
| F6 | Pause |
| F9 | Toggle a breakpoint (or click the leftmost gutter column) |
| F10 · F11 · Shift-F11 | Step over · into · out |

Gutter: `●` breakpoint, `◉` conditional, `◆` logpoint, `○` not (yet) verified, `▶` current line.
**DEBUG** panel tab: `h l` or `1`–`4` switch between call stack, variables, watch and breakpoints ·
Enter selects a frame / expands a variable / jumps to a breakpoint · `e` sets a variable or edits a condition ·
`a` / `d` add / delete a watch (`d` also removes breakpoints) · `y` copies a value · `?` help.
**CONSOLE** tab: program output; type an expression and Enter to evaluate it in the selected frame (Up/Down history, Ctrl-L clears).
The environment profile (`:profile`) is added to launched programs; `preLaunchTask` runs a task first.

## Database (`:db`)

Connections live in `.ez/databases.toml` (`:dbedit` creates it), `~/.config/ez/databases.toml` or `$DATABASE_URL`.
Sidebar: Enter expands / previews a table · `p` preview · `c` count rows · `s` SQL console (`.ez/sql/<name>.sql`) ·
`u` use for SQL buffers · `d` disconnect · `r` reload · `a` edit connections · `?` help.
In a `.sql` buffer **Alt-Enter** (or Ctrl-Enter) runs the statement under the cursor or the selection; `:sql all` runs the buffer.
Statements that change every row, drop or truncate ask first; `read_only` connections refuse writes.
**RESULTS** tab: arrows / `hjkl` move · Enter row details · `y` copy cell · `Y` copy row · `n p` next / previous page · `e` export.

## HTTP client

Requests live in `.http` / `.rest` files (`###` separates them; `@var = value`, `{{var}}`, `# @name login`).
**Alt-Enter** sends the request under the cursor; the response opens in a split. `{{login.response.body.$.token}}`
reuses an earlier named response. Environments come from `http-client.env.json` (and `.private.env.json`) or `.ez/http-env.toml`.

## Docker (`:docker`)

`1`–`5` / `[ ]` tabs (containers, compose, images, volumes, networks) · `r` refresh · `P` profile · `U` / `D` compose up / down ·
containers: `s` start/stop · `R` restart · `p` pause · `K` kill · `d` remove · `l` logs · `e` shell · Enter inspect ·
compose: Enter/`u` up · `b` up with build · `S` stop · `R` restart · `p` pull · `l` logs · images: `d` remove · `x` prune.

## New project (`:newproject`)

Pick a template, fill in the form (Tab / Shift-Tab move, Space toggles or cycles a choice, ←/→ cycle choices),
Enter on the last field or Ctrl-S creates. Afterwards open the project, optionally running its setup steps in a terminal.

## Commands

| Command | Action |
|---------|--------|
| `:w [path]` `:wa` `:saveas path` | Save |
| `:q[!]` `:qa[!]` `:wq` `:x` `:xa` | Close tab / quit |
| `:e path` `:e!` `:enew` | Open / reload / new |
| `:open [query]` `:browse [path]` | File finder (fuzzy search / folder browser) |
| `:vs [path]` `:sp [path]` `:vnew` `:new` `:only` `:close` | Splits and tabs |
| `:bn` `:bp` `:ls` | Tabs and buffers |
| `:[range]s/pat/rep/[gI]` | Regex substitute (`%` = whole file, `'<,'>` = selection) |
| `:[range]sort[!]` | Sort lines |
| `:{n}` | Go to line |
| `/pat` `?pat` `:noh` | Search (smart-case regex) / clear highlight |
| `:set nu rnu ts=4 et ai cul so=5 clipboard=unnamedplus wrap` | Settings for this session |
| `:mode vim\|mouse\|hybrid` | Interaction mode |
| `:explorer` `:reveal` `:refresh` | Explorer |
| `:cd path` `:workspace [path]` `:recent` | Workspaces |
| `:newfile name` `:mkdir name` `:rename name` `:delete` | File operations |
| `:config [workspace]` | Edit settings (applied on save) |
| `:theme tokyonight\|terminal` | Colours |
| `:info` | Terminal capability report |
| `:lsp` | Language server status and install hints |
| `:definition` `:references` `:implementation` `:hover` | LSP navigation |
| `:renamesymbol` (`:rn`) `:codeaction` (`:ca`) `:format` (`:fmt`) | LSP edits |
| `:problems` `:output` `:panel` | Bottom panel |
| `:terminal [shell]` (`:term`) `:termsplit` `:shell` | Terminals (`:shell` picks a shell) |
| `:grep [pattern]` | Project search |
| `:task[!] [name]` `:taskinit` | Run a task (`!` reruns the last one) / write `.ez/tasks.toml` |
| `:fold` `:foldall` `:unfoldall` | Folding |
| `:git [status\|log\|stage\|unstage\|checkout\|merge\|rebase\|cherry-pick\|revert\|abort\|continue\|remote\|init]` | Git screen or a git action |
| `:commit[!] [msg]` `:push[!]` `:pull[!]` `:fetch` | Commit (`!` amends) · push (`!` force-with-lease) · pull (`!` rebases) · fetch |
| `:branch[!] [name]` `:stash[!] [msg]` | Switch to or create a branch (`!` deletes it; no name opens the picker) · stash (`!` includes untracked files) |
| `:blame` `:conflict ours\|theirs\|both` | Blame view / resolve the conflict under the cursor |
| `:pr [create]` | Pull requests |
| `:debug [config\|attach\|stop\|restart\|pause]` `:debuginit` | Debugging / write a starter `.ez/launch.toml` |
| `:break [condition\|hits n]` `:logpoint msg` `:breakclear` | Breakpoints |
| `:watch expr` `:eval expr` | Watch / evaluate |
| `:db [connection]` `:dbuse [connection]` `:dbedit` | Database sidebar / connection for SQL buffers / edit connections |
| `:sql [all\|explain\|cancel]` `:dbexport [file.csv\|.json\|.sql]` | Run SQL / export the result |
| `:http [send\|cancel\|list\|curl\|save\|clear]` `:httpenv [name]` | Send a request / copy as cURL / save the response · environment |
| `:httpimport curl <cmd>\|openapi <file>\|postman <file>` | Import requests |
| `:docker [tab]` `:compose up\|down\|logs\|ps` `:profile [name\|none]` | Containers / compose / environment profile |
| `:newproject [template]` (`:scaffold`) | New project from a template |
| `:session save\|restore\|forget` | Workspace session |
