#include <jni.h>

JNIEXPORT jint JNICALL Java_Test_simple(JNIEnv *env, jclass cls, jint a) {
    (void)env;
    (void)cls;
    return a * 2;
}

JNIEXPORT jint JNICALL Java_Test_with_1underscore(JNIEnv *env, jclass cls, jint a) {
    (void)env;
    (void)cls;
    return a + 100;
}

JNIEXPORT jint JNICALL Java_Test_00024Inner_1Class_inner_1method(JNIEnv *env, jclass cls, jint x) {
    (void)env;
    (void)cls;
    return x * 3;
}

JNIEXPORT jint JNICALL Java_Test_overloaded__I(JNIEnv *env, jclass cls, jint a) {
    (void)env;
    (void)cls;
    return a + 1;
}

JNIEXPORT jint JNICALL Java_Test_overloaded__Ljava_lang_String_2_3I_3_3Ljava_lang_String_2(
    JNIEnv *env,
    jclass cls,
    jstring s,
    jintArray arr,
    jobjectArray matrix
) {
    (void)cls;
    jsize slen = (*env)->GetStringLength(env, s);
    jsize alen = (*env)->GetArrayLength(env, arr);
    jsize mlen = (*env)->GetArrayLength(env, matrix);
    return slen * 100 + alen * 10 + mlen;
}

JNIEXPORT jint JNICALL Java_Test_caf_000e9(JNIEnv *env, jclass cls, jint a) {
    (void)env;
    (void)cls;
    return a + 42;
}
