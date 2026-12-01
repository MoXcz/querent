# Vim

Vim keys are on by default in the SQL editor, and the status bar shows the mode. Turn them off in Settings (`Ctrl+,`) or with "Vim mode" in the command palette. App shortcuts such as `Ctrl+Enter` work in every mode.

| Kind | Supported |
| --- | --- |
| Modes | normal, insert, visual, visual line |
| Motions | `h j k l w W b B e E 0 ^ $ gg G {count}G f F t T ; , { } n N ctrl-d ctrl-u`, Enter, Space, Backspace |
| Operators | `d c y` with motions and counts (`2d3w`); `dd cc yy` |
| Text objects | `iw aw iW aW i( a( ib i[ i{ iB i< i' i"` and ``i` `` |
| Edits | `x X D C s S Y p P J ~ r` |
| Insert | `i a I A o O` |
| Other | `u`, `ctrl-r`, `.`, `/` search with smartcase, `*` |

`Ctrl+W` deletes the word before the cursor in insert mode.

## Windows

Outside insert mode, `Ctrl+W` and a direction move between the sidebar, the editor and the results, as between vim's windows.

| Keys | Go to |
| --- | --- |
| `ctrl-w h` | the sidebar |
| `ctrl-w j` / `ctrl-w k` | the results / the editor |
| `ctrl-w l` | from the sidebar, the window you came from |
| `ctrl-w w` | the next one |

In the sidebar, `j k gg G ctrl-d ctrl-u` and the arrow keys move along the rows, Enter, Space or `o` open or close one, and Escape goes back.

## Results grid

| Kind | Keys |
| --- | --- |
| Motions | `h j k l w b 0 $ gg G {count}G ctrl-d ctrl-u`, with counts |
| Select | `v` for cells, `V` for rows |
| Copy | `y` in visual mode, `yy` for the row |
| Other | `/` goes to the row filter, and Enter there comes back |

Without vim keys, the arrow keys, Home, End, Page Up and Page Down move the cell, Ctrl+Home and Ctrl+End go to the first and last row, and Shift with any of them extends the selection (Cmd on macOS).
