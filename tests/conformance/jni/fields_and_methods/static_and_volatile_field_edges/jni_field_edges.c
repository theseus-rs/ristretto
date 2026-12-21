#include <jni.h>
#include <stdio.h>

JNIEXPORT jstring JNICALL Java_Test_checkSubwordAndVolatile(JNIEnv *env, jclass cls, jobject box) {
    char buf[128];
    (void)cls;
    jclass bc = (*env)->GetObjectClass(env, box);
    jfieldID fBool = (*env)->GetFieldID(env, bc, "vBool", "Z");
    jfieldID fByte = (*env)->GetFieldID(env, bc, "vByte", "B");
    jfieldID fChar = (*env)->GetFieldID(env, bc, "vChar", "C");
    jfieldID fShort = (*env)->GetFieldID(env, bc, "vShort", "S");
    jfieldID fLong = (*env)->GetFieldID(env, bc, "vLong", "J");
    jfieldID fIface = (*env)->GetStaticFieldID(env, bc, "IFACE_CONST", "I");

    (*env)->SetBooleanField(env, box, fBool, (jboolean)1);
    (*env)->SetByteField(env, box, fByte, (jbyte)-128);
    (*env)->SetCharField(env, box, fChar, (jchar)0xFFFE);
    (*env)->SetShortField(env, box, fShort, (jshort)-32768);
    (*env)->SetLongField(env, box, fLong, (jlong)0x7FFFFFFFFFFFFFFFLL);

    jboolean b = (*env)->GetBooleanField(env, box, fBool);
    jbyte by = (*env)->GetByteField(env, box, fByte);
    jchar ch = (*env)->GetCharField(env, box, fChar);
    jshort sh = (*env)->GetShortField(env, box, fShort);
    jlong lg = (*env)->GetLongField(env, box, fLong);
    jint ic = (*env)->GetStaticIntField(env, bc, fIface);

    snprintf(
        buf,
        sizeof(buf),
        "%d,%d,%u,%d,%lld,%d",
        (int)b,
        (int)by,
        (unsigned int)ch,
        (int)sh,
        (long long)lg,
        (int)ic
    );
    return (*env)->NewStringUTF(env, buf);
}

JNIEXPORT jboolean JNICALL Java_Test_missingMethodAndClear(JNIEnv *env, jclass cls, jclass targetCls) {
    (void)cls;
    jmethodID missing = (*env)->GetMethodID(env, targetCls, "doesNotExist", "()V");
    if (missing != NULL) {
        return JNI_FALSE;
    }
    jboolean hasExc = (*env)->ExceptionCheck(env);
    (*env)->ExceptionClear(env);
    jboolean cleared = !(*env)->ExceptionCheck(env);
    return (hasExc && cleared) ? JNI_TRUE : JNI_FALSE;
}
