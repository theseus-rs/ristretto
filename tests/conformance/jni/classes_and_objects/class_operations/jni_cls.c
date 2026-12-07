#include <jni.h>

JNIEXPORT jclass JNICALL Java_Test_findByName(JNIEnv *env, jclass cls, jstring name) {
    (void)cls;
    const char *utf = (*env)->GetStringUTFChars(env, name, NULL);
    jclass found = (*env)->FindClass(env, utf);
    (*env)->ReleaseStringUTFChars(env, name, utf);
    return found;
}

JNIEXPORT jclass JNICALL Java_Test_superclassOf(JNIEnv *env, jclass cls, jclass target) {
    (void)cls;
    return (*env)->GetSuperclass(env, target);
}

JNIEXPORT jboolean JNICALL Java_Test_isAssignable(JNIEnv *env, jclass cls, jclass sub, jclass sup) {
    (void)cls;
    return (*env)->IsAssignableFrom(env, sub, sup);
}

JNIEXPORT jclass JNICALL Java_Test_defineFromBytes(
    JNIEnv *env,
    jclass cls,
    jstring name,
    jobject loader,
    jbyteArray bytecode
) {
    (void)cls;
    const char *utf = (*env)->GetStringUTFChars(env, name, NULL);
    jsize len = (*env)->GetArrayLength(env, bytecode);
    jbyte *buf = (*env)->GetByteArrayElements(env, bytecode, NULL);
    jclass defined = (*env)->DefineClass(env, utf, loader, buf, len);
    (*env)->ReleaseByteArrayElements(env, bytecode, buf, JNI_ABORT);
    (*env)->ReleaseStringUTFChars(env, name, utf);
    return defined;
}
