#include <jni.h>

JNIEXPORT jint JNICALL Java_Test_ping(JNIEnv *env, jclass cls) {
    (void)env;
    (void)cls;
    return 77;
}
