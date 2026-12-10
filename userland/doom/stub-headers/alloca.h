#ifndef _ALLOCA_H_
#define _ALLOCA_H_

#include <stdlib.h>

// alloca() should return void*
#define alloca(size) malloc(size)

#endif


