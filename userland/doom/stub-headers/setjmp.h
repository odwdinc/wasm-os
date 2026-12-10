#ifndef _SETJMP_H_
#define _SETJMP_H_

typedef int jmp_buf[16];

#define setjmp(env) 0
#define longjmp(env, val) while(1)

#endif
