#ifndef _STDLIB_H_
#define _STDLIB_H_

typedef unsigned long size_t;
typedef long ssize_t;

#define NULL ((void*)0)

// Memory allocation - these will be overridden by DOOM's zone allocator
void* malloc(size_t size);
void free(void* ptr);
void* calloc(size_t nmemb, size_t size);
void* realloc(void* ptr, size_t size);

// Program termination
void exit(int status);

// String conversion
int atoi(const char* nptr);
long atol(const char* nptr);

// Random numbers
int rand(void);
void srand(unsigned int seed);

// Environment
char* getenv(const char* name);

// System
int system(const char* command);

// Absolute value
int abs(int j);
long labs(long j);

#endif