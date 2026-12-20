#include <stdint.h>

#ifdef _WIN32
#define EXPORT __declspec(dllexport)
#else
#define EXPORT
#endif

EXPORT int32_t ffm21_add_i32(int32_t a, int32_t b) {
    return a + b;
}

EXPORT int64_t ffm21_mix_i64(int32_t a, int64_t b, int32_t c) {
    return (int64_t)a * 1000LL + b - (int64_t)c;
}

EXPORT double ffm21_fma_f64(double a, double b, double c) {
    return a * b + c;
}

EXPORT int32_t ffm21_cstr_sum(const char *s) {
    int32_t sum = 0;
    for (int i = 0; s[i] != '\0'; i++) {
        sum += (unsigned char)s[i];
    }
    return sum;
}
