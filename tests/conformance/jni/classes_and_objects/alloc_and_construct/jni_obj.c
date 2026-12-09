#include <jni.h>
#include <stdarg.h>

static jobject call_new_object_v(JNIEnv *env, jclass cls, jmethodID ctor, ...) {
    va_list args;
    va_start(args, ctor);
    jobject obj = (*env)->NewObjectV(env, cls, ctor, args);
    va_end(args);
    return obj;
}

JNIEXPORT jobject JNICALL Java_Test_allocRaw(JNIEnv *env, jclass cls, jclass target) {
    (void)cls;
    return (*env)->AllocObject(env, target);
}

JNIEXPORT jobject JNICALL Java_Test_createViaNewObject(
    JNIEnv *env,
    jclass cls,
    jclass target,
    jint v,
    jstring s
) {
    (void)cls;
    jmethodID ctor = (*env)->GetMethodID(env, target, "<init>", "(ILjava/lang/String;)V");
    return (*env)->NewObject(env, target, ctor, v, s);
}

JNIEXPORT jobject JNICALL Java_Test_createViaNewObjectV(
    JNIEnv *env,
    jclass cls,
    jclass target,
    jint v,
    jstring s
) {
    (void)cls;
    jmethodID ctor = (*env)->GetMethodID(env, target, "<init>", "(ILjava/lang/String;)V");
    return call_new_object_v(env, target, ctor, v, s);
}

JNIEXPORT jobject JNICALL Java_Test_createViaNewObjectA(
    JNIEnv *env,
    jclass cls,
    jclass target,
    jint v,
    jstring s
) {
    (void)cls;
    jmethodID ctor = (*env)->GetMethodID(env, target, "<init>", "(ILjava/lang/String;)V");
    jvalue args[2];
    args[0].i = v;
    args[1].l = s;
    return (*env)->NewObjectA(env, target, ctor, args);
}

JNIEXPORT jclass JNICALL Java_Test_objectClassOf(JNIEnv *env, jclass cls, jobject o) {
    (void)cls;
    return (*env)->GetObjectClass(env, o);
}

JNIEXPORT jboolean JNICALL Java_Test_isInstance(JNIEnv *env, jclass cls, jobject o, jclass target) {
    (void)cls;
    return (*env)->IsInstanceOf(env, o, target);
}
