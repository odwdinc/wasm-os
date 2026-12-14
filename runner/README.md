# runner/

A host-side helper that turns a kernel ELF into a bootable BIOS disk image,
using the `bootloader` crate (`BiosBoot`).  It is **not** part of the OS itself
— the OS pipeline uses `tools/build-image.sh` / `tools/run-qemu.sh` instead.

```
runner <kernel-elf> [--run]
```

Creates `kernel-bios.img` next to the kernel ELF and prints its path; with
`--run` it launches `qemu-system-x86_64` on that image (**1 GiB** — the task
pool's BSS is ~319 MiB, matching `tools/run-qemu.sh` and the MCP rig; serial →
stdio, no-reboot).

This crate opts out of the parent workspace (`[workspace]` in its manifest)
so it builds with std on the host instead of the kernel's
`x86_64-unknown-none` target.  Build it with
`cargo build --target x86_64-unknown-linux-gnu` if the root
`.cargo/config.toml` leaks its `build.target` (it does — see the note in
`runner/Cargo.toml`).