#include <jni.h>

JNIEXPORT jint JNICALL JNI_OnLoad(JavaVM *vm, void *reserved) {
    JNIEnv *env = NULL;
    jclass exCls;
    (void)reserved;
    if ((*vm)->GetEnv(vm, (void **)&env, JNI_VERSION_1_8) == JNI_OK && env != NULL) {
        exCls = (*env)->FindClass(env, "java/lang/IllegalStateException");
        if (exCls != NULL) {
            (*env)->ThrowNew(env, exCls, "onload-boom");
        }
    }
    return JNI_VERSION_1_8;
}
