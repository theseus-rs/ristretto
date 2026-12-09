#include <jni.h>
#include <string.h>

static char g_onload_thread_name[128] = {0};

JNIEXPORT jint JNICALL JNI_OnLoad(JavaVM *vm, void *reserved) {
    (void)reserved;
    JNIEnv *env = NULL;
    if ((*vm)->GetEnv(vm, (void **)&env, JNI_VERSION_1_8) != JNI_OK || env == NULL) {
        strcpy(g_onload_thread_name, "GETENV_FAILED");
        return JNI_VERSION_1_8;
    }
    jclass threadCls = (*env)->FindClass(env, "java/lang/Thread");
    if (threadCls == NULL) {
        strcpy(g_onload_thread_name, "NO_THREAD_CLS");
        return JNI_VERSION_1_8;
    }
    jmethodID curMid = (*env)->GetStaticMethodID(env, threadCls, "currentThread", "()Ljava/lang/Thread;");
    jmethodID nameMid = (*env)->GetMethodID(env, threadCls, "getName", "()Ljava/lang/String;");
    if (curMid == NULL || nameMid == NULL) {
        strcpy(g_onload_thread_name, "NO_MID");
        return JNI_VERSION_1_8;
    }
    jobject cur = (*env)->CallStaticObjectMethod(env, threadCls, curMid);
    if (cur == NULL) {
        strcpy(g_onload_thread_name, "NULL_THREAD");
        return JNI_VERSION_1_8;
    }
    jstring nameStr = (jstring)(*env)->CallObjectMethod(env, cur, nameMid);
    if (nameStr != NULL) {
        const char *utf = (*env)->GetStringUTFChars(env, nameStr, NULL);
        if (utf != NULL) {
            strncpy(g_onload_thread_name, utf, sizeof(g_onload_thread_name) - 1);
            g_onload_thread_name[sizeof(g_onload_thread_name) - 1] = '\0';
            (*env)->ReleaseStringUTFChars(env, nameStr, utf);
        }
    }
    return JNI_VERSION_1_8;
}

JNIEXPORT jstring JNICALL Java_Test_getOnLoadThreadName(JNIEnv *env, jclass cls) {
    (void)cls;
    return (*env)->NewStringUTF(env, g_onload_thread_name);
}
