#include <jni.h>
#include <stdio.h>
#include <string.h>

JNIEXPORT jstring JNICALL Java_Test_roundTripUtf16(JNIEnv *env, jclass cls, jstring s) {
    (void)cls;
    jsize len = (*env)->GetStringLength(env, s);
    const jchar *chars = (*env)->GetStringChars(env, s, NULL);
    jstring copy = (*env)->NewString(env, chars, len);
    (*env)->ReleaseStringChars(env, s, chars);
    return copy;
}

JNIEXPORT jstring JNICALL Java_Test_roundTripMutf8(JNIEnv *env, jclass cls, jstring s) {
    (void)cls;
    const char *utf = (*env)->GetStringUTFChars(env, s, NULL);
    jstring copy = (*env)->NewStringUTF(env, utf);
    (*env)->ReleaseStringUTFChars(env, s, utf);
    return copy;
}

JNIEXPORT jstring JNICALL Java_Test_inspectLengthsAndRegions(JNIEnv *env, jclass cls, jstring s) {
    char out[128];
    jchar u16buf[32] = {0};
    char u8buf[128] = {0};
    (void)cls;
    jsize len16 = (*env)->GetStringLength(env, s);
    jsize len8 = (*env)->GetStringUTFLength(env, s);
    jsize subLen = len16 >= 2 ? 2 : len16;
    jsize subStart = len16 >= 3 ? 1 : 0;
    (*env)->GetStringRegion(env, s, subStart, subLen, u16buf);
    (*env)->GetStringUTFRegion(env, s, subStart, subLen, u8buf);
    unsigned int firstUnit = subLen > 0 ? (unsigned int)u16buf[0] : 0;
    size_t u8SubBytes = strlen(u8buf);
    snprintf(out, sizeof(out), "u16=%d,u8=%d,subFirst=%x,subU8Len=%u",
        (int)len16, (int)len8, firstUnit, (unsigned int)u8SubBytes);
    return (*env)->NewStringUTF(env, out);
}

JNIEXPORT jstring JNICALL Java_Test_readCritical(JNIEnv *env, jclass cls, jstring s) {
    jchar tmp[64];
    (void)cls;
    jsize len = (*env)->GetStringLength(env, s);
    if (len < 0 || len > 64) {
        return NULL;
    }
    const jchar *crit = (*env)->GetStringCritical(env, s, NULL);
    if (crit == NULL) {
        return NULL;
    }
    if (len > 0) {
        memcpy(tmp, crit, (size_t)len * sizeof(jchar));
    }
    (*env)->ReleaseStringCritical(env, s, crit);
    return (*env)->NewString(env, tmp, len);
}

JNIEXPORT void JNICALL Java_Test_badUtf16Region(JNIEnv *env, jclass cls, jstring s, jint start, jint len) {
    jchar buf[16];
    (void)cls;
    (*env)->GetStringRegion(env, s, start, len, buf);
}

JNIEXPORT void JNICALL Java_Test_badUtf8Region(JNIEnv *env, jclass cls, jstring s, jint start, jint len) {
    char buf[32];
    (void)cls;
    (*env)->GetStringUTFRegion(env, s, start, len, buf);
}
