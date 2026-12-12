#include <jni.h>
#include <stdarg.h>
#include <stdio.h>

static jobject call_obj_v(JNIEnv *e, jobject o, jmethodID m, ...) {
    va_list ap; va_start(ap, m); jobject r = (*e)->CallObjectMethodV(e, o, m, ap); va_end(ap); return r;
}
static jboolean call_z_v(JNIEnv *e, jobject o, jmethodID m, ...) {
    va_list ap; va_start(ap, m); jboolean r = (*e)->CallBooleanMethodV(e, o, m, ap); va_end(ap); return r;
}
static jbyte call_b_v(JNIEnv *e, jobject o, jmethodID m, ...) {
    va_list ap; va_start(ap, m); jbyte r = (*e)->CallByteMethodV(e, o, m, ap); va_end(ap); return r;
}
static jchar call_c_v(JNIEnv *e, jobject o, jmethodID m, ...) {
    va_list ap; va_start(ap, m); jchar r = (*e)->CallCharMethodV(e, o, m, ap); va_end(ap); return r;
}
static jshort call_s_v(JNIEnv *e, jobject o, jmethodID m, ...) {
    va_list ap; va_start(ap, m); jshort r = (*e)->CallShortMethodV(e, o, m, ap); va_end(ap); return r;
}
static jint call_i_v(JNIEnv *e, jobject o, jmethodID m, ...) {
    va_list ap; va_start(ap, m); jint r = (*e)->CallIntMethodV(e, o, m, ap); va_end(ap); return r;
}
static jlong call_j_v(JNIEnv *e, jobject o, jmethodID m, ...) {
    va_list ap; va_start(ap, m); jlong r = (*e)->CallLongMethodV(e, o, m, ap); va_end(ap); return r;
}
static jfloat call_f_v(JNIEnv *e, jobject o, jmethodID m, ...) {
    va_list ap; va_start(ap, m); jfloat r = (*e)->CallFloatMethodV(e, o, m, ap); va_end(ap); return r;
}
static jdouble call_d_v(JNIEnv *e, jobject o, jmethodID m, ...) {
    va_list ap; va_start(ap, m); jdouble r = (*e)->CallDoubleMethodV(e, o, m, ap); va_end(ap); return r;
}
static void call_v_v(JNIEnv *e, jobject o, jmethodID m, ...) {
    va_list ap; va_start(ap, m); (*e)->CallVoidMethodV(e, o, m, ap); va_end(ap);
}

static jobject call_nv_obj_v(JNIEnv *e, jobject o, jclass c, jmethodID m, ...) {
    va_list ap; va_start(ap, m); jobject r = (*e)->CallNonvirtualObjectMethodV(e, o, c, m, ap); va_end(ap); return r;
}
static jboolean call_nv_z_v(JNIEnv *e, jobject o, jclass c, jmethodID m, ...) {
    va_list ap; va_start(ap, m); jboolean r = (*e)->CallNonvirtualBooleanMethodV(e, o, c, m, ap); va_end(ap); return r;
}
static jbyte call_nv_b_v(JNIEnv *e, jobject o, jclass c, jmethodID m, ...) {
    va_list ap; va_start(ap, m); jbyte r = (*e)->CallNonvirtualByteMethodV(e, o, c, m, ap); va_end(ap); return r;
}
static jchar call_nv_c_v(JNIEnv *e, jobject o, jclass c, jmethodID m, ...) {
    va_list ap; va_start(ap, m); jchar r = (*e)->CallNonvirtualCharMethodV(e, o, c, m, ap); va_end(ap); return r;
}
static jshort call_nv_s_v(JNIEnv *e, jobject o, jclass c, jmethodID m, ...) {
    va_list ap; va_start(ap, m); jshort r = (*e)->CallNonvirtualShortMethodV(e, o, c, m, ap); va_end(ap); return r;
}
static jint call_nv_i_v(JNIEnv *e, jobject o, jclass c, jmethodID m, ...) {
    va_list ap; va_start(ap, m); jint r = (*e)->CallNonvirtualIntMethodV(e, o, c, m, ap); va_end(ap); return r;
}
static jlong call_nv_j_v(JNIEnv *e, jobject o, jclass c, jmethodID m, ...) {
    va_list ap; va_start(ap, m); jlong r = (*e)->CallNonvirtualLongMethodV(e, o, c, m, ap); va_end(ap); return r;
}
static jfloat call_nv_f_v(JNIEnv *e, jobject o, jclass c, jmethodID m, ...) {
    va_list ap; va_start(ap, m); jfloat r = (*e)->CallNonvirtualFloatMethodV(e, o, c, m, ap); va_end(ap); return r;
}
static jdouble call_nv_d_v(JNIEnv *e, jobject o, jclass c, jmethodID m, ...) {
    va_list ap; va_start(ap, m); jdouble r = (*e)->CallNonvirtualDoubleMethodV(e, o, c, m, ap); va_end(ap); return r;
}
static void call_nv_v_v(JNIEnv *e, jobject o, jclass c, jmethodID m, ...) {
    va_list ap; va_start(ap, m); (*e)->CallNonvirtualVoidMethodV(e, o, c, m, ap); va_end(ap);
}

