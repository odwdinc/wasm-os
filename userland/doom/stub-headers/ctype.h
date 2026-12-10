#ifndef _CTYPE_H_
#define _CTYPE_H_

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