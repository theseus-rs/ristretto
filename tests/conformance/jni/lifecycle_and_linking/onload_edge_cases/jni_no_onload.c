#include <jni.h>

/* No JNI_OnLoad exported: per JNI spec, defaults to JNI_VERSION_1_1. */
JNIEXPORT jint JNICALL Java_Test_noOnLoadPing(JNIEnv *env, jclass cls) {
    (void)env;
    (void)cls;
    return 1234;
}