static jobject call_st_obj_v(JNIEnv *e, jclass c, jmethodID m, ...) {
    va_list ap; va_start(ap, m); jobject r = (*e)->CallStaticObjectMethodV(e, c, m, ap); va_end(ap); return r;
}
static jboolean call_st_z_v(JNIEnv *e, jclass c, jmethodID m, ...) {
    va_list ap; va_start(ap, m); jboolean r = (*e)->CallStaticBooleanMethodV(e, c, m, ap); va_end(ap); return r;
}
static jbyte call_st_b_v(JNIEnv *e, jclass c, jmethodID m, ...) {
    va_list ap; va_start(ap, m); jbyte r = (*e)->CallStaticByteMethodV(e, c, m, ap); va_end(ap); return r;
}
static jchar call_st_c_v(JNIEnv *e, jclass c, jmethodID m, ...) {
    va_list ap; va_start(ap, m); jchar r = (*e)->CallStaticCharMethodV(e, c, m, ap); va_end(ap); return r;
}
static jshort call_st_s_v(JNIEnv *e, jclass c, jmethodID m, ...) {
    va_list ap; va_start(ap, m); jshort r = (*e)->CallStaticShortMethodV(e, c, m, ap); va_end(ap); return r;
}
static jint call_st_i_v(JNIEnv *e, jclass c, jmethodID m, ...) {
    va_list ap; va_start(ap, m); jint r = (*e)->CallStaticIntMethodV(e, c, m, ap); va_end(ap); return r;
}
static jlong call_st_j_v(JNIEnv *e, jclass c, jmethodID m, ...) {
    va_list ap; va_start(ap, m); jlong r = (*e)->CallStaticLongMethodV(e, c, m, ap); va_end(ap); return r;
}
static jfloat call_st_f_v(JNIEnv *e, jclass c, jmethodID m, ...) {
    va_list ap; va_start(ap, m); jfloat r = (*e)->CallStaticFloatMethodV(e, c, m, ap); va_end(ap); return r;
}
static jdouble call_st_d_v(JNIEnv *e, jclass c, jmethodID m, ...) {
    va_list ap; va_start(ap, m); jdouble r = (*e)->CallStaticDoubleMethodV(e, c, m, ap); va_end(ap); return r;
}
static void call_st_v_v(JNIEnv *e, jclass c, jmethodID m, ...) {
    va_list ap; va_start(ap, m); (*e)->CallStaticVoidMethodV(e, c, m, ap); va_end(ap);
}

JNIEXPORT jstring JNICALL Java_Test_testVirtualForms(JNIEnv *env, jclass cls, jobject target) {
    char buf[256];
    jvalue a;
    (void)cls;
    jclass c = (*env)->GetObjectClass(env, target);
    jmethodID mObj = (*env)->GetMethodID(env, c, "mObj", "(I)Ljava/lang/String;");
    jmethodID mZ = (*env)->GetMethodID(env, c, "mZ", "(Z)Z");
    jmethodID mB = (*env)->GetMethodID(env, c, "mB", "(B)B");
    jmethodID mC = (*env)->GetMethodID(env, c, "mC", "(C)C");
    jmethodID mS = (*env)->GetMethodID(env, c, "mS", "(S)S");
    jmethodID mI = (*env)->GetMethodID(env, c, "mI", "(I)I");
    jmethodID mJ = (*env)->GetMethodID(env, c, "mJ", "(J)J");
    jmethodID mF = (*env)->GetMethodID(env, c, "mF", "(F)F");
    jmethodID mD = (*env)->GetMethodID(env, c, "mD", "(D)D");
    jmethodID mV = (*env)->GetMethodID(env, c, "mV", "(I)V");

    /* Varargs */
    jstring rObj = (jstring)(*env)->CallObjectMethod(env, target, mObj, (jint)1);
    jboolean rZ = (*env)->CallBooleanMethod(env, target, mZ, JNI_TRUE);
    jbyte rB = (*env)->CallByteMethod(env, target, mB, (jint)5);
    jchar rC = (*env)->CallCharMethod(env, target, mC, (jint)'A');
    jshort rS = (*env)->CallShortMethod(env, target, mS, (jint)7);
    jint rI = (*env)->CallIntMethod(env, target, mI, (jint)9);
    jlong rJ = (*env)->CallLongMethod(env, target, mJ, (jlong)11);
    jfloat rF = (*env)->CallFloatMethod(env, target, mF, 1.0);
    jdouble rD = (*env)->CallDoubleMethod(env, target, mD, 2.0);
    (*env)->CallVoidMethod(env, target, mV, (jint)1);

    /* V form */
    jstring rObjV = (jstring)call_obj_v(env, target, mObj, (jint)2);
    rZ = (jboolean)(rZ && call_z_v(env, target, mZ, JNI_TRUE));
    rB = (jbyte)(rB + call_b_v(env, target, mB, (jint)5));
    rC = call_c_v(env, target, mC, (jint)rC);
    rS = (jshort)(rS + call_s_v(env, target, mS, (jint)7));
    rI += call_i_v(env, target, mI, (jint)9);
    rJ += call_j_v(env, target, mJ, (jlong)11);
    rF += call_f_v(env, target, mF, 1.0);
    rD += call_d_v(env, target, mD, 2.0);
    call_v_v(env, target, mV, (jint)2);

    /* A form */
    a.i = 3; jstring rObjA = (jstring)(*env)->CallObjectMethodA(env, target, mObj, &a);
    a.z = JNI_TRUE; rZ = (jboolean)(rZ && (*env)->CallBooleanMethodA(env, target, mZ, &a));
    a.b = 5; rB = (jbyte)(rB + (*env)->CallByteMethodA(env, target, mB, &a));
    a.c = rC; rC = (*env)->CallCharMethodA(env, target, mC, &a);
    a.s = 7; rS = (jshort)(rS + (*env)->CallShortMethodA(env, target, mS, &a));
    a.i = 9; rI += (*env)->CallIntMethodA(env, target, mI, &a);
    a.j = 11; rJ += (*env)->CallLongMethodA(env, target, mJ, &a);
    a.f = 1.0f; rF += (*env)->CallFloatMethodA(env, target, mF, &a);
    a.d = 2.0; rD += (*env)->CallDoubleMethodA(env, target, mD, &a);
    a.i = 3; (*env)->CallVoidMethodA(env, target, mV, &a);

    const char *sObj = rObj != NULL ? (*env)->GetStringUTFChars(env, rObj, NULL) : NULL;
    const char *sObjV = rObjV != NULL ? (*env)->GetStringUTFChars(env, rObjV, NULL) : NULL;
    const char *sObjA = rObjA != NULL ? (*env)->GetStringUTFChars(env, rObjA, NULL) : NULL;
    snprintf(buf, sizeof(buf), "%s/%s/%s,%d,%d,%c,%d,%d,%lld,%.1f,%.1f",
        sObj ? sObj : "null", sObjV ? sObjV : "null", sObjA ? sObjA : "null",
        (int)rZ, (int)rB, (char)rC, (int)rS, (int)rI, (long long)rJ, (double)rF, (double)rD);
    if (sObj != NULL) (*env)->ReleaseStringUTFChars(env, rObj, sObj);
    if (sObjV != NULL) (*env)->ReleaseStringUTFChars(env, rObjV, sObjV);
    if (sObjA != NULL) (*env)->ReleaseStringUTFChars(env, rObjA, sObjA);
    return (*env)->NewStringUTF(env, buf);
}

