#include <jni.h>
#include <stdio.h>

static jstring g_global = NULL;
static jweak g_weak = NULL;

JNIEXPORT jstring JNICALL Java_Test_testRefTypesAndSame(JNIEnv *env, jclass cls, jobject a, jobject b) {
    char buf[256];
    (void)cls;
    jobject localDup = (*env)->NewLocalRef(env, a);
    jobject globalRef = (*env)->NewGlobalRef(env, a);
    jweak weakRef = (*env)->NewWeakGlobalRef(env, a);

    jobjectRefType tNull = (*env)->GetObjectRefType(env, NULL);
    jobjectRefType tLocal = (*env)->GetObjectRefType(env, localDup);
    jobjectRefType tGlobal = (*env)->GetObjectRefType(env, globalRef);
    jobjectRefType tWeak = (*env)->GetObjectRefType(env, weakRef);

    jboolean sameLocal = (*env)->IsSameObject(env, a, localDup);
    jboolean sameGlobal = (*env)->IsSameObject(env, a, globalRef);
    jboolean sameWeak = (*env)->IsSameObject(env, a, weakRef);
    jboolean diffObj = (*env)->IsSameObject(env, a, b);
    jboolean nullEqNull = (*env)->IsSameObject(env, NULL, NULL);
    jboolean aEqNull = (*env)->IsSameObject(env, a, NULL);

    (*env)->DeleteLocalRef(env, localDup);
    (*env)->DeleteGlobalRef(env, globalRef);
    (*env)->DeleteWeakGlobalRef(env, weakRef);

    snprintf(
        buf,
        sizeof(buf),
        "types=%d,%d,%d,%d;same=%d,%d,%d,%d,%d,%d",
        (int)tNull, (int)tLocal, (int)tGlobal, (int)tWeak,
        (int)sameLocal, (int)sameGlobal, (int)sameWeak, (int)diffObj,
        (int)nullEqNull, (int)aEqNull
    );
    return (*env)->NewStringUTF(env, buf);
}

JNIEXPORT jstring JNICALL Java_Test_testLocalFramesAndCapacity(JNIEnv *env, jclass cls) {
    (void)cls;
    if ((*env)->EnsureLocalCapacity(env, 128) != JNI_OK) {
        return (*env)->NewStringUTF(env, "ENSURE_FAIL");
    }
    if ((*env)->PushLocalFrame(env, 64) != JNI_OK) {
        return (*env)->NewStringUTF(env, "PUSH1_FAIL");
    }
    for (int i = 0; i < 120; i++) {
        jstring tmp = (*env)->NewStringUTF(env, "scratch");
        (*env)->DeleteLocalRef(env, tmp);
    }
    if ((*env)->PushLocalFrame(env, 16) != JNI_OK) {
        return (*env)->NewStringUTF(env, "PUSH2_FAIL");
    }
    jstring inner = (*env)->NewStringUTF(env, "survived-pop");
    jstring promoted = (jstring)(*env)->PopLocalFrame(env, inner);
    jstring outer = (jstring)(*env)->PopLocalFrame(env, promoted);
    return outer;
}

JNIEXPORT void JNICALL Java_Test_storeGlobalAndWeak(JNIEnv *env, jclass cls, jstring s) {
    (void)cls;
    g_global = (jstring)(*env)->NewGlobalRef(env, s);
    g_weak = (*env)->NewWeakGlobalRef(env, s);
}

JNIEXPORT jstring JNICALL Java_Test_readGlobalAndWeak(JNIEnv *env, jclass cls) {
    char buf[128];
    (void)cls;
    if (g_global == NULL && g_weak == NULL) {
        return (*env)->NewStringUTF(env, "NONE");
    }
    jboolean same = (*env)->IsSameObject(env, g_global, g_weak);
    const char *utf = (*env)->GetStringUTFChars(env, g_global, NULL);
    snprintf(buf, sizeof(buf), "%s:same=%d", utf, (int)same);
    (*env)->ReleaseStringUTFChars(env, g_global, utf);
    return (*env)->NewStringUTF(env, buf);
}

JNIEXPORT void JNICALL Java_Test_clearGlobalAndWeak(JNIEnv *env, jclass cls) {
    (void)cls;
    if (g_global != NULL) {
        (*env)->DeleteGlobalRef(env, g_global);
        g_global = NULL;
    }
    if (g_weak != NULL) {
        (*env)->DeleteWeakGlobalRef(env, g_weak);
        g_weak = NULL;
    }
}
