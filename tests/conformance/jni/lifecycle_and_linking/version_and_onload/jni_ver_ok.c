#include <jni.h>

static jint g_onload_version = 0;

JNIEXPORT jint JNICALL JNI_OnLoad(JavaVM *vm, void *reserved) {
    JNIEnv *env = NULL;
    (void)reserved;
    if ((*vm)->GetEnv(vm, (void **)&env, JNI_VERSION_1_8) != JNI_OK || env == NULL) {
        return JNI_ERR;
    }
    g_onload_version = (*env)->GetVersion(env);
    return g_onload_version;
}

JNIEXPORT jint JNICALL Java_Test_getVersion(JNIEnv *env, jclass cls) {
    (void)cls;
    return (*env)->GetVersion(env);
}

JNIEXPORT jint JNICALL Java_Test_getOnLoadVersion(JNIEnv *env, jclass cls) {
    (void)env;
    (void)cls;
    return g_onload_version;
}

JNIEXPORT jint JNICALL Java_Test_probeGetEnv(JNIEnv *env, jclass cls, jint requestedVersion) {
    JavaVM *vm = NULL;
    void *out = NULL;
    (void)cls;
    if ((*env)->GetJavaVM(env, &vm) != JNI_OK || vm == NULL) {
        return -999;
    }
    return (*vm)->GetEnv(vm, &out, requestedVersion);
}
