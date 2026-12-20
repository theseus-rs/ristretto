#include <jni.h>
#include <stddef.h>

JNIEXPORT jint JNICALL Java_Test_callAndPropagate(JNIEnv *env, jclass cls, jobject target) {
    (void)cls;
    jclass tc = (*env)->GetObjectClass(env, target);
    jmethodID mid = (*env)->GetMethodID(env, tc, "boom", "()I");
    if (mid == NULL) {
        return -1;
    }
    jint r = (*env)->CallIntMethod(env, target, mid);
    /* Leave pending exception untouched so it propagates directly back to Java. */
    if ((*env)->ExceptionCheck(env)) {
        return -999;
    }
    return r;
}

JNIEXPORT jstring JNICALL Java_Test_callCatchAndClear(JNIEnv *env, jclass cls, jobject target) {
    (void)cls;
    jclass tc = (*env)->GetObjectClass(env, target);
    jmethodID mid = (*env)->GetMethodID(env, tc, "boom", "()I");
    if (mid == NULL) {
        return NULL;
    }
    (void)(*env)->CallIntMethod(env, target, mid);
    jboolean hadExc = (*env)->ExceptionCheck(env);
    jthrowable exc = (*env)->ExceptionOccurred(env);
    if (!hadExc || exc == NULL) {
        return (*env)->NewStringUTF(env, "NO_EXC");
    }
    (*env)->ExceptionClear(env);
    jboolean afterClear = (*env)->ExceptionCheck(env);
    jclass excCls = (*env)->GetObjectClass(env, exc);
    jmethodID getMsg = (*env)->GetMethodID(env, excCls, "getMessage", "()Ljava/lang/String;");
    jstring msg = (jstring)(*env)->CallObjectMethod(env, exc, getMsg);
    if (afterClear || msg == NULL) {
        return (*env)->NewStringUTF(env, "BAD_CLEAR");
    }
    return msg;
}

JNIEXPORT void JNICALL Java_Test_throwNewFromNative(JNIEnv *env, jclass cls, jstring className, jstring msg) {
    (void)cls;
    const char *cname = (*env)->GetStringUTFChars(env, className, NULL);
    const char *cmsg = (*env)->GetStringUTFChars(env, msg, NULL);
    jclass excCls = (*env)->FindClass(env, cname);
    if (excCls != NULL) {
        (*env)->ThrowNew(env, excCls, cmsg);
    }
    (*env)->ReleaseStringUTFChars(env, className, cname);
    (*env)->ReleaseStringUTFChars(env, msg, cmsg);
}

JNIEXPORT jint JNICALL Java_Test_reentrantLayer(JNIEnv *env, jclass cls, jobject target, jint depth) {
    (void)cls;
    jclass tc = (*env)->GetObjectClass(env, target);
    jmethodID mid = (*env)->GetMethodID(env, tc, "javaLayer", "(I)I");
    if (mid == NULL) {
        return -1;
    }
    jint res = (*env)->CallIntMethod(env, target, mid, depth - 1);
    if ((*env)->ExceptionCheck(env)) {
        /* Propagate exception through intermediate native frame without clearing. */
        return -42;
    }
    return res + 1;
}
