# Epic E6 — Desktop Completeness

> **Status:** Proposed (derived from a deferred-work audit, 2026-12-11).
> **Priority:** **P3 — the feature list.**
> **Consolidates deferred work from:** the WM and DE "out of scope (later epics)"
> lists, plus task-manager and launcher polish recorded as open in the work logs.
> Source index: [Deferred_Work_Index.md](Deferred_Work_Index.md).

---

## Summary

This is the WM/DE **"out of scope (later epics)"** backlog plus the desktop polish
the work logs left open — roughly twenty items, mostly *features* rather than
bugs. The WM and DE epics shipped a capable System-1-flavored desktop (icons,
windows, drag/resize/zoom, menus, modal alerts, console + GUI windows, input
routing, a task manager), and then explicitly deferred a long list of
things-real-desktops-have. This epic works through that list.

It also picks up the **launcher** and **task-manager** gaps the work logs recorded
as open — most notably the **launch-args** bug (desktop-launched apps get
`argc=0`, so `fib`/`arith` show `x(0)` from an icon click) and the deferred
`View ▸ Refresh Icons` item.

Unlike E1–E5, this epic is **feature accumulation**, so its items are more
independent of each other and can be re-ordered by taste. The priority here is
P3 because none of it is on the critical path for correctness or playability —
but it is what makes the desktop feel finished.

---

## Why P3

- These are **features**, not correctness or playability gaps.
- The items are **largely independent** — each can be picked up without the
  others, so this epic is a menu as much as a plan.
- It benefits from landing **after** E4 (window protocol) so new features are
  built on the real protocol rather than the kernel-mediated stopgap.

---

## Deferred items (the backlog)

### Window-manager features (WM/DE "out of scope")
| # | Item | Source | What's missing |
|---|------|--------|----------------|
| 6.1 | Clipboard | `WM_Agile_plan.md:597`, `DE_Agile_plan.md:570` | No clipboard between windows/apps |
| 6.2 | Drag-and-drop between windows | `WM_Agile_plan.md:597`, `DE_Agile_plan.md:570` | No content drag-and-drop |
| 6.3 | File-manager window | `WM_Agile_plan.md:597`, `DE_Agile_plan.md:570` | No file manager app/window |
| 6.4 | Minimized / iconified windows | `WM_Agile_plan.md:597`, `DE_Agile_plan.md:570` | Windows can't be minimized |
| 6.5 | Window-layout persistence | `WM_Agile_plan.md:598`, `DE_Agile_plan.md:571` | Window positions/sizes not persisted across sessions |
| 6.6 | Cursor shape changes per app | `WM_Agile_plan.md:598`, `DE_Agile_plan.md:572` | Cursor always WM-drawn; no resize arrows / I-beam (overlaps E2 item 2.6) |
| 6.7 | Animations | `WM_Agile_plan.md:598`, `DE_Agile_plan.md:572` | No UI animations |
| 6.8 | Themes | `WM_Agile_plan.md:598`, `DE_Agile_plan.md:572` | No theming |
| 6.9 | Multiple pointers | `WM_Agile_plan.md:598`, `DE_Agile_plan.md:572` | Single pointer only |
| 6.10 | Real compositor for concurrent screen writers | `WM_Agile_plan.md:602`, `DE_Agile_plan.md:573` | GUI mode is single-owner; WM + NES can't both write the screen |
| 6.11 | Fonts beyond the 8×8 FONT; variable-res / HiDPI surfaces | `WM_Agile_plan.md:600`, `DE_Agile_plan.md:574` | Only the 8×8 FONT (scale-2 is the "readability escape hatch") |
| 6.12 | Keyboard focus routing / text input inside windows; Enter/Esc on dialogs | `WM_Agile_plan.md:583`, `:596` | WM can't own Enter/Esc; dialogs are mouse-only |

### Launcher & task-manager polish (open in the work logs)
| # | Item | Source | What's missing |
|---|------|--------|----------------|
| 6.13 | **Launch args** | `DE_Agile_plan.md:358`, `de_work.md:281` | Desktop-launched apps get `argc=0` (zero-padded), so `fib`/`arith` show `x(0)` from an icon click; the WM-passed-sentinel fix was "left open" |
| 6.14 | `View ▸ Refresh Icons` | `DE_Agile_plan.md:279` | Deferred as a "Sprint-5 nicity" and never shipped; icons are discovered once at boot |
| 6.15 | Task manager: sort / filter | `de_work.md:752` | Rows are in pool-handle order; no sort or filter |
| 6.16 | Task manager: fps readout | `de_work.md:754` | No per-app frame-rate column (would need per-row `win_version` sampling) |
| 6.17 | Task manager: dynamic kill-confirm text | `de_work.md:602` | The kill alert is a fixed string; it doesn't name the task/handle |
| 6.18 | Exited-task row persistence | `de_work.md:595` | An exited task's manager row vanishes when its *window* is closed, not when the task died (no kernel "exited" state) |

