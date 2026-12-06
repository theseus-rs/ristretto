#include <jni.h>

JNIEXPORT jint JNICALL Java_Test_invokeJavaCallback(JNIEnv *env, jclass cls, jobject target, jint x) {
    (void)cls;
    jclass targetCls = (*env)->GetObjectClass(env, target);
    jmethodID mid = (*env)->GetMethodID(env, targetCls, "transform", "(I)I");
    return (*env)->CallIntMethod(env, target, mid, x);
}

JNIEXPORT void JNICALL Java_Test_throwFromNative(JNIEnv *env, jclass cls) {
    (void)cls;
    jclass exCls = (*env)->FindClass(env, "java/lang/IllegalArgumentException");
    (*env)->ThrowNew(env, exCls, "native-error");
}
