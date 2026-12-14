# shared/

A tiny `no_std` library shared between the kernel and host-side test crates
(`wasm-test`): a `Result<T>` alias and a minimal `Error` enum
(`InvalidInput`, `FileNotFound`, `RuntimeError`).  Part of the root workspace
(`members = ["kernel", "shared"]`).