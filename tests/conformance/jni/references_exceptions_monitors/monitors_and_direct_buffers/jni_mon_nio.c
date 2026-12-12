#include <jni.h>
#include <stdlib.h>
#include <stdint.h>

JNIEXPORT jboolean JNICALL Java_Test_runUnderNativeMonitor(
    JNIEnv *env,
    jclass cls,
    jobject lock,
    jobject runnable
) {
    (void)cls;
    if ((*env)->MonitorEnter(env, lock) != JNI_OK) {
        return JNI_FALSE;
    }
    /* Re-entrant MonitorEnter */
    if ((*env)->MonitorEnter(env, lock) != JNI_OK) {
        (*env)->MonitorExit(env, lock);
        return JNI_FALSE;
    }
    jclass runCls = (*env)->GetObjectClass(env, runnable);
    jmethodID runMid = (*env)->GetMethodID(env, runCls, "run", "()V");
    (*env)->CallVoidMethod(env, runnable, runMid);
    (*env)->MonitorExit(env, lock);
    (*env)->MonitorExit(env, lock);
    return (*env)->ExceptionCheck(env) ? JNI_FALSE : JNI_TRUE;
}

JNIEXPORT jobject JNICALL Java_Test_createNativeDirectBuffer(JNIEnv *env, jclass cls, jint size) {
    (void)cls;
    if (size < 0) {
        return NULL;
    }
    void *mem = calloc((size_t)(size > 0 ? size : 1), 1);
    if (mem == NULL) {
        return NULL;
    }
    jobject buf = (*env)->NewDirectByteBuffer(env, mem, (jlong)size);
    if (buf == NULL) {
        free(mem);
        return NULL;
    }
    return buf;
}

JNIEXPORT void JNICALL Java_Test_freeNativeDirectBuffer(JNIEnv *env, jclass cls, jobject buf) {
    (void)cls;
    void *mem = (*env)->GetDirectBufferAddress(env, buf);
    if (mem != NULL) {
        free(mem);
    }
}

JNIEXPORT jlong JNICALL Java_Test_readNativeDirectBufferSum(JNIEnv *env, jclass cls, jobject buf) {
    (void)cls;
    uint8_t *ptr = (uint8_t *)(*env)->GetDirectBufferAddress(env, buf);
    jlong cap = (*env)->GetDirectBufferCapacity(env, buf);
    if (ptr == NULL || cap < 0) {
        return -1;
    }
    jlong sum = 0;
    for (jlong i = 0; i < cap; i++) {
        sum += ptr[i];
    }
    return sum;
}

JNIEXPORT jlong JNICALL Java_Test_inspectDirectBufferCapacity(JNIEnv *env, jclass cls, jobject buf) {
    (void)cls;
    return (*env)->GetDirectBufferCapacity(env, buf);
}

JNIEXPORT jboolean JNICALL Java_Test_hasDirectBufferAddress(JNIEnv *env, jclass cls, jobject buf) {
    (void)cls;
    return (*env)->GetDirectBufferAddress(env, buf) != NULL ? JNI_TRUE : JNI_FALSE;
}

JNIEXPORT void JNICALL Java_Test_fillDirectBufferInC(JNIEnv *env, jclass cls, jobject buf, jbyte startVal) {
    (void)cls;
    jbyte *ptr = (jbyte *)(*env)->GetDirectBufferAddress(env, buf);
    jlong cap = (*env)->GetDirectBufferCapacity(env, buf);
    if (ptr != NULL && cap > 0) {
        for (jlong i = 0; i < cap; i++) {
            ptr[i] = (jbyte)(startVal + (jbyte)i);
        }
    }
}
