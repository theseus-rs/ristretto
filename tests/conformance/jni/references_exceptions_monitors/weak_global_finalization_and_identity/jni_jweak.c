#include <jni.h>
#include <stdint.h>

JNIEXPORT jlong JNICALL Java_Test_createJweak(JNIEnv *env, jclass cls, jobject obj) {
    (void)cls;
    jweak w = (*env)->NewWeakGlobalRef(env, obj);
    return (jlong)(uintptr_t)w;
}

JNIEXPORT jboolean JNICALL Java_Test_isJweakNull(JNIEnv *env, jclass cls, jlong handle) {
    (void)cls;
    jweak w = (jweak)(uintptr_t)handle;
    return (*env)->IsSameObject(env, w, NULL);
}

JNIEXPORT jboolean JNICALL Java_Test_canUpgradeJweak(JNIEnv *env, jclass cls, jlong handle) {
    (void)cls;
    jweak w = (jweak)(uintptr_t)handle;
    jobject local = (*env)->NewLocalRef(env, w);
    if (local == NULL) {
        return JNI_FALSE;
    }
    (*env)->DeleteLocalRef(env, local);
    return JNI_TRUE;
}

JNIEXPORT jboolean JNICALL Java_Test_jweakSameAs(JNIEnv *env, jclass cls, jlong h1, jlong h2) {
    (void)cls;
    jweak w1 = (jweak)(uintptr_t)h1;
    jweak w2 = (jweak)(uintptr_t)h2;
    return (*env)->IsSameObject(env, w1, w2);
}

JNIEXPORT void JNICALL Java_Test_deleteJweak(JNIEnv *env, jclass cls, jlong handle) {
    (void)cls;
    jweak w = (jweak)(uintptr_t)handle;
    if (w != NULL) {
        (*env)->DeleteWeakGlobalRef(env, w);
    }
}
