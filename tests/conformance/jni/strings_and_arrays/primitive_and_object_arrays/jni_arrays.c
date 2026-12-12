#include <jni.h>

JNIEXPORT jobjectArray JNICALL Java_Test_buildStringArray(JNIEnv *env, jclass cls, jint len, jstring initVal) {
    (void)cls;
    jclass strCls = (*env)->FindClass(env, "java/lang/String");
    jobjectArray arr = (*env)->NewObjectArray(env, len, strCls, initVal);
    if (arr == NULL || len < 4) return arr;
    jstring elem1 = (*env)->NewStringUTF(env, "one");
    jstring elem3 = (jstring)(*env)->GetObjectArrayElement(env, arr, 0);
    (*env)->SetObjectArrayElement(env, arr, 1, elem1);
    (*env)->SetObjectArrayElement(env, arr, 2, NULL);
    (*env)->SetObjectArrayElement(env, arr, 3, elem3);
    return arr;
}

JNIEXPORT void JNICALL Java_Test_tryBadArrayStore(JNIEnv *env, jclass cls, jobjectArray arr, jobject badElem) {
    (void)cls;
    (*env)->SetObjectArrayElement(env, arr, 0, badElem);
}

JNIEXPORT void JNICALL Java_Test_tryBadArrayIndex(JNIEnv *env, jclass cls, jobjectArray arr, jint idx) {
    (void)cls;
    (void)(*env)->GetObjectArrayElement(env, arr, idx);
}

JNIEXPORT jbooleanArray JNICALL Java_Test_testBooleanArray(JNIEnv *env, jclass cls, jbooleanArray in) {
    jboolean reg[3];
    (void)cls;
    jsize len = (*env)->GetArrayLength(env, in);
    if (len < 1 || len > 3) return NULL;
    (*env)->GetBooleanArrayRegion(env, in, 0, len, reg);
    for (jsize i = 0; i < len; i++) reg[i] = reg[i] ? JNI_FALSE : JNI_TRUE;
    jbooleanArray out = (*env)->NewBooleanArray(env, len);
    if (out != NULL) (*env)->SetBooleanArrayRegion(env, out, 0, len, reg);
    jboolean *el = (*env)->GetBooleanArrayElements(env, in, NULL);
    if (el != NULL) {
        el[0] = JNI_FALSE;
        (*env)->ReleaseBooleanArrayElements(env, in, el, 0);
    }
    return out;
}

JNIEXPORT jbyteArray JNICALL Java_Test_testByteArray(JNIEnv *env, jclass cls, jbyteArray in) {
    jbyte reg[3];
    (void)cls;
    jsize len = (*env)->GetArrayLength(env, in);
    if (len < 2 || len > 3) return NULL;
    (*env)->GetByteArrayRegion(env, in, 0, len, reg);
    for (jsize i = 0; i < len; i++) reg[i] = (jbyte)(reg[i] + 5);
    jbyteArray out = (*env)->NewByteArray(env, len);
    if (out != NULL) (*env)->SetByteArrayRegion(env, out, 0, len, reg);
    jbyte *el = (*env)->GetByteArrayElements(env, in, NULL);
    if (el != NULL) {
        el[1] = 77;
        (*env)->ReleaseByteArrayElements(env, in, el, 0);
    }
    return out;
}

JNIEXPORT jcharArray JNICALL Java_Test_testCharArray(JNIEnv *env, jclass cls, jcharArray in) {
    jchar reg[3];
    (void)cls;
    jsize len = (*env)->GetArrayLength(env, in);
    if (len < 3 || len > 3) return NULL;
    (*env)->GetCharArrayRegion(env, in, 0, len, reg);
    for (jsize i = 0; i < len; i++) reg[i] = (jchar)(reg[i] + 1);
    jcharArray out = (*env)->NewCharArray(env, len);
    if (out != NULL) (*env)->SetCharArrayRegion(env, out, 0, len, reg);
    jchar *el = (*env)->GetCharArrayElements(env, in, NULL);
    if (el != NULL) {
        el[2] = 'Z';
        (*env)->ReleaseCharArrayElements(env, in, el, 0);
    }
    return out;
}

JNIEXPORT jshortArray JNICALL Java_Test_testShortArray(JNIEnv *env, jclass cls, jshortArray in) {
    jshort reg[3];
    (void)cls;
    jsize len = (*env)->GetArrayLength(env, in);
    if (len < 1 || len > 3) return NULL;
    (*env)->GetShortArrayRegion(env, in, 0, len, reg);
    for (jsize i = 0; i < len; i++) reg[i] = (jshort)(reg[i] * 2);
    jshortArray out = (*env)->NewShortArray(env, len);
    if (out != NULL) (*env)->SetShortArrayRegion(env, out, 0, len, reg);
    jshort *el = (*env)->GetShortArrayElements(env, in, NULL);
    if (el != NULL) {
        el[0] = -999;
        (*env)->ReleaseShortArrayElements(env, in, el, 0);
    }
    return out;
}

