#include <jni.h>

JNIEXPORT jint JNICALL Java_IsolatedHelper_ping(JNIEnv *env, jclass cls) {
    (void)env;
    (void)cls;
    return 42;
}

JNIEXPORT jclass JNICALL Java_IsolatedHelper_findCustomClass(JNIEnv *env, jclass cls) {
    (void)cls;
    return (*env)->FindClass(env, "IsolatedCustomEx");
}

JNIEXPORT void JNICALL Java_IsolatedHelper_throwCustomException(JNIEnv *env, jclass cls) {
    (void)cls;
    jclass exCls = (*env)->FindClass(env, "IsolatedCustomEx");
    if (exCls != NULL) {
        (*env)->ThrowNew(env, exCls, "from-custom-loader");
    }
}

JNIEXPORT jclass JNICALL Java_IsolatedHelper_findByName(JNIEnv *env, jclass cls, jstring name) {
    (void)cls;
    const char *utf = (*env)->GetStringUTFChars(env, name, NULL);
    if (utf == NULL) {
        return NULL;
    }
    jclass found = (*env)->FindClass(env, utf);
    (*env)->ReleaseStringUTFChars(env, name, utf);
    return found;
}

JNIEXPORT jclass JNICALL Java_IsolatedHelper_defineDuplicate(
    JNIEnv *env,
    jclass cls,
    jstring name,
    jobject loader,
    jbyteArray bytes
) {
    (void)cls;
    const char *utf = (*env)->GetStringUTFChars(env, name, NULL);
    if (utf == NULL) {
        return NULL;
    }
    jsize len = (*env)->GetArrayLength(env, bytes);
    jbyte *buf = (*env)->GetByteArrayElements(env, bytes, NULL);
    jclass defined = NULL;
    if (buf != NULL) {
        defined = (*env)->DefineClass(env, utf, loader, buf, len);
        (*env)->ReleaseByteArrayElements(env, bytes, buf, JNI_ABORT);
    }
    (*env)->ReleaseStringUTFChars(env, name, utf);
    return defined;
}
