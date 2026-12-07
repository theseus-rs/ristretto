#include <stdint.h>
#include <stddef.h>

#ifdef _WIN32
#define EXPORT __declspec(dllexport)
#else
#define EXPORT
#endif

typedef struct {
    int32_t x;
    int32_t y;
} Pair32;

EXPORT int32_t ffm_add_i32(int32_t a, int32_t b) {
    return a + b;
}

EXPORT int64_t ffm_sum_pair(Pair32 p) {
    return (int64_t)p.x * 100 + (int64_t)p.y;
}

EXPORT Pair32 ffm_make_pair(int32_t x, int32_t y) {
    Pair32 p;
    p.x = x + 1;
    p.y = y * 2;
    return p;
}

EXPORT int32_t ffm_apply_cb(int32_t (*cb)(int32_t, int32_t), int32_t a, int32_t b) {
    return cb(a, b) + 5;
}

EXPORT int32_t ffm_str_len(const char *s) {
    int32_t n = 0;
    while (s[n] != '\0') {
        n++;
    }
    return n;
}
