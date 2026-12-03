#!/usr/bin/env sh

set -eu

target="$1"
case "$target" in
    sparcv9-sun-solaris)
        compiler="sparcv9-sun-solaris2.10-gcc"
        ;;
    x86_64-pc-solaris)
        compiler="x86_64-pc-solaris2.10-gcc"
        ;;
    *)
        echo "Unsupported Solaris target: $target" >&2
        exit 1
        ;;
esac

# The cross-rs Solaris images use a Solaris 10 sysroot, while current Rust
# uses Solaris 11 XPG7 names and stacker uses pthread_getattr_np.
"$compiler" -std=c99 -Wall -Werror -fPIC -x c -c -o /tmp/ristretto-solaris-compat.o - <<'EOF'
#define __EXTENSIONS__ 1
#include <errno.h>
#include <pthread.h>
#include <sys/socket.h>
#include <ucontext.h>
#include <unistd.h>

extern int __xnet_socket(int, int, int);

long __sysconf_xpg7(int name) {
    return sysconf(name);
}

int __xnet7_socket(int domain, int type, int protocol) {
    return __xnet_socket(domain, type, protocol);
}
/* stacker initializes attr and queries only the calling thread's stack bounds. */
__attribute__((visibility("hidden")))
int pthread_getattr_np(pthread_t thread, pthread_attr_t *attr) {
    stack_t stack;
    if (!pthread_equal(thread, pthread_self())) {
        return ENOTSUP;
    }
    if (stack_getbounds(&stack) != 0) {
        return errno;
    }
    return pthread_attr_setstack(attr, stack.ss_sp, stack.ss_size);
}
EOF
