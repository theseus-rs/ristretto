#include <jni.h>
#include <string.h>

JNIEXPORT jlong JNICALL Java_Test_criticalChecksum(JNIEnv *env, jclass cls, jstring s) {
    (void)cls;
    jsize len = (*env)->GetStringLength(env, s);
    jboolean isCopy = JNI_FALSE;
    const jchar *chars = (*env)->GetStringCritical(env, s, &isCopy);
    if (chars == NULL) {
        return -1;
    }
    jlong sum = 0;
    for (jsize i = 0; i < len; i++) {
        sum = sum * 31 + (jlong)chars[i];
    }
    (*env)->ReleaseStringCritical(env, s, chars);
    return sum;
}

JNIEXPORT jboolean JNICALL Java_Test_nestedStringCriticalEqual(JNIEnv *env, jclass cls, jstring a, jstring b) {
    (void)cls;
    jsize lenA = (*env)->GetStringLength(env, a);
    jsize lenB = (*env)->GetStringLength(env, b);
    const jchar *ca = (*env)->GetStringCritical(env, a, NULL);
    const jchar *cb = (*env)->GetStringCritical(env, b, NULL);
    jboolean eq = JNI_FALSE;
    if (ca != NULL && cb != NULL && lenA == lenB) {
        eq = JNI_TRUE;
        for (jsize i = 0; i < lenA; i++) {
            if (ca[i] != cb[i]) {
                eq = JNI_FALSE;
                break;
            }
        }
    }
    if (cb != NULL) (*env)->ReleaseStringCritical(env, b, cb);
    if (ca != NULL) (*env)->ReleaseStringCritical(env, a, ca);
    return eq;
}

JNIEXPORT jcharArray JNICALL Java_Test_copyRegionChars(JNIEnv *env, jclass cls, jstring s, jint start, jint len) {
    (void)cls;
    jchar buf[32];
    if (len > 32) return NULL;
    (*env)->GetStringRegion(env, s, start, len, buf);
    if ((*env)->ExceptionCheck(env)) {
        return NULL;
    }
    jcharArray out = (*env)->NewCharArray(env, len);
    if (out != NULL && len > 0) {
        (*env)->SetCharArrayRegion(env, out, 0, len, buf);
    }
    return out;
}

JNIEXPORT jbyteArray JNICALL Java_Test_copyRegionUtf(JNIEnv *env, jclass cls, jstring s, jint start, jint len) {
    (void)cls;
    char buf[128];
    memset(buf, 0, sizeof(buf));
    (*env)->GetStringUTFRegion(env, s, start, len, buf);
    if ((*env)->ExceptionCheck(env)) {
        return NULL;
    }
    jsize utfLen = (jsize)strlen(buf);
    jbyteArray out = (*env)->NewByteArray(env, utfLen);
    if (out != NULL && utfLen > 0) {
        (*env)->SetByteArrayRegion(env, out, 0, utfLen, (const jbyte *)buf);
    }
    return out;
}

JNIEXPORT jstring JNICALL Java_Test_newStringWithEmbeddedNul(JNIEnv *env, jclass cls) {
    (void)cls;
    const jchar units[5] = { 'A', 0, 'B', 0xD83D, 0xDE00 };
    return (*env)->NewString(env, units, 5);
}

JNIEXPORT jstring JNICALL Java_Test_newStringFromModifiedUtf8(JNIEnv *env, jclass cls) {
    (void)cls;
    /* "X" + MUTF-8 NUL (0xC0 0x80) + U+4E2D (0xE4 0xB8 0xAD) + U+1F600 (6-byte surrogate pair) */
    const unsigned char mutf8[] = {
        'X',
        0xC0, 0x80,
        0xE4, 0xB8, 0xAD,
        0xED, 0xA0, 0xBD, 0xED, 0xB8, 0x80,
        0x00
    };
    return (*env)->NewStringUTF(env, (const char *)mutf8);
}
