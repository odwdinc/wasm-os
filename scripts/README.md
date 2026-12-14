# scripts/

Host-side environment helpers — not part of the OS build pipeline (that lives
in [`tools/`](../tools/)).

| Script | Purpose |
|---|---|
| `setup.sh` | Install prerequisites: rustup + nightly toolchain, the `x86_64-unknown-none` target, `rust-src`, QEMU, wabt (optional), lld.  Run once on a fresh machine. |
| `dev-env.sh` | Report the status of each prerequisite (`[ ok ]` / `[miss]` / `[warn]`) — run to see what is missing before a build. |