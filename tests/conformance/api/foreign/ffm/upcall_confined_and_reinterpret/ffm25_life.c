#include <stdint.h>

#ifdef _WIN32
#define EXPORT __declspec(dllexport)
#else
#define EXPORT
#endif

EXPORT int64_t ffm25_sum_i32_critical(const int32_t *arr, int32_t len) {
    int64_t sum = 0;
    for (int32_t i = 0; i < len; i++) {
        sum += arr[i];
    }
    return sum;
}

EXPORT double ffm25_sum_f64_critical(const double *arr, int32_t len) {
    double sum = 0.0;
    for (int32_t i = 0; i < len; i++) {
        sum += arr[i];
    }
    return sum;
}
