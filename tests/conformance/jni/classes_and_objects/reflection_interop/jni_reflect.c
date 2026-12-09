#include <jni.h>

JNIEXPORT jint JNICALL Java_Test_invokeFromReflectedMethod(
    JNIEnv *env,
    jclass cls,
    jobject methodObj,
    jobject target,
    jint delta
) {
    (void)cls;
    jmethodID mid = (*env)->FromReflectedMethod(env, methodObj);
    return (*env)->CallIntMethod(env, target, mid, delta);
}

JNIEXPORT jobject JNICALL Java_Test_constructFromReflectedCtor(
    JNIEnv *env,
    jclass cls,
    jobject ctorObj,
    jclass targetCls,
    jint initVal
) {
    (void)cls;
    jmethodID mid = (*env)->FromReflectedMethod(env, ctorObj);
    return (*env)->NewObject(env, targetCls, mid, initVal);
}

JNIEXPORT jint JNICALL Java_Test_readAndBumpFromReflectedField(
    JNIEnv *env,
    jclass cls,
    jobject fieldObj,
    jobject target,
    jint add
) {
    (void)cls;
    jfieldID fid = (*env)->FromReflectedField(env, fieldObj);
    jint oldVal = (*env)->GetIntField(env, target, fid);
    (*env)->SetIntField(env, target, fid, oldVal + add);
    return oldVal;
}

JNIEXPORT jint JNICALL Java_Test_readStaticFromReflectedField(
    JNIEnv *env,
    jclass cls,
    jobject fieldObj,
    jclass targetCls
) {
    (void)cls;
    jfieldID fid = (*env)->FromReflectedField(env, fieldObj);
    return (*env)->GetStaticIntField(env, targetCls, fid);
}

JNIEXPORT jobject JNICALL Java_Test_toReflectedMethod(
    JNIEnv *env,
    jclass cls,
    jclass targetCls,
    jstring name,
    jstring sig,
    jboolean isStatic
) {
    (void)cls;
    const char *n = (*env)->GetStringUTFChars(env, name, NULL);
    const char *s = (*env)->GetStringUTFChars(env, sig, NULL);
    jmethodID mid = isStatic
        ? (*env)->GetStaticMethodID(env, targetCls, n, s)
        : (*env)->GetMethodID(env, targetCls, n, s);
    (*env)->ReleaseStringUTFChars(env, name, n);
    (*env)->ReleaseStringUTFChars(env, sig, s);
    return (*env)->ToReflectedMethod(env, targetCls, mid, isStatic);
}

JNIEXPORT jobject JNICALL Java_Test_toReflectedField(
    JNIEnv *env,
    jclass cls,
    jclass targetCls,
    jstring name,
    jstring sig,
    jboolean isStatic
) {
    (void)cls;
    const char *n = (*env)->GetStringUTFChars(env, name, NULL);
    const char *s = (*env)->GetStringUTFChars(env, sig, NULL);
    jfieldID fid = isStatic
        ? (*env)->GetStaticFieldID(env, targetCls, n, s)
        : (*env)->GetFieldID(env, targetCls, n, s);
    (*env)->ReleaseStringUTFChars(env, name, n);
    (*env)->ReleaseStringUTFChars(env, sig, s);
    return (*env)->ToReflectedField(env, targetCls, fid, isStatic);
}
