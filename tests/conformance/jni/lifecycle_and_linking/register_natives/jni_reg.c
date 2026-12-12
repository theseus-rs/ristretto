#include <jni.h>

static jint JNICALL my_custom_compute(JNIEnv *env, jclass cls, jint a, jint b) {
    (void)env;
    (void)cls;
    return a * b + 10;
}

static jboolean JNICALL my_sync_and_stack(JNIEnv *env, jobject thiz, jobject self) {
    jclass cls = (*env)->GetObjectClass(env, thiz);
    jmethodID mid = (*env)->GetMethodID(env, cls, "verifyMonitorAndFrame", "()Z");
    return (*env)->CallBooleanMethod(env, self, mid);
}

JNIEXPORT void JNICALL Java_Test_bindAll(JNIEnv *env, jclass cls) {
    JNINativeMethod methods[2];
    methods[0].name = "customCompute";
    methods[0].signature = "(II)I";
    methods[0].fnPtr = (void *)&my_custom_compute;
    methods[1].name = "checkSynchronizedAndStack";
    methods[1].signature = "(LTest;)Z";
    methods[1].fnPtr = (void *)&my_sync_and_stack;
    if ((*env)->RegisterNatives(env, cls, methods, 2) != JNI_OK) {
        if (!(*env)->ExceptionCheck(env)) {
            jclass ex = (*env)->FindClass(env, "java/lang/RuntimeException");
            if (ex != NULL) {
                (*env)->ThrowNew(env, ex, "RegisterNatives failed");
            }
        }
    }
}

JNIEXPORT void JNICALL Java_Test_unbindAll(JNIEnv *env, jclass cls) {
    (*env)->UnregisterNatives(env, cls);
}
