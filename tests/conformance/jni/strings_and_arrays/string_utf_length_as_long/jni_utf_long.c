#include <jni.h>

JNIEXPORT jlong JNICALL Java_Test_utfLenLong(JNIEnv *env, jclass cls, jstring s) {
    (void)cls;
    return (*env)->GetStringUTFLengthAsLong(env, s);
}

JNIEXPORT jint JNICALL Java_Test_utfLenInt(JNIEnv *env, jclass cls, jstring s) {
    (void)cls;
    return (*env)->GetStringUTFLength(env, s);
}
