#ifndef _FCNTL_H_
#define _FCNTL_H_

// File control options
#define O_RDONLY   0x0000
#define O_WRONLY   0x0001
#define O_RDWR     0x0002
#define O_ACCMODE  (O_RDONLY | O_WRONLY | O_RDWR)
#define O_CREAT    0x0040
#define O_TRUNC    0x0200
#define O_APPEND   0x0400
#define O_BINARY   0x8000   // Add O_BINARY for Windows compatibility

// File creation flags
#define S_IRUSR 0x0100
#define S_IWUSR 0x0080
#define S_IXUSR 0x0040

#endif