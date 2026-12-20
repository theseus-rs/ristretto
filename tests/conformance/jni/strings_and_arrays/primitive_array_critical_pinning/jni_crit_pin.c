#include <jni.h>
#include <stdint.h>

JNIEXPORT void JNICALL Java_Test_mutateAllEightCritical(
    JNIEnv *env, jclass cls,
    jbooleanArray bz, jbyteArray bb, jcharArray bc, jshortArray bs,
    jintArray bi, jlongArray bj, jfloatArray bf, jdoubleArray bd
) {
    (void)cls;
    jboolean *pz = (jboolean *)(*env)->GetPrimitiveArrayCritical(env, bz, NULL);
    if (pz != NULL) {
        pz[0] = JNI_FALSE;
        pz[1] = JNI_TRUE;
        (*env)->ReleasePrimitiveArrayCritical(env, bz, pz, 0);
    }

    jbyte *pb = (jbyte *)(*env)->GetPrimitiveArrayCritical(env, bb, NULL);
    if (pb != NULL) {
        pb[0] = (jbyte)(pb[0] + 7);
        pb[1] = (jbyte)(pb[1] - 3);
        (*env)->ReleasePrimitiveArrayCritical(env, bb, pb, 0);
    }

    jchar *pc = (jchar *)(*env)->GetPrimitiveArrayCritical(env, bc, NULL);
    if (pc != NULL) {
        pc[0] = (jchar)(pc[0] + 1);
        pc[1] = (jchar)'Z';
        (*env)->ReleasePrimitiveArrayCritical(env, bc, pc, 0);
    }

    jshort *ps = (jshort *)(*env)->GetPrimitiveArrayCritical(env, bs, NULL);
    if (ps != NULL) {
        ps[0] = (jshort)(ps[0] * 3);
        ps[1] = (jshort)-42;
        (*env)->ReleasePrimitiveArrayCritical(env, bs, ps, 0);
    }

    jint *pi = (jint *)(*env)->GetPrimitiveArrayCritical(env, bi, NULL);
    if (pi != NULL) {
        pi[0] += 1000;
        pi[1] -= 500;
        (*env)->ReleasePrimitiveArrayCritical(env, bi, pi, 0);
    }

    jlong *pj = (jlong *)(*env)->GetPrimitiveArrayCritical(env, bj, NULL);
    if (pj != NULL) {
        pj[0] ^= 0x55AA55AA55AA55AALL;
        pj[1] += 1234567890123LL;
        (*env)->ReleasePrimitiveArrayCritical(env, bj, pj, 0);
    }

    jfloat *pf = (jfloat *)(*env)->GetPrimitiveArrayCritical(env, bf, NULL);
    if (pf != NULL) {
        pf[0] = pf[0] * 2.0f;
        pf[1] = -pf[1];
        (*env)->ReleasePrimitiveArrayCritical(env, bf, pf, 0);
    }

    jdouble *pd = (jdouble *)(*env)->GetPrimitiveArrayCritical(env, bd, NULL);
    if (pd != NULL) {
        pd[0] = pd[0] + 0.25;
        pd[1] = pd[1] * 4.0;
        (*env)->ReleasePrimitiveArrayCritical(env, bd, pd, 0);
    }
}

JNIEXPORT jlong JNICALL Java_Test_nestedCriticalPins(
    JNIEnv *env, jclass cls, jbyteArray a, jintArray b, jboolean fifoRelease
) {
    (void)cls;
    jsize lenA = (*env)->GetArrayLength(env, a);
    jsize lenB = (*env)->GetArrayLength(env, b);
    jsize n = lenA < lenB ? lenA : lenB;
    jboolean isCopyA = JNI_FALSE;
    jboolean isCopyB = JNI_FALSE;
    jbyte *pa = (jbyte *)(*env)->GetPrimitiveArrayCritical(env, a, &isCopyA);
    jint *pb = (jint *)(*env)->GetPrimitiveArrayCritical(env, b, &isCopyB);
    jlong sum = 0;
    if (pa != NULL && pb != NULL) {
        for (jsize i = 0; i < n; i++) {
            sum += (jlong)pa[i] * (jlong)pb[i];
            pa[i] = (jbyte)(pa[i] ^ 0x0F);
            pb[i] = pb[i] + 10;
        }
    }
    if (fifoRelease) {
        if (pa != NULL) (*env)->ReleasePrimitiveArrayCritical(env, a, pa, 0);
        if (pb != NULL) (*env)->ReleasePrimitiveArrayCritical(env, b, pb, 0);
    } else {
        if (pb != NULL) (*env)->ReleasePrimitiveArrayCritical(env, b, pb, 0);
        if (pa != NULL) (*env)->ReleasePrimitiveArrayCritical(env, a, pa, 0);
    }
    return sum;
}

JNIEXPORT jboolean JNICALL Java_Test_criticalReleaseModes(
    JNIEnv *env, jclass cls, jintArray commitThenAbort, jintArray abortOnly
) {
    (void)cls;
    jboolean isCopy1 = JNI_FALSE;
    jint *p1 = (jint *)(*env)->GetPrimitiveArrayCritical(env, commitThenAbort, &isCopy1);
    if (p1 != NULL) {
        p1[0] = 777;
        (*env)->ReleasePrimitiveArrayCritical(env, commitThenAbort, p1, JNI_COMMIT);
        p1[1] = 888;
        (*env)->ReleasePrimitiveArrayCritical(env, commitThenAbort, p1, JNI_ABORT);
    }

    jboolean isCopy2 = JNI_FALSE;
    jint *p2 = (jint *)(*env)->GetPrimitiveArrayCritical(env, abortOnly, &isCopy2);
    if (p2 != NULL) {
        p2[0] = 999;
        (*env)->ReleasePrimitiveArrayCritical(env, abortOnly, p2, JNI_ABORT);
    }
    return isCopy2;
}

JNIEXPORT jboolean JNICALL Java_Test_emptyArrayCritical(JNIEnv *env, jclass cls, jintArray empty) {
    (void)cls;
    jboolean isCopy = JNI_FALSE;
    void *p = (*env)->GetPrimitiveArrayCritical(env, empty, &isCopy);
    if (p != NULL) {
        (*env)->ReleasePrimitiveArrayCritical(env, empty, p, 0);
        return JNI_TRUE;
    }
    return JNI_FALSE;
}