JNIEXPORT jstring JNICALL Java_Test_testNonvirtualForms(JNIEnv *env, jclass cls, jobject target, jclass baseCls) {
    char buf[256];
    jvalue a;
    (void)cls;
    jmethodID mObj = (*env)->GetMethodID(env, baseCls, "mObj", "(I)Ljava/lang/String;");
    jmethodID mZ = (*env)->GetMethodID(env, baseCls, "mZ", "(Z)Z");
    jmethodID mB = (*env)->GetMethodID(env, baseCls, "mB", "(B)B");
    jmethodID mC = (*env)->GetMethodID(env, baseCls, "mC", "(C)C");
    jmethodID mS = (*env)->GetMethodID(env, baseCls, "mS", "(S)S");
    jmethodID mI = (*env)->GetMethodID(env, baseCls, "mI", "(I)I");
    jmethodID mJ = (*env)->GetMethodID(env, baseCls, "mJ", "(J)J");
    jmethodID mF = (*env)->GetMethodID(env, baseCls, "mF", "(F)F");
    jmethodID mD = (*env)->GetMethodID(env, baseCls, "mD", "(D)D");
    jmethodID mV = (*env)->GetMethodID(env, baseCls, "mV", "(I)V");

    jstring rObj = (jstring)(*env)->CallNonvirtualObjectMethod(env, target, baseCls, mObj, (jint)1);
    jboolean rZ = (*env)->CallNonvirtualBooleanMethod(env, target, baseCls, mZ, JNI_FALSE);
    jbyte rB = (*env)->CallNonvirtualByteMethod(env, target, baseCls, mB, (jint)5);
    jchar rC = (*env)->CallNonvirtualCharMethod(env, target, baseCls, mC, (jint)'A');
    jshort rS = (*env)->CallNonvirtualShortMethod(env, target, baseCls, mS, (jint)7);
    jint rI = (*env)->CallNonvirtualIntMethod(env, target, baseCls, mI, (jint)9);
    jlong rJ = (*env)->CallNonvirtualLongMethod(env, target, baseCls, mJ, (jlong)11);
    jfloat rF = (*env)->CallNonvirtualFloatMethod(env, target, baseCls, mF, 1.0);
    jdouble rD = (*env)->CallNonvirtualDoubleMethod(env, target, baseCls, mD, 2.0);
    (*env)->CallNonvirtualVoidMethod(env, target, baseCls, mV, (jint)1);

    jstring rObjV = (jstring)call_nv_obj_v(env, target, baseCls, mObj, (jint)2);
    rZ = (jboolean)(rZ && call_nv_z_v(env, target, baseCls, mZ, JNI_FALSE));
    rB = (jbyte)(rB + call_nv_b_v(env, target, baseCls, mB, (jint)5));
    rC = call_nv_c_v(env, target, baseCls, mC, (jint)rC);
    rS = (jshort)(rS + call_nv_s_v(env, target, baseCls, mS, (jint)7));
    rI += call_nv_i_v(env, target, baseCls, mI, (jint)9);
    rJ += call_nv_j_v(env, target, baseCls, mJ, (jlong)11);
    rF += call_nv_f_v(env, target, baseCls, mF, 1.0);
    rD += call_nv_d_v(env, target, baseCls, mD, 2.0);
    call_nv_v_v(env, target, baseCls, mV, (jint)2);

    a.i = 3; jstring rObjA = (jstring)(*env)->CallNonvirtualObjectMethodA(env, target, baseCls, mObj, &a);
    a.z = JNI_FALSE; rZ = (jboolean)(rZ && (*env)->CallNonvirtualBooleanMethodA(env, target, baseCls, mZ, &a));
    a.b = 5; rB = (jbyte)(rB + (*env)->CallNonvirtualByteMethodA(env, target, baseCls, mB, &a));
    a.c = rC; rC = (*env)->CallNonvirtualCharMethodA(env, target, baseCls, mC, &a);
    a.s = 7; rS = (jshort)(rS + (*env)->CallNonvirtualShortMethodA(env, target, baseCls, mS, &a));
    a.i = 9; rI += (*env)->CallNonvirtualIntMethodA(env, target, baseCls, mI, &a);
    a.j = 11; rJ += (*env)->CallNonvirtualLongMethodA(env, target, baseCls, mJ, &a);
    a.f = 1.0f; rF += (*env)->CallNonvirtualFloatMethodA(env, target, baseCls, mF, &a);
    a.d = 2.0; rD += (*env)->CallNonvirtualDoubleMethodA(env, target, baseCls, mD, &a);
    a.i = 3; (*env)->CallNonvirtualVoidMethodA(env, target, baseCls, mV, &a);

    const char *sObj = rObj != NULL ? (*env)->GetStringUTFChars(env, rObj, NULL) : NULL;
    const char *sObjV = rObjV != NULL ? (*env)->GetStringUTFChars(env, rObjV, NULL) : NULL;
    const char *sObjA = rObjA != NULL ? (*env)->GetStringUTFChars(env, rObjA, NULL) : NULL;
    snprintf(buf, sizeof(buf), "%s/%s/%s,%d,%d,%c,%d,%d,%lld,%.1f,%.1f",
        sObj ? sObj : "null", sObjV ? sObjV : "null", sObjA ? sObjA : "null",
        (int)rZ, (int)rB, (char)rC, (int)rS, (int)rI, (long long)rJ, (double)rF, (double)rD);
    if (sObj != NULL) (*env)->ReleaseStringUTFChars(env, rObj, sObj);
    if (sObjV != NULL) (*env)->ReleaseStringUTFChars(env, rObjV, sObjV);
    if (sObjA != NULL) (*env)->ReleaseStringUTFChars(env, rObjA, sObjA);
    return (*env)->NewStringUTF(env, buf);
}

