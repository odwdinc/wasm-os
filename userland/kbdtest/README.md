# kbdtest — input probe

A console app that proves the WM's routed-input path end to end: launched from
the WM desktop (console capture on), the WM focuses it, and the loop polls
`input_next()` and echoes every event kind:

- **kind 1 (key)** — printable → the character itself; Enter → `<enter>`;
  anything else mapped (arrows, modifiers) → `<other>`
- **kind 2 (move)** — `mouse <x> <y>`
- **kind 3 (button)** — `<down> <mask>` / `<up> <mask>` (bit0 L, bit1 R, bit2 M)

Events arrive as **content-local** window pixels — the WM suppresses events on
chrome or another window rather than clamping them.  Runs until the WM closes
its window (kill).  Host imports: `env.print`, `env.print_char`,
`env.print_int`, `env.input_next`, `env.yield`.