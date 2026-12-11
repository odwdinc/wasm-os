//! WASM subsystem — binary loader, interpreter, execution engine, and cooperative task layer.
//!
//! # Module layout
//!
//! | Module | Role |
//! |--------|------|
//! | [`loader`] | Zero-copy WASM binary parser; produces [`loader::Module`] |
//! | [`interp`] | Stack-machine interpreter; fixed-size arrays plus heap-boxed call frames |
//! | [`engine`] | Instance pool, host-function registry, `spawn`/`start_task`/`resume_task`/`destroy` API |
//! | [`task`]   | Cooperative task wrapper; feeds the round-robin [`crate::scheduler`] |
//! | [`ipc`]    | Inter-task RPC mailboxes (blocking `ipc.call` ↔ poll/`respond` service loop) |
//!
//! The loader allocates nothing; the interpreter heap-boxes its call frames
//! during `Interpreter::new`.  Pool memory and the JIT code buffer in the
//! engine are static.

pub mod engine;
pub mod interp;
pub mod loader;
pub mod task;
pub mod opcode;
pub mod ipc;
pub mod console;
pub mod input;
pub mod surface;
pub mod gamepad;
