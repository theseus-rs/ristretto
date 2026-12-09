#include <jni.h>
#include <stdio.h>

JNIEXPORT jstring JNICALL Java_Test_nativeManyArgs(
    JNIEnv *env,
    jclass cls,
    jboolean z, jbyte b, jchar c, jshort s, jint i, jlong j, jfloat f, jdouble d,
    jstring s1, jint i2, jdouble d2, jlong j2, jfloat f2, jstring s2
) {
    char buf[512];
    (void)cls;
    const char *c1 = (*env)->GetStringUTFChars(env, s1, NULL);
    const char *c2 = (*env)->GetStringUTFChars(env, s2, NULL);
    snprintf(
        buf,
        sizeof(buf),
        "%d|%d|%c|%d|%d|%lld|%.2f|%.2f|%s|%d|%.2f|%lld|%.2f|%s",
        (int)z, (int)b, (char)c, (int)s, (int)i, (long long)j, (double)f, (double)d,
        c1, (int)i2, (double)d2, (long long)j2, (double)f2, c2
    );
    (*env)->ReleaseStringUTFChars(env, s1, c1);
    (*env)->ReleaseStringUTFChars(env, s2, c2);
    return (*env)->NewStringUTF(env, buf);
}

JNIEXPORT jstring JNICALL Java_Test_callbackManyArgs(
    JNIEnv *env,
    jclass cls,
    jboolean z, jbyte b, jchar c, jshort s, jint i, jlong j, jfloat f, jdouble d,
    jstring s1, jint i2, jdouble d2, jlong j2, jfloat f2, jstring s2
) {
    jmethodID mid = (*env)->GetStaticMethodID(
        env,
        cls,
        "javaReceiver",
        "(ZBCSIJFDLjava/lang/String;IDJFLjava/lang/String;)Ljava/lang/String;"
    );
    return (jstring)(*env)->CallStaticObjectMethod(
        env, cls, mid,
        (jint)z, (jint)b, (jint)c, (jint)s, i, j, (double)f, d,
        s1, i2, d2, j2, (double)f2, s2
    );
}
