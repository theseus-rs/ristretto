#include <jni.h>
#include <stdio.h>

JNIEXPORT jstring JNICALL Java_Test_nativeManyArgs(
    JNIEnv *env,
    jclass cls,
    jboolean z, jbyte b, jchar c, jshort s, jint i, jlong j, jfloat f, jdouble d,
    jstring s1, jint i2, jdouble d2, jlong j2, jfloat f2, jstring s2
) {
    char buf[512];
    (void)cls;
    const char *c1 = (*env)->GetStringUTFChars(env, s1, NULL);
    const char *c2 = (*env)->GetStringUTFChars(env, s2, NULL);
    snprintf(
        buf,
        sizeof(buf),
        "%d|%d|%c|%d|%d|%lld|%.2f|%.2f|%s|%d|%.2f|%lld|%.2f|%s",
        (int)z, (int)b, (char)c, (int)s, (int)i, (long long)j, (double)f, (double)d,
        c1 ? c1 : "null", (int)i2, (double)d2, (long long)j2, (double)f2, c2 ? c2 : "null"
    );
    if (c1 != NULL) (*env)->ReleaseStringUTFChars(env, s1, c1);
    if (c2 != NULL) (*env)->ReleaseStringUTFChars(env, s2, c2);
    return (*env)->NewStringUTF(env, buf);
}

JNIEXPORT jstring JNICALL Java_Test_callbackManyArgs(
    JNIEnv *env,
    jclass cls,
    jboolean z, jbyte b, jchar c, jshort s, jint i, jlong j, jfloat f, jdouble d,
    jstring s1, jint i2, jdouble d2, jlong j2, jfloat f2, jstring s2
) {
    jmethodID mid = (*env)->GetStaticMethodID(
        env,
        cls,
        "javaReceiver",
        "(ZBCSIJFDLjava/lang/String;IDJFLjava/lang/String;)Ljava/lang/String;"
    );
    return (jstring)(*env)->CallStaticObjectMethod(
        env, cls, mid,
        (jint)z, (jint)b, (jint)c, (jint)s, i, j, (double)f, d,
        s1, i2, d2, j2, (double)f2, s2
    );
}

/* Exercises narrow & floating-point native return value sign/zero extension and FP return regs. */
JNIEXPORT jbyte JNICALL Java_Test_retNegByte(JNIEnv *env, jclass cls, jbyte v) {
    (void)env; (void)cls;
    return v;
}

JNIEXPORT jchar JNICALL Java_Test_retHighChar(JNIEnv *env, jclass cls, jchar v) {
    (void)env; (void)cls;
    return v;
}

JNIEXPORT jshort JNICALL Java_Test_retNegShort(JNIEnv *env, jclass cls, jshort v) {
    (void)env; (void)cls;
    return v;
}

JNIEXPORT jfloat JNICALL Java_Test_retFloat(JNIEnv *env, jclass cls, jfloat v) {
    (void)env; (void)cls;
    return v;
}

JNIEXPORT jdouble JNICALL Java_Test_retDouble(JNIEnv *env, jclass cls, jdouble v) {
    (void)env; (void)cls;
    return v;
}

/* Exercises float/double in Java parameter positions 1 & 2 (Win64 xmm2/xmm3). */
JNIEXPORT jstring JNICALL Java_Test_nativeFpFirst(
    JNIEnv *env, jclass cls, jfloat f1, jdouble d2, jint i3, jfloat f4
) {
    char buf[128];
    (void)cls;
    snprintf(buf, sizeof(buf), "%.2f|%.3f|%d|%.2f", (double)f1, d2, (int)i3, (double)f4);
    return (*env)->NewStringUTF(env, buf);
}

/* Exercises >8 FP stack spills AND packed narrow (Z, B, C, S, F) stack spills on Apple Silicon. */
JNIEXPORT jstring JNICALL Java_Test_nativeSpilledFpAndNarrow(
    JNIEnv *env, jclass cls,
    jint g1, jint g2, jint g3, jint g4, jint g5, jint g6,
    jboolean sz, jbyte sb, jchar sc, jshort ss, jint si, jlong sj,
    jfloat f1, jfloat f2, jfloat f3, jfloat f4, jfloat f5, jfloat f6,
    jdouble d7, jdouble d8, jfloat f9, jdouble d10, jfloat f11
) {
    char buf[256];
    (void)cls;
    jint gsum = g1 + g2 + g3 + g4 + g5 + g6;
    double fsum = (double)f1 + (double)f2 + (double)f3 + (double)f4 + (double)f5 + (double)f6
        + d7 + d8 + (double)f9 + d10 + (double)f11;
    snprintf(
        buf,
        sizeof(buf),
        "gsum=%d|z=%d|b=%d|c=%u|s=%d|i=%d|j=%lld|fsum=%.3f|f9=%.2f|d10=%.2f|f11=%.2f",
        (int)gsum, (int)sz, (int)sb, (unsigned int)sc, (int)ss, (int)si, (long long)sj,
        fsum, (double)f9, d10, (double)f11
    );
    return (*env)->NewStringUTF(env, buf);
}
