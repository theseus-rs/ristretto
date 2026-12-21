#include <stdint.h>

#ifdef _WIN32
#define EXPORT __declspec(dllexport)
#else
#define EXPORT
#endif

EXPORT int64_t ffm21_fold(int32_t n, int64_t init, int64_t (*cb)(int64_t, int32_t)) {
    int64_t acc = init;
    for (int32_t i = 1; i <= n; i++) {
        acc = cb(acc, i);
    }
    return acc;
}

EXPORT double ffm21_transform_fp(double x, double (*cb)(double, int32_t), int32_t scale) {
    return cb(x, scale) + 0.5;
}

EXPORT int32_t ffm21_double_val(int32_t x) {
    return x * 2;
}

EXPORT int32_t ffm21_visit_array(const int32_t *arr, int32_t len, int32_t (*cb)(const int32_t *, int32_t)) {
    return cb(arr, len);
}
