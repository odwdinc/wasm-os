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

#endif