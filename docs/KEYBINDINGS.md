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
| Ctrl-P | Fuzzy file finder (Ctrl-V in the list opens in a split) |
| F2 | Cycle interaction mode |
| Alt-E | Show / focus / hide the explorer |
| Alt-W | Close tab |
| Alt-. / Alt-, | Next / previous tab |
| `:` | Command line (Tab completes, Up/Down history) |

## Vim (Normal mode)

**Motions**: `h j k l` `w b e ge` `W B E gE` `0 ^ $ g_` `gg G` `{count}G`
`f t F T ; ,` `%` `{ }` `H M L` `+ - _` `n N * #` `Ctrl-d Ctrl-u Ctrl-f Ctrl-b`

**Operators**: `d c y > < gu gU g~`, doubled for whole lines (`dd`, `>>`, `gUU`),
combined with counts (`2d3w`), registers (`"ayy`) and motions or text objects.

**Text objects**: `iw aw iW aW ip ap i( a( ib i{ a{ iB i[ a[ i< a< i" a" i' a' i\` a\``

**Actions**: `i a I A o O` · `x X s S C D Y` · `p P` · `J` · `r{c}` · `R` · `~` ·
`u Ctrl-r` · `.` · `Ctrl-a Ctrl-x` · `v V` · `zz zt zb` · `Ctrl-e Ctrl-y`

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

**Planned (LSP, Phase 2)**: `gd` definition · `gr` references · `K` hover · `gR` rename · `ga` code action.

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
| Ctrl-Left / Ctrl-Right | Word left / right (add Shift to select) |
| Home | Toggle first non-blank / line start |
| Ctrl-W / Ctrl-N / Ctrl-Q | Close tab / new file / quit |

## Explorer (when focused)

`j k` move · `l` / Enter open or expand · `h` collapse or go to parent · `a` new file
(end with `/` for a folder) · `A` new folder · `r` rename · `d` delete (to trash when
`gio`/`trash-put` exists) · `y` copy path · `R` refresh · `/` find file · `q` hide · Esc back to editor.
Right-click a row for the same actions.

## Commands

| Command | Action |
|---------|--------|
| `:w [path]` `:wa` `:saveas path` | Save |
| `:q[!]` `:qa[!]` `:wq` `:x` `:xa` | Close tab / quit |
| `:e path` `:e!` `:enew` | Open / reload / new |
| `:open [query]` | Fuzzy-find a file |
| `:vs [path]` `:sp [path]` `:vnew` `:new` `:only` `:close` | Splits and tabs |
| `:bn` `:bp` `:ls` | Tabs and buffers |
| `:[range]s/pat/rep/[gI]` | Regex substitute (`%` = whole file, `'<,'>` = selection) |
| `:[range]sort[!]` | Sort lines |
| `:{n}` | Go to line |
| `/pat` `?pat` `:noh` | Search (smart-case regex) / clear highlight |
| `:set nu rnu ts=4 et ai cul so=5 clipboard=unnamedplus` | Settings for this session |
| `:mode vim\|mouse\|hybrid` | Interaction mode |
| `:explorer` `:reveal` `:refresh` | Explorer |
| `:cd path` `:workspace [path]` `:recent` | Workspaces |
| `:newfile name` `:mkdir name` `:rename name` `:delete` | File operations |
| `:config [workspace]` | Edit settings (applied on save) |
| `:theme tokyonight\|terminal` | Colours |
| `:info` | Terminal capability report |
