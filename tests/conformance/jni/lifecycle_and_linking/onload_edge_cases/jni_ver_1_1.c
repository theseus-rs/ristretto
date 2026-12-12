#include <jni.h>

/* HotSpot (OpenJDK 8-25) accepts JNI_VERSION_1_1 returned from JNI_OnLoad. */
JNIEXPORT jint JNICALL JNI_OnLoad(JavaVM *vm, void *reserved) {
    (void)vm;
    (void)reserved;
    return JNI_VERSION_1_1;
}