### Cosmetic stretch items (skipped)
| # | Item | Source | What's missing |
|---|------|--------|----------------|
| 6.19 | 2 px drop shadows (window / menu / alert) | `WM_Agile_plan.md:344`, `:446` | Optional stretch items, skipped |
| 6.20 | 2×2 dither desktop pattern | `WM_Agile_plan.md:512` | Desktop is solid gray; dither "stays a stretch item for a later `fb_pattern`" |

### Desktop performance (open)
| # | Item | Source | What's missing |
|---|------|--------|----------------|
| 6.21 | Full repaint exceeds the frame budget | `de_work.md:722`, `AGENTS.md:114` | A full desktop repaint (~16.2 ms) does not fit the 16 ms budget, so damage-only redraw is a workaround, not a fix |
| 6.22 | `fb_rect` is a per-pixel fill | `wm_work.md:595`, `WM_Agile_plan.md:534` | The damage model repaints the whole window layer per event; follow-ups recorded: write-combining framebuffer, batched fills, damage-scoped window repaints |

---

## Proposed scope

This epic is a **menu** — the sprints below are a suggested ordering, but the
items are independent and can be re-prioritized. Grouped by theme:

### Sprint 1 — Launcher correctness (highest-value, smallest)
- **Launch args (6.13):** have the WM build an args buffer and pass a sentinel
  (e.g. `-1`) instead of `argc=0`, so `fib`/`arith` receive a sane default from an
  icon click. This is the "launcher-convention decision" the plan left open.
- **Refresh Icons (6.14):** add `View ▸ Refresh Icons` (re-run `fs_list` and
  rebuild the icon grid) so new `.wasm` files appear without a reboot.

### Sprint 2 — Window-management features
- Minimize/iconify (6.4), window-layout persistence (6.5), and a file-manager
  window (6.3) — the most "real desktop" of the deferred features.
- Clipboard (6.1) and drag-and-drop (6.2) if a shared-buffer primitive exists
  (this may want E4's protocol).

### Sprint 3 — Input & focus polish
- Keyboard focus routing / text input inside windows; Enter/Esc on dialogs
  (6.12). Note: DE Sprint 4 already routes keyboard to the *focused task*; what's
  missing is the WM owning Enter/Esc for its own dialogs and menus.
- Cursor shape changes (6.6) — coordinate with E2 item 2.6 so it's built once.

### Sprint 4 — Task-manager polish
- Sort/filter (6.15), fps readout (6.16), dynamic kill-confirm text (6.17), and
  exited-task row persistence (6.18 — may need a small kernel "exited" state or a
  WM-side history ring).

### Sprint 5 — Presentation
- Themes (6.8), animations (6.7), fonts beyond 8×8 (6.11), multiple pointers
  (6.9), and the cosmetic drop shadows / dither pattern (6.19, 6.20).
- A real compositor (6.10) only "if ever needed" — it contradicts the
  single-owner GUI-mode design, so treat it as optional.

### Sprint 6 — Desktop performance (optional)
- Damage-scoped window repaints and batched fills (6.22) to bring the damage
  frame under budget; a write-combining or cached backbuffer region for full
  repaints (6.21). Measure `win_blit` against a *live* app frame, not the
  zero-filled surface the Sprint-5 audit used (`de_work.md:609`).

---

## Success criteria

1. Desktop-launched `fib`/`arith` show a sane default, not `x(0)`.
2. `View ▸ Refresh Icons` works without a reboot.
3. At least the minimize + layout-persistence + file-manager features land.
4. The task manager sorts/filters and shows a useful kill confirmation.
5. Regression sweep green (`wm selftest`, `qemu_test_de`).

---

## Dependencies & risks

- **Depends on (soft):** E4 (window protocol) — features like clipboard and
  drag-and-drop are cleaner built on the real protocol than on the
  kernel-mediated stopgap. E2 (input) shares the cursor-shape work.
- **Risk — scope.** This is ~20 independent items; resist building all of them.
  Pick the few that make the desktop feel finished (Sprint 1–2) and treat the
  rest as a standing menu.
- **Risk — the compositor (6.10) contradicts a design decision.** GUI mode is
  single-owner by design; a compositor is "a later epic if ever needed." Don't
  build it unless a real need appears.
- **Risk — perf measurements.** The Sprint-5 `win_blit` numbers used a zero-filled
  surface; re-measure against a live app before optimizing (6.22).

---

## Out of scope (for this epic)

- The window-server protocol itself (E4).
- Input plumbing for games (E2) and audio (E3).
- Kernel correctness (E1/E5).