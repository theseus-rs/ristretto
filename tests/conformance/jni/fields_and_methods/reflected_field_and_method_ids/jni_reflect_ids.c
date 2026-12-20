#include <jni.h>
#include <stddef.h>

JNIEXPORT jint JNICALL Java_Test_roundTripField(
    JNIEnv *env, jclass cls, jobject target, jobject fieldObj, jboolean isStatic, jint newVal
) {
    (void)cls;
    jfieldID fid = (*env)->FromReflectedField(env, fieldObj);
    if (fid == NULL) {
        return -1;
    }
    jclass tc = (*env)->GetObjectClass(env, target);
    jobject reflectedBack = (*env)->ToReflectedField(env, tc, fid, isStatic);
    if (reflectedBack == NULL) {
        return -2;
    }
    jfieldID fid2 = (*env)->FromReflectedField(env, reflectedBack);
    jint oldVal;
    if (isStatic) {
        oldVal = (*env)->GetStaticIntField(env, tc, fid2);
        (*env)->SetStaticIntField(env, tc, fid2, newVal);
    } else {
        oldVal = (*env)->GetIntField(env, target, fid2);
        (*env)->SetIntField(env, target, fid2, newVal);
    }
    return oldVal;
}

JNIEXPORT jint JNICALL Java_Test_roundTripMethod(
    JNIEnv *env, jclass cls, jobject target, jobject methodObj, jboolean isStatic, jint arg
) {
    (void)cls;
    jmethodID mid = (*env)->FromReflectedMethod(env, methodObj);
    if (mid == NULL) {
        return -1;
    }
    jclass tc = (*env)->GetObjectClass(env, target);
    jobject reflectedBack = (*env)->ToReflectedMethod(env, tc, mid, isStatic);
    if (reflectedBack == NULL) {
        return -2;
    }
    jmethodID mid2 = (*env)->FromReflectedMethod(env, reflectedBack);
    if (isStatic) {
        return (*env)->CallStaticIntMethod(env, tc, mid2, arg);
    }
    return (*env)->CallIntMethod(env, target, mid2, arg);
}

JNIEXPORT jobject JNICALL Java_Test_roundTripConstructor(
    JNIEnv *env, jclass cls, jclass targetCls, jobject ctorObj, jint initVal
) {
    (void)cls;
    jmethodID mid = (*env)->FromReflectedMethod(env, ctorObj);
    if (mid == NULL) {
        return NULL;
    }
    jobject reflectedBack = (*env)->ToReflectedMethod(env, targetCls, mid, JNI_FALSE);
    if (reflectedBack == NULL) {
        return NULL;
    }
    jmethodID mid2 = (*env)->FromReflectedMethod(env, reflectedBack);
    return (*env)->NewObject(env, targetCls, mid2, initVal);
}
