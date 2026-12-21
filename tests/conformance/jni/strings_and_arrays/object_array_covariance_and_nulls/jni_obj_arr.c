#include <jni.h>

JNIEXPORT jobjectArray JNICALL Java_Test_makeArray(JNIEnv *env, jclass cls, jclass elemClass, jint len, jobject init) {
    (void)cls;
    return (*env)->NewObjectArray(env, len, elemClass, init);
}

JNIEXPORT jobjectArray JNICALL Java_Test_make2DStringArray(JNIEnv *env, jclass cls) {
    (void)cls;
    jclass strCls = (*env)->FindClass(env, "java/lang/String");
    jclass strArrCls = (*env)->FindClass(env, "[Ljava/lang/String;");
    jobjectArray outer = (*env)->NewObjectArray(env, 2, strArrCls, NULL);
    if (outer == NULL) return NULL;
    jobjectArray row0 = (*env)->NewObjectArray(env, 2, strCls, NULL);
    jobjectArray row1 = (*env)->NewObjectArray(env, 1, strCls, (*env)->NewStringUTF(env, "r1c0"));
    (*env)->SetObjectArrayElement(env, row0, 0, (*env)->NewStringUTF(env, "r0c0"));
    (*env)->SetObjectArrayElement(env, row0, 1, (*env)->NewStringUTF(env, "r0c1"));
    (*env)->SetObjectArrayElement(env, outer, 0, row0);
    (*env)->SetObjectArrayElement(env, outer, 1, row1);
    return outer;
}

JNIEXPORT void JNICALL Java_Test_setElement(JNIEnv *env, jclass cls, jobjectArray arr, jint idx, jobject val) {
    (void)cls;
    (*env)->SetObjectArrayElement(env, arr, idx, val);
}

JNIEXPORT jobject JNICALL Java_Test_getElement(JNIEnv *env, jclass cls, jobjectArray arr, jint idx) {
    (void)cls;
    return (*env)->GetObjectArrayElement(env, arr, idx);
}
