#include <jni.h>
#include <stdint.h>

JNIEXPORT jlong JNICALL Java_Test_newGlobal(JNIEnv *env, jclass cls, jobject obj) {
    (void)cls;
    return (jlong)(uintptr_t)(*env)->NewGlobalRef(env, obj);
}

JNIEXPORT void JNICALL Java_Test_deleteGlobal(JNIEnv *env, jclass cls, jlong handle) {
    (void)cls;
    jobject g = (jobject)(uintptr_t)handle;
    if (g != NULL) {
        (*env)->DeleteGlobalRef(env, g);
    }
}

JNIEXPORT jlong JNICALL Java_Test_newWeak(JNIEnv *env, jclass cls, jobject obj) {
    (void)cls;
    return (jlong)(uintptr_t)(*env)->NewWeakGlobalRef(env, obj);
}

JNIEXPORT void JNICALL Java_Test_deleteWeak(JNIEnv *env, jclass cls, jlong handle) {
    (void)cls;
    jweak w = (jweak)(uintptr_t)handle;
    if (w != NULL) {
        (*env)->DeleteWeakGlobalRef(env, w);
    }
}

JNIEXPORT jint JNICALL Java_Test_refType(JNIEnv *env, jclass cls, jlong handle) {
    (void)cls;
    return (jint)(*env)->GetObjectRefType(env, (jobject)(uintptr_t)handle);
}

JNIEXPORT jint JNICALL Java_Test_localRefType(JNIEnv *env, jclass cls, jobject obj) {
    (void)cls;
    return (jint)(*env)->GetObjectRefType(env, obj);
}

JNIEXPORT jboolean JNICALL Java_Test_isSameHandle(JNIEnv *env, jclass cls, jlong h1, jlong h2) {
    (void)cls;
    return (*env)->IsSameObject(env, (jobject)(uintptr_t)h1, (jobject)(uintptr_t)h2);
}

JNIEXPORT jboolean JNICALL Java_Test_isHandleNull(JNIEnv *env, jclass cls, jlong handle) {
    (void)cls;
    return (*env)->IsSameObject(env, (jobject)(uintptr_t)handle, NULL);
}

JNIEXPORT jobject JNICALL Java_Test_upgradeToLocal(JNIEnv *env, jclass cls, jlong handle) {
    (void)cls;
    return (*env)->NewLocalRef(env, (jobject)(uintptr_t)handle);
}

JNIEXPORT jlong JNICALL Java_Test_upgradeToGlobal(JNIEnv *env, jclass cls, jlong handle) {
    (void)cls;
    return (jlong)(uintptr_t)(*env)->NewGlobalRef(env, (jobject)(uintptr_t)handle);
}

JNIEXPORT jboolean JNICALL Java_Test_nullRefBehavior(JNIEnv *env, jclass cls) {
    (void)cls;
    jobject gNull = (*env)->NewGlobalRef(env, NULL);
    jweak wNull = (*env)->NewWeakGlobalRef(env, NULL);
    jobject lNull = (*env)->NewLocalRef(env, NULL);
    jobjectRefType tNull = (*env)->GetObjectRefType(env, NULL);
    return (gNull == NULL && wNull == NULL && lNull == NULL && tNull == JNIInvalidRefType)
        ? JNI_TRUE : JNI_FALSE;
}
