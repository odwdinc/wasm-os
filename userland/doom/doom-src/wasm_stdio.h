#ifndef WASM_STDIO_H
#define WASM_STDIO_H

// Define size_t (this was missing)
typedef unsigned long size_t;

// Stub out stdio.h completely
#define NULL ((void*)0)

typedef struct FILE FILE;

// Minimal integer types
typedef signed char int8_t;
typedef short int16_t;
typedef int int32_t;
typedef long long int64_t;
typedef unsigned char uint8_t;
typedef unsigned short uint16_t;
typedef unsigned int uint32_t;
typedef unsigned long long uint64_t;

// Disable unused parameter warnings
#define UNUSED(x) (void)(x)

// Stub functions
static inline int printf(const char* format, ...) { 
    UNUSED(format);
    return 0; 
}

static inline int fprintf(FILE* stream, const char* format, ...) { 
    UNUSED(stream);
    UNUSED(format);
    return 0; 
}

static inline int sprintf(char* str, const char* format, ...) { 
    UNUSED(str);
    UNUSED(format);
    return 0; 
}

static inline int snprintf(char* str, size_t size, const char* format, ...) { 
    UNUSED(str);
    UNUSED(size);
    UNUSED(format);
    return 0; 
}

static inline FILE* fopen(const char* filename, const char* mode) { 
    UNUSED(filename);
    UNUSED(mode);
    return NULL; 
}

static inline int fclose(FILE* stream) { 
    UNUSED(stream);
    return 0; 
}

static inline size_t fread(void* ptr, size_t size, size_t nmemb, FILE* stream) { 
    UNUSED(ptr);
    UNUSED(size);
    UNUSED(nmemb);
    UNUSED(stream);
    return 0; 
}

static inline size_t fwrite(const void* ptr, size_t size, size_t nmemb, FILE* stream) { 
    UNUSED(ptr);
    UNUSED(size);
    UNUSED(nmemb);
    UNUSED(stream);
    return 0; 
}

static inline int fseek(FILE* stream, long offset, int whence) { 
    UNUSED(stream);
    UNUSED(offset);
    UNUSED(whence);
    return 0; 
}

static inline long ftell(FILE* stream) { 
    UNUSED(stream);
    return 0; 
}

static inline void rewind(FILE* stream) {
    UNUSED(stream);
}

static inline int feof(FILE* stream) { 
    UNUSED(stream);
    return 1; 
}

static inline int ferror(FILE* stream) { 
    UNUSED(stream);
    return 0; 
}

static inline void perror(const char* s) {
    UNUSED(s);
}

// stdlib stubs
static inline void* malloc(size_t size) { 
    UNUSED(size);
    return NULL; 
}

static inline void free(void* ptr) {
    UNUSED(ptr);
}

static inline void* calloc(size_t nmemb, size_t size) { 
    UNUSED(nmemb);
    UNUSED(size);
    return NULL; 
}

static inline void* realloc(void* ptr, size_t size) { 
    UNUSED(ptr);
    UNUSED(size);
    return NULL; 
}

static inline void exit(int status) { 
    UNUSED(status);
    while(1); 
}

static inline int atoi(const char* nptr) { 
    UNUSED(nptr);
    return 0; 
}

// string stubs
static inline size_t strlen(const char* s) { 
    size_t len = 0;
    while (s[len]) len++;
    return len;
}

static inline char* strcpy(char* dest, const char* src) {
    char* d = dest;
    while (*src) *d++ = *src++;
    *d = 0;
    return dest;
}

static inline int strcmp(const char* a, const char* b) {
    while (*a && *a == *b) { a++; b++; }
    return *a - *b;
}

static inline char* strchr(const char* s, int c) {
    while (*s) {
        if (*s == c) return (char*)s;
        s++;
    }
    return NULL;
}

static inline char* strrchr(const char* s, int c) {
    const char* last = NULL;
    while (*s) {
        if (*s == c) last = s;
        s++;
    }
    return (char*)last;
}

static inline size_t strcspn(const char* s, const char* reject) {
    size_t len = 0;
    while (s[len]) {
        const char* r = reject;
        while (*r) {
            if (s[len] == *r) return len;
            r++;
        }
        len++;
    }
    return len;
}

static inline char* strcat(char* dest, const char* src) {
    char* d = dest;
    while (*d) d++;
    while (*src) *d++ = *src++;
    *d = 0;
    return dest;
}

// ctype stubs
static inline int isspace(int c) { 
    return c == ' ' || c == '\t' || c == '\n' || c == '\r' || c == '\f' || c == '\v'; 
}

static inline int isdigit(int c) { 
    return c >= '0' && c <= '9'; 
}

static inline int isalpha(int c) {
    return (c >= 'A' && c <= 'Z') || (c >= 'a' && c <= 'z');
}

static inline int isalnum(int c) {
    return isalpha(c) || isdigit(c);
}

static inline int toupper(int c) {
    if (c >= 'a' && c <= 'z') return c - 32;
    return c;
}

static inline int tolower(int c) {
    if (c >= 'A' && c <= 'Z') return c + 32;
    return c;
}

#endif