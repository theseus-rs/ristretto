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
    int64_t c;
    int64_t d;
} Vec4;

typedef union {
    int64_t i;
    double d;
} ValueUnion;

EXPORT Vec4 ffm25_add_vec4(Vec4 lhs, Vec4 rhs) {
    Vec4 out;
    out.a = lhs.a + rhs.a;
    out.b = lhs.b + rhs.b;
    out.c = lhs.c + rhs.c;
    out.d = lhs.d + rhs.d;
    return out;
}

EXPORT ValueUnion ffm25_mul_union_d(ValueUnion u, double factor) {
    ValueUnion out;
    out.d = u.d * factor;
    return out;
}

EXPORT int64_t ffm25_union_bits(ValueUnion u) {
    return u.i;
}

EXPORT double ffm25_varargs_mixed(int32_t base, ...) {
    va_list ap;
    va_start(ap, base);
    int32_t a = va_arg(ap, int32_t);
    int64_t b = va_arg(ap, int64_t);
    double c = va_arg(ap, double);
    const char *s = va_arg(ap, const char *);
    va_end(ap);
    int32_t len = 0;
    while (s[len] != '\0') {
        len++;
    }
    return (double)base + (double)a + (double)b + c + (double)len;
}

EXPORT double ffm25_invoke_fp_upcall(const Vec4 *v, double (*cb)(const Vec4 *, double), double bias) {
    return cb(v, bias) * 2.0;
}
