#ifndef _SYS_STAT_H_
#define _SYS_STAT_H_

#include <sys/types.h>

struct stat {
    dev_t     st_dev;
    ino_t     st_ino;
    mode_t    st_mode;
    nlink_t   st_nlink;
    uid_t     st_uid;
    gid_t     st_gid;
    dev_t     st_rdev;
    off_t     st_size;
    time_t    st_atime;
    time_t    st_mtime;
    time_t    st_ctime;
    blksize_t st_blksize;
    blkcnt_t  st_blocks;
};

// File types
#define S_IFMT  0170000
#define S_IFREG 0100000
#define S_IFDIR 0040000

// File mode bits
#define S_IRUSR 0400
#define S_IWUSR 0200
#define S_IXUSR 0100
#define S_IRGRP 0040
#define S_IWGRP 0020
#define S_IXGRP 0010
#define S_IROTH 0004
#define S_IWOTH 0002
#define S_IXOTH 0001

// Test macros
#define S_ISREG(m) (((m) & S_IFMT) == S_IFREG)
#define S_ISDIR(m) (((m) & S_IFMT) == S_IFDIR)

// Function stubs
static inline int chmod(const char *path, mode_t mode) {
    (void)path;
    (void)mode;
    return 0;
}

static inline int mkdir(const char *path, mode_t mode) {
    (void)path;
    (void)mode;
    return 0;
}

static inline int stat(const char *path, struct stat *buf) {
    (void)path;
    if (buf) {
        buf->st_mode = S_IFREG | S_IRUSR | S_IWUSR;
        buf->st_size = 0;
        buf->st_mtime = 0;
    }
    return 0;
}

static inline int fstat(int fd, struct stat *buf) {
    (void)fd;
    if (buf) {
        buf->st_mode = S_IFREG | S_IRUSR | S_IWUSR;
        buf->st_size = 0;
        buf->st_mtime = 0;
    }
    return 0;
}

#endif