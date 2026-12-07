#include <jni.h>
#include <string.h>

JNIEXPORT jint JNICALL Java_Test_addInts(JNIEnv *env, jclass cls, jint a, jint b) {
    (void)env;
    (void)cls;
    return a + b;
}

JNIEXPORT jint JNICALL Java_Test_sumIntArray(JNIEnv *env, jclass cls, jintArray arr) {
    (void)cls;
    jsize len = (*env)->GetArrayLength(env, arr);
    jint *elems = (*env)->GetIntArrayElements(env, arr, NULL);
    jint sum = 0;
    for (jsize i = 0; i < len; i++) {
        sum += elems[i];
    }
    (*env)->ReleaseIntArrayElements(env, arr, elems, JNI_ABORT);
    return sum;
}

JNIEXPORT jstring JNICALL Java_Test_echoString(JNIEnv *env, jclass cls, jstring s) {
    (void)cls;
    const char *utf = (*env)->GetStringUTFChars(env, s, NULL);
    jstring res = (*env)->NewStringUTF(env, utf);
    (*env)->ReleaseStringUTFChars(env, s, utf);
    return res;
}
