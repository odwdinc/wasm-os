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
// sprintf / snprintf are NOT no-op stubs.  DOOM builds real strings with them
// (demo names, savegame names, "$HOME/.doomrc", the default-WAD paths), so a
// stub that writes nothing leaves the destination holding uninitialised stack
// or zone memory — which then reaches W_AddFile as a garbage filename and trips
// ExtractFileBase's ">8 chars" I_Error.  Implemented in i_wasm.c over the same
// wasm_vsnprintf the I_Error path uses.
int sprintf(char* str, const char* format, ...);
int snprintf(char* str, size_t size, const char* format, ...);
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

// d_main.c calls setbuf(stdout, NULL).  Declared here so the call site sees the
// same void-returning prototype as i_wasm.c's definition; an implicit
// `int setbuf()` inference made clang emit a trapping signature_mismatch stub.
void setbuf(FILE *stream, char *buf);

#endif