#include <stdarg.h>
#include <stdint.h>

#ifdef _WIN32
#define EXPORT __declspec(dllexport)
#else
#define EXPORT
#endif

typedef struct {
    int64_t a;
    int64_t b;
} Pair64;

typedef struct {
    int64_t a;
    int64_t b;
    int64_t c;
    int64_t d;
} Quad64;

typedef union {
    int64_t as_i64;
    double as_f64;
} NumUnion;

EXPORT Pair64 ffm21_swap_pair(Pair64 p) {
    Pair64 out;
    out.a = p.b + 1;
    out.b = p.a - 1;
    return out;
}

EXPORT Quad64 ffm21_scale_quad(Quad64 q, int64_t factor) {
    Quad64 out;
    out.a = q.a * factor;
    out.b = q.b * factor;
    out.c = q.c * factor;
    out.d = q.d * factor;
    return out;
}

EXPORT NumUnion ffm21_add_union_f64(NumUnion u, double delta) {
    NumUnion out;
    out.as_f64 = u.as_f64 + delta;
    return out;
}

EXPORT int64_t ffm21_union_to_i64(NumUnion u) {
    return u.as_i64 ^ 0xFFLL;
}

EXPORT double ffm21_varargs_mix(int32_t fixed, ...) {
    va_list ap;
    va_start(ap, fixed);
    int32_t v1 = va_arg(ap, int32_t);
    int64_t v2 = va_arg(ap, int64_t);
    double v3 = va_arg(ap, double);
    va_end(ap);
    return (double)fixed + (double)v1 + (double)v2 + v3;
}
