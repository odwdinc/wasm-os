#ifndef _VALUES_H_
#define _VALUES_H_

// Traditional values.h defines bit and byte limits
#define BITSPERBYTE 8
#define BITS(type)   (BITSPERBYTE * (int)sizeof(type))

// Integer limits (matching typical values.h)
#define MAXINT  ((int)0x7fffffff)
#define MININT  ((int)0x80000000)
#define MAXLONG ((long)0x7fffffffL)
#define MINLONG ((long)0x80000000L)
#define MAXSHORT ((short)0x7fff)
#define MINSHORT ((short)0x8000)

// Floating point (if needed - DOOM uses fixed point mostly)
#define MAXFLOAT 1e37
#define MINFLOAT 1e-37

// Character constants
#define CHARBIT 8
#define MAXCHAR ((char)0x7f)
#define MINCHAR ((char)0x80)

// DOOM-specific
#define BITSPERBYTE 8

#endif