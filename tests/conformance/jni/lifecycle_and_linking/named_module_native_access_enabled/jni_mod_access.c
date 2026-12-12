#include <jni.h>

JNIEXPORT jint JNICALL Java_app_Main_ping(JNIEnv *env, jclass cls) {
    (void)env;
    (void)cls;
    return 91;
}