JNIEXPORT jstring JNICALL Java_Test_testStaticForms(JNIEnv *env, jclass cls, jclass subCls) {
    char buf[256];
    jvalue a;
    (void)cls;
    jmethodID sObj = (*env)->GetStaticMethodID(env, subCls, "sObj", "(I)Ljava/lang/String;");
    jmethodID sZ = (*env)->GetStaticMethodID(env, subCls, "sZ", "(Z)Z");
    jmethodID sB = (*env)->GetStaticMethodID(env, subCls, "sB", "(B)B");
    jmethodID sC = (*env)->GetStaticMethodID(env, subCls, "sC", "(C)C");
    jmethodID sS = (*env)->GetStaticMethodID(env, subCls, "sS", "(S)S");
    jmethodID sI = (*env)->GetStaticMethodID(env, subCls, "sI", "(I)I");
    jmethodID sJ = (*env)->GetStaticMethodID(env, subCls, "sJ", "(J)J");
    jmethodID sF = (*env)->GetStaticMethodID(env, subCls, "sF", "(F)F");
    jmethodID sD = (*env)->GetStaticMethodID(env, subCls, "sD", "(D)D");
    jmethodID sV = (*env)->GetStaticMethodID(env, subCls, "sV", "(I)V");

    jstring rObj = (jstring)(*env)->CallStaticObjectMethod(env, subCls, sObj, (jint)5);
    jboolean rZ = (*env)->CallStaticBooleanMethod(env, subCls, sZ, JNI_FALSE);
    jbyte rB = (*env)->CallStaticByteMethod(env, subCls, sB, (jint)10);
    jchar rC = (*env)->CallStaticCharMethod(env, subCls, sC, (jint)'A');
    jshort rS = (*env)->CallStaticShortMethod(env, subCls, sS, (jint)20);
    jint rI = (*env)->CallStaticIntMethod(env, subCls, sI, (jint)4);
    jlong rJ = (*env)->CallStaticLongMethod(env, subCls, sJ, (jlong)6);
    jfloat rF = (*env)->CallStaticFloatMethod(env, subCls, sF, 1.5);
    jdouble rD = (*env)->CallStaticDoubleMethod(env, subCls, sD, 2.5);
    (*env)->CallStaticVoidMethod(env, subCls, sV, (jint)4);

    jstring rObjV = (jstring)call_st_obj_v(env, subCls, sObj, (jint)6);
    rZ = (jboolean)(rZ && call_st_z_v(env, subCls, sZ, JNI_FALSE));
    rB = (jbyte)(rB + call_st_b_v(env, subCls, sB, (jint)10));
    rC = call_st_c_v(env, subCls, sC, (jint)rC);
    rS = (jshort)(rS + call_st_s_v(env, subCls, sS, (jint)20));
    rI += call_st_i_v(env, subCls, sI, (jint)4);
    rJ += call_st_j_v(env, subCls, sJ, (jlong)6);
    rF += call_st_f_v(env, subCls, sF, 1.5);
    rD += call_st_d_v(env, subCls, sD, 2.5);
    call_st_v_v(env, subCls, sV, (jint)5);

    a.i = 7; jstring rObjA = (jstring)(*env)->CallStaticObjectMethodA(env, subCls, sObj, &a);
    a.z = JNI_FALSE; rZ = (jboolean)(rZ && (*env)->CallStaticBooleanMethodA(env, subCls, sZ, &a));
    a.b = 10; rB = (jbyte)(rB + (*env)->CallStaticByteMethodA(env, subCls, sB, &a));
    a.c = rC; rC = (*env)->CallStaticCharMethodA(env, subCls, sC, &a);
    a.s = 20; rS = (jshort)(rS + (*env)->CallStaticShortMethodA(env, subCls, sS, &a));
    a.i = 4; rI += (*env)->CallStaticIntMethodA(env, subCls, sI, &a);
    a.j = 6; rJ += (*env)->CallStaticLongMethodA(env, subCls, sJ, &a);
    a.f = 1.5f; rF += (*env)->CallStaticFloatMethodA(env, subCls, sF, &a);
    a.d = 2.5; rD += (*env)->CallStaticDoubleMethodA(env, subCls, sD, &a);
    a.i = 6; (*env)->CallStaticVoidMethodA(env, subCls, sV, &a);

    const char *str = rObj != NULL ? (*env)->GetStringUTFChars(env, rObj, NULL) : NULL;
    const char *strV = rObjV != NULL ? (*env)->GetStringUTFChars(env, rObjV, NULL) : NULL;
    const char *strA = rObjA != NULL ? (*env)->GetStringUTFChars(env, rObjA, NULL) : NULL;
    snprintf(buf, sizeof(buf), "%s/%s/%s,%d,%d,%c,%d,%d,%lld,%.1f,%.1f",
        str ? str : "null", strV ? strV : "null", strA ? strA : "null",
        (int)rZ, (int)rB, (char)rC, (int)rS, (int)rI, (long long)rJ, (double)rF, (double)rD);
    if (str != NULL) (*env)->ReleaseStringUTFChars(env, rObj, str);
    if (strV != NULL) (*env)->ReleaseStringUTFChars(env, rObjV, strV);
    if (strA != NULL) (*env)->ReleaseStringUTFChars(env, rObjA, strA);
    return (*env)->NewStringUTF(env, buf);
}

JNIEXPORT void JNICALL Java_Test_lookupMissingMethod(JNIEnv *env, jclass cls, jclass subCls) {
    (void)cls;
    (void)(*env)->GetMethodID(env, subCls, "noSuchMethod", "()V");
}
