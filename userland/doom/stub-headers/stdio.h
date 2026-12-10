#ifndef _STDIO_H_
#define _STDIO_H_

#ifndef SEEK_SET
#define SEEK_SET 0
#endif

#ifndef SEEK_CUR
#define SEEK_CUR 1
#endif

#ifndef SEEK_END
#define SEEK_END 2
#endif

typedef unsigned long size_t;
typedef struct FILE {
    int _fd;
} FILE;

#define NULL ((void*)0)
#define stdin  ((FILE*)0)
#define stdout ((FILE*)1)
#define stderr ((FILE*)2)

// Stub functions
static inline int printf(const char* format, ...) { return 0; }
static inline int fprintf(FILE* stream, const char* format, ...) { 
    (void)stream;
    (void)format;
    return 0; 
}
static inline int sprintf(char* str, const char* format, ...) { 
    (void)str;
    (void)format;
    return 0; 
}
static inline int snprintf(char* str, size_t size, const char* format, ...) { 
    (void)str;
    (void)size;
    (void)format;
    return 0; 
}
static inline FILE* fopen(const char* filename, const char* mode) { 
    (void)filename;
    (void)mode;
    return NULL; 
}
static inline int fclose(FILE* stream) { 
    (void)stream;
    return 0; 
}
static inline size_t fread(void* ptr, size_t size, size_t nmemb, FILE* stream) { 
    (void)ptr;
    (void)size;
    (void)nmemb;
    (void)stream;
    return 0; 
}
static inline size_t fwrite(const void* ptr, size_t size, size_t nmemb, FILE* stream) { 
    (void)ptr;
    (void)size;
    (void)nmemb;
    (void)stream;
    return 0; 
}
static inline int fseek(FILE* stream, long offset, int whence) { 
    (void)stream;
    (void)offset;
    (void)whence;
    return 0; 
}
static inline long ftell(FILE* stream) { 
    (void)stream;
    return 0; 
}
static inline void rewind(FILE* stream) {
    (void)stream;
}
static inline int feof(FILE* stream) { 
    (void)stream;
    return 1; 
}
static inline int ferror(FILE* stream) { 
    (void)stream;
    return 0; 
}
static inline void perror(const char* s) {
    (void)s;
}

static inline int fscanf(FILE* stream, const char* format, ...) {
    (void)stream;
    (void)format;
    return 0;
}

static inline int sscanf(const char* str, const char* format, ...) {
    (void)str;
    (void)format;
    return 0;
}

#endif