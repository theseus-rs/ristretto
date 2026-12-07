#include <jni.h>
#include <stdio.h>

JNIEXPORT void JNICALL Java_Test_throwNewError(JNIEnv *env, jclass cls, jstring msg) {
    (void)cls;
    const char *utf = (*env)->GetStringUTFChars(env, msg, NULL);
    jclass exCls = (*env)->FindClass(env, "java/lang/IllegalArgumentException");
    (*env)->ThrowNew(env, exCls, utf);
    (*env)->ReleaseStringUTFChars(env, msg, utf);
}

JNIEXPORT void JNICALL Java_Test_throwExisting(JNIEnv *env, jclass cls, jthrowable t) {
    (void)cls;
    (*env)->Throw(env, t);
}

JNIEXPORT jstring JNICALL Java_Test_catchJavaExceptionInNative(JNIEnv *env, jclass cls) {
    char buf[128];
    jmethodID mid = (*env)->GetStaticMethodID(env, cls, "javaThrows", "(Ljava/lang/String;)V");
    jstring arg = (*env)->NewStringUTF(env, "caught-by-c");
    (*env)->CallStaticVoidMethod(env, cls, mid, arg);
    jboolean checkBefore = (*env)->ExceptionCheck(env);
    jthrowable ex = (*env)->ExceptionOccurred(env);
    (*env)->ExceptionClear(env);
    jboolean checkAfter = (*env)->ExceptionCheck(env);

    jclass exCls = (*env)->GetObjectClass(env, ex);
    jmethodID getMsg = (*env)->GetMethodID(env, exCls, "getMessage", "()Ljava/lang/String;");
    jstring msg = (jstring)(*env)->CallObjectMethod(env, ex, getMsg);
    const char *utf = (*env)->GetStringUTFChars(env, msg, NULL);
    snprintf(buf, sizeof(buf), "before=%d,after=%d,msg=%s", (int)checkBefore, (int)checkAfter, utf);
    (*env)->ReleaseStringUTFChars(env, msg, utf);
    return (*env)->NewStringUTF(env, buf);
}

JNIEXPORT jint JNICALL Java_Test_reentrantNative(JNIEnv *env, jclass cls, jint depth) {
    jmethodID mid = (*env)->GetStaticMethodID(env, cls, "reentrantJava", "(I)I");
    jint res = (*env)->CallStaticIntMethod(env, cls, mid, depth);
    if ((*env)->ExceptionCheck(env)) {
        return -1;
    }
    return res + 10;
}
