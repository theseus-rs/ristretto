#include <jni.h>

JNIEXPORT jobject JNICALL Java_Test_moduleOf(JNIEnv *env, jclass cls, jclass target) {
    (void)cls;
    return (*env)->GetModule(env, target);
}