JNIEXPORT jintArray JNICALL Java_Test_testIntArray(JNIEnv *env, jclass cls, jintArray in) {
    jint reg[3];
    (void)cls;
    jsize len = (*env)->GetArrayLength(env, in);
    if (len < 2 || len > 3) return NULL;
    (*env)->GetIntArrayRegion(env, in, 0, len, reg);
    for (jsize i = 0; i < len; i++) reg[i] += 100;
    jintArray out = (*env)->NewIntArray(env, len);
    if (out != NULL) (*env)->SetIntArrayRegion(env, out, 0, len, reg);
    jint *el = (*env)->GetIntArrayElements(env, in, NULL);
    if (el != NULL) {
        el[1] = 222;
        (*env)->ReleaseIntArrayElements(env, in, el, 0);
    }
    return out;
}

JNIEXPORT jlongArray JNICALL Java_Test_testLongArray(JNIEnv *env, jclass cls, jlongArray in) {
    jlong reg[3];
    (void)cls;
    jsize len = (*env)->GetArrayLength(env, in);
    if (len < 3 || len > 3) return NULL;
    (*env)->GetLongArrayRegion(env, in, 0, len, reg);
    for (jsize i = 0; i < len; i++) reg[i] += 500;
    jlongArray out = (*env)->NewLongArray(env, len);
    if (out != NULL) (*env)->SetLongArrayRegion(env, out, 0, len, reg);
    jlong *el = (*env)->GetLongArrayElements(env, in, NULL);
    if (el != NULL) {
        el[2] = 999999999999LL;
        (*env)->ReleaseLongArrayElements(env, in, el, 0);
    }
    return out;
}

JNIEXPORT jfloatArray JNICALL Java_Test_testFloatArray(JNIEnv *env, jclass cls, jfloatArray in) {
    jfloat reg[3];
    (void)cls;
    jsize len = (*env)->GetArrayLength(env, in);
    if (len < 1 || len > 3) return NULL;
    (*env)->GetFloatArrayRegion(env, in, 0, len, reg);
    for (jsize i = 0; i < len; i++) reg[i] *= 2.0f;
    jfloatArray out = (*env)->NewFloatArray(env, len);
    if (out != NULL) (*env)->SetFloatArrayRegion(env, out, 0, len, reg);
    jfloat *el = (*env)->GetFloatArrayElements(env, in, NULL);
    if (el != NULL) {
        el[0] = 9.25f;
        (*env)->ReleaseFloatArrayElements(env, in, el, 0);
    }
    return out;
}

JNIEXPORT jdoubleArray JNICALL Java_Test_testDoubleArray(JNIEnv *env, jclass cls, jdoubleArray in) {
    jdouble reg[3];
    (void)cls;
    jsize len = (*env)->GetArrayLength(env, in);
    if (len < 3 || len > 3) return NULL;
    (*env)->GetDoubleArrayRegion(env, in, 0, len, reg);
    for (jsize i = 0; i < len; i++) reg[i] += 1.0;
    jdoubleArray out = (*env)->NewDoubleArray(env, len);
    if (out != NULL) (*env)->SetDoubleArrayRegion(env, out, 0, len, reg);
    jdouble *el = (*env)->GetDoubleArrayElements(env, in, NULL);
    if (el != NULL) {
        el[2] = -8.5;
        (*env)->ReleaseDoubleArrayElements(env, in, el, 0);
    }
    return out;
}

JNIEXPORT jboolean JNICALL Java_Test_testReleaseModes(
    JNIEnv *env,
    jclass cls,
    jintArray commitArr,
    jintArray abortArr,
    jintArray commitThenAbortArr
) {
    (void)cls;
    if (commitArr == NULL || abortArr == NULL || commitThenAbortArr == NULL
        || (*env)->GetArrayLength(env, commitArr) < 3
        || (*env)->GetArrayLength(env, abortArr) < 3
        || (*env)->GetArrayLength(env, commitThenAbortArr) < 3) {
        return JNI_FALSE;
    }
    jint *p0 = (*env)->GetIntArrayElements(env, commitArr, NULL);
    if (p0 != NULL) {
        p0[0] = 11;
        p0[2] = 33;
        (*env)->ReleaseIntArrayElements(env, commitArr, p0, 0);
    }

    jboolean isCopy = JNI_FALSE;
    jint *p1 = (*env)->GetIntArrayElements(env, abortArr, &isCopy);
    if (p1 != NULL) {
        p1[0] = 999;
        (*env)->ReleaseIntArrayElements(env, abortArr, p1, JNI_ABORT);
    }

    jint *p2 = (*env)->GetIntArrayElements(env, commitThenAbortArr, NULL);
    if (p2 != NULL) {
        p2[1] = 222;
        (*env)->ReleaseIntArrayElements(env, commitThenAbortArr, p2, JNI_COMMIT);
        (*env)->ReleaseIntArrayElements(env, commitThenAbortArr, p2, JNI_ABORT);
    }
    return isCopy;
}

JNIEXPORT void JNICALL Java_Test_testPrimitiveCritical(JNIEnv *env, jclass cls, jintArray arr) {
    (void)cls;
    jsize len = (*env)->GetArrayLength(env, arr);
    jint *p = (jint *)(*env)->GetPrimitiveArrayCritical(env, arr, NULL);
    if (p != NULL) {
        for (jsize i = 0; i < len; i++) {
            p[i] *= 10;
        }
        (*env)->ReleasePrimitiveArrayCritical(env, arr, p, 0);
    }
}

JNIEXPORT void JNICALL Java_Test_testBadRegionBounds(JNIEnv *env, jclass cls, jintArray arr, jint start, jint len) {
    jint buf[8];
    (void)cls;
    (*env)->GetIntArrayRegion(env, arr, start, len, buf);
}
