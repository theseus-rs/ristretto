#include <jni.h>
#include <stdarg.h>
#include <stddef.h>

static jobject newObjVHelper(JNIEnv *env, jclass cls, jmethodID mid, ...) {
    va_list args;
    va_start(args, mid);
    jobject obj = (*env)->NewObjectV(env, cls, mid, args);
    va_end(args);
    return obj;
}

JNIEXPORT jobject JNICALL Java_Test_createViaNewObject(JNIEnv *env, jclass cls, jclass targetCls, jint a, jlong b) {
    (void)cls;
    jmethodID mid = (*env)->GetMethodID(env, targetCls, "<init>", "(IJ)V");
    return (*env)->NewObject(env, targetCls, mid, a, b);
}

JNIEXPORT jobject JNICALL Java_Test_createViaNewObjectV(JNIEnv *env, jclass cls, jclass targetCls, jint a, jlong b) {
    (void)cls;
    jmethodID mid = (*env)->GetMethodID(env, targetCls, "<init>", "(IJ)V");
    return newObjVHelper(env, targetCls, mid, a, b);
}

JNIEXPORT jobject JNICALL Java_Test_createViaNewObjectA(JNIEnv *env, jclass cls, jclass targetCls, jint a, jlong b) {
    (void)cls;
    jmethodID mid = (*env)->GetMethodID(env, targetCls, "<init>", "(IJ)V");
    jvalue vals[2];
    vals[0].i = a;
    vals[1].j = b;
    return (*env)->NewObjectA(env, targetCls, mid, vals);
}

JNIEXPORT jobject JNICALL Java_Test_createViaAllocAndInit(JNIEnv *env, jclass cls, jclass targetCls, jint a, jlong b) {
    (void)cls;
    jobject obj = (*env)->AllocObject(env, targetCls);
    if (obj == NULL) {
        return NULL;
    }
    jmethodID mid = (*env)->GetMethodID(env, targetCls, "<init>", "(IJ)V");
    (*env)->CallNonvirtualVoidMethod(env, obj, targetCls, mid, a, b);
    return obj;
}

JNIEXPORT jint JNICALL Java_Test_callNonvirtualChain(
    JNIEnv *env, jclass cls, jobject leaf, jclass grandCls, jclass parentCls, jclass leafCls
) {
    (void)cls;
    jmethodID mGrand = (*env)->GetMethodID(env, grandCls, "tag", "()I");
    jmethodID mParent = (*env)->GetMethodID(env, parentCls, "tag", "()I");
    jmethodID mLeaf = (*env)->GetMethodID(env, leafCls, "tag", "()I");
    jint g = (*env)->CallNonvirtualIntMethod(env, leaf, grandCls, mGrand);
    jint p = (*env)->CallNonvirtualIntMethod(env, leaf, parentCls, mParent);
    jint l = (*env)->CallNonvirtualIntMethod(env, leaf, leafCls, mLeaf);
    jint v = (*env)->CallIntMethod(env, leaf, mGrand);
    return g * 1000 + p * 100 + l * 10 + v;
}
