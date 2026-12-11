#ifndef _UNISTD_H_
#define _UNISTD_H_

// File access constants for access()
#define R_OK 4
#define W_OK 2
#define X_OK 1
#define F_OK 0

// lseek constants
#define SEEK_SET 0
#define SEEK_CUR 1
#define SEEK_END 2

// Standard file descriptors
#define STDIN_FILENO 0
#define STDOUT_FILENO 1
#define STDERR_FILENO 2

// NOTE: no prototypes for open/close/read/write/lseek here.  This header is
// force-included into every translation unit (build.rs -include unistd.h), and
// doom-src/p_spec.h declares enum members named `open` and `close` — a function
// declaration of either collides with them ("redefinition of 'open'").  The
// port instead keeps i_wasm.c's `open` non-variadic with exactly three int
// parameters so that every call site's implicitly-inferred type matches the
// definition; see the comment on `open` in i_wasm.c.

#endif