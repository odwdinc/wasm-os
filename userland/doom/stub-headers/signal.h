#ifndef _SIGNAL_H_
#define _SIGNAL_H_

#define SIG_DFL ((void*)0)
#define SIG_IGN ((void*)1)
#define SIG_ERR ((void*)-1)

typedef int sig_atomic_t;

static inline int signal(int sig, void (*func)(int)) {
    (void)sig;
    (void)func;
    return 0;
}

#endif
