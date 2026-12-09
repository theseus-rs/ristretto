#include <jni.h>

JNIEXPORT jboolean JNICALL Java_Test_isVirtual(JNIEnv *env, jclass cls, jobject obj) {
    (void)cls;
    return (*env)->IsVirtualThread(env, obj);
}
