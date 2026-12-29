#include <jni.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

JNIEXPORT jobject JNICALL Java_Test_createFilledDirectBuffer(
    JNIEnv *env,
    jclass cls,
    jbyteArray data
) {
    (void)cls;
    if (data == NULL) {
        return NULL;
    }
    jsize len = (*env)->GetArrayLength(env, data);
    if (len < 0) {
        return NULL;
    }
    size_t alloc_size = len > 0 ? (size_t)len : 1;
    void *mem = malloc(alloc_size);
    if (mem == NULL) {
        return NULL;
    }
    if (len > 0) {
        (*env)->GetByteArrayRegion(env, data, 0, len, (jbyte *)mem);
        if ((*env)->ExceptionCheck(env)) {
            free(mem);
            return NULL;
        }
    }
    jobject buf = (*env)->NewDirectByteBuffer(env, mem, (jlong)len);
    if (buf == NULL) {
        free(mem);
        return NULL;
    }
    return buf;
}

JNIEXPORT jobject JNICALL Java_Test_createZeroDirectBuffer(
    JNIEnv *env,
    jclass cls,
    jint size
) {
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

JNIEXPORT jint JNICALL Java_Test_invokeWriteCallback(
    JNIEnv *env,
    jclass cls,
    jbyteArray data,
    jobject channel
) {
    (void)cls;
    if (data == NULL || channel == NULL) {
        return -1;
    }
    jsize len = (*env)->GetArrayLength(env, data);
    if (len <= 0) {
        return 0;
    }
    void *mem = malloc((size_t)len);
    if (mem == NULL) {
        return -1;
    }
    (*env)->GetByteArrayRegion(env, data, 0, len, (jbyte *)mem);
    if ((*env)->ExceptionCheck(env)) {
        free(mem);
        return -1;
    }
    jobject buf = (*env)->NewDirectByteBuffer(env, mem, (jlong)len);
    if (buf == NULL) {
        free(mem);
        return -1;
    }
    jclass chanCls = (*env)->FindClass(env, "java/nio/channels/WritableByteChannel");
    if (chanCls == NULL) {
        free(mem);
        return -1;
    }
    jmethodID writeMid = (*env)->GetMethodID(env, chanCls, "write", "(Ljava/nio/ByteBuffer;)I");
    if (writeMid == NULL) {
        free(mem);
        return -1;
    }
    jint written = (*env)->CallIntMethod(env, channel, writeMid, buf);
    free(mem);
    return written;
}

JNIEXPORT jbyteArray JNICALL Java_Test_readNativeBytes(
    JNIEnv *env,
    jclass cls,
    jobject buf,
    jint len
) {
    (void)cls;
    if (buf == NULL || len < 0) {
        return NULL;
    }
    jbyte *ptr = (jbyte *)(*env)->GetDirectBufferAddress(env, buf);
    jlong cap = (*env)->GetDirectBufferCapacity(env, buf);
    if (ptr == NULL || (jlong)len > cap) {
        return NULL;
    }
    jbyteArray out = (*env)->NewByteArray(env, len);
    if (out == NULL) {
        return NULL;
    }
    if (len > 0) {
        (*env)->SetByteArrayRegion(env, out, 0, len, ptr);
    }
    return out;
}

JNIEXPORT void JNICALL Java_Test_freeDirectBuffer(
    JNIEnv *env,
    jclass cls,
    jobject buf
) {
    (void)cls;
    if (buf == NULL) {
        return;
    }
    void *mem = (*env)->GetDirectBufferAddress(env, buf);
    if (mem != NULL) {
        free(mem);
    }
}
