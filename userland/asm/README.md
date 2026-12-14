# asm — in-OS WAT assembler

Sprint G: a WebAssembly **text-format assembler that runs inside the OS**.
`asm foo.wat` reads `foo.wat` from the FAT filesystem, assembles it, and
writes `foo.wasm` — no host toolchain needed.  It is a module, not a built-in
shell command, invoked through the auto-spawn path:

```
asm hello.wat
```

## Layout

`src/lib.rs` holds the whole assembler: the `Tokenizer` (lexes WAT text into
`Token`s), the parser, and the wasm binary encoder.  Host functions used:
`fs_read`/`fs_write`/`fs_size` (source in, `.wasm` out), `args_get` (the input
filename), and the `env.print*` family for progress output.

Module: `userland/asm/asm.wasm` (auto-spawned as `asm`).