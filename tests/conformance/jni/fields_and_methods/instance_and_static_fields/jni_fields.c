#include <jni.h>
#include <stdio.h>

JNIEXPORT jstring JNICALL Java_Test_exerciseInstanceFields(JNIEnv *env, jclass cls, jobject h) {
    char buf[256];
    (void)cls;
    jclass hc = (*env)->GetObjectClass(env, h);
    jfieldID fZ = (*env)->GetFieldID(env, hc, "fZ", "Z");
    jfieldID fB = (*env)->GetFieldID(env, hc, "fB", "B");
    jfieldID fC = (*env)->GetFieldID(env, hc, "fC", "C");
    jfieldID fS = (*env)->GetFieldID(env, hc, "fS", "S");
    jfieldID fI = (*env)->GetFieldID(env, hc, "fI", "I");
    jfieldID fJ = (*env)->GetFieldID(env, hc, "fJ", "J");
    jfieldID fF = (*env)->GetFieldID(env, hc, "fF", "F");
    jfieldID fD = (*env)->GetFieldID(env, hc, "fD", "D");
    jfieldID fL = (*env)->GetFieldID(env, hc, "fL", "Ljava/lang/String;");

    jboolean vZ = (*env)->GetBooleanField(env, h, fZ);
    jbyte vB = (*env)->GetByteField(env, h, fB);
    jchar vC = (*env)->GetCharField(env, h, fC);
    jshort vS = (*env)->GetShortField(env, h, fS);
    jint vI = (*env)->GetIntField(env, h, fI);
    jlong vJ = (*env)->GetLongField(env, h, fJ);
    jfloat vF = (*env)->GetFloatField(env, h, fF);
    jdouble vD = (*env)->GetDoubleField(env, h, fD);
    jstring vL = (jstring)(*env)->GetObjectField(env, h, fL);
    const char *sL = (*env)->GetStringUTFChars(env, vL, NULL);

    snprintf(
        buf,
        sizeof(buf),
        "%d,%d,%c,%d,%d,%lld,%.2f,%.2f,%s",
        (int)vZ,
        (int)vB,
        (char)vC,
        (int)vS,
        (int)vI,
        (long long)vJ,
        (double)vF,
        (double)vD,
        sL
    );
    (*env)->ReleaseStringUTFChars(env, vL, sL);

    (*env)->SetBooleanField(env, h, fZ, JNI_FALSE);
    (*env)->SetByteField(env, h, fB, (jbyte)55);
    (*env)->SetCharField(env, h, fC, (jchar)'M');
    (*env)->SetShortField(env, h, fS, (jshort)3210);
    (*env)->SetIntField(env, h, fI, -43210);
    (*env)->SetLongField(env, h, fJ, 112233445566LL);
    (*env)->SetFloatField(env, h, fF, -1.5f);
    (*env)->SetDoubleField(env, h, fD, 42.5);
    jstring newStr = (*env)->NewStringUTF(env, "updated");
    (*env)->SetObjectField(env, h, fL, newStr);

    return (*env)->NewStringUTF(env, buf);
}

JNIEXPORT jstring JNICALL Java_Test_exerciseStaticFields(JNIEnv *env, jclass cls, jclass hc) {
    char buf[256];
    (void)cls;
    jfieldID sZ = (*env)->GetStaticFieldID(env, hc, "sZ", "Z");
    jfieldID sB = (*env)->GetStaticFieldID(env, hc, "sB", "B");
    jfieldID sC = (*env)->GetStaticFieldID(env, hc, "sC", "C");
    jfieldID sS = (*env)->GetStaticFieldID(env, hc, "sS", "S");
    jfieldID sI = (*env)->GetStaticFieldID(env, hc, "sI", "I");
    jfieldID sJ = (*env)->GetStaticFieldID(env, hc, "sJ", "J");
    jfieldID sF = (*env)->GetStaticFieldID(env, hc, "sF", "F");
    jfieldID sD = (*env)->GetStaticFieldID(env, hc, "sD", "D");
    jfieldID sL = (*env)->GetStaticFieldID(env, hc, "sL", "Ljava/lang/String;");

    jboolean vZ = (*env)->GetStaticBooleanField(env, hc, sZ);
    jbyte vB = (*env)->GetStaticByteField(env, hc, sB);
    jchar vC = (*env)->GetStaticCharField(env, hc, sC);
    jshort vS = (*env)->GetStaticShortField(env, hc, sS);
    jint vI = (*env)->GetStaticIntField(env, hc, sI);
    jlong vJ = (*env)->GetStaticLongField(env, hc, sJ);
    jfloat vF = (*env)->GetStaticFloatField(env, hc, sF);
    jdouble vD = (*env)->GetStaticDoubleField(env, hc, sD);
    jstring vL = (jstring)(*env)->GetStaticObjectField(env, hc, sL);
    const char *str = (*env)->GetStringUTFChars(env, vL, NULL);

    snprintf(
        buf,
        sizeof(buf),
        "%d,%d,%c,%d,%d,%lld,%.1f,%.3f,%s",
        (int)vZ,
        (int)vB,
        (char)vC,
        (int)vS,
        (int)vI,
        (long long)vJ,
        (double)vF,
        (double)vD,
        str
    );
    (*env)->ReleaseStringUTFChars(env, vL, str);

    (*env)->SetStaticBooleanField(env, hc, sZ, JNI_TRUE);
    (*env)->SetStaticByteField(env, hc, sB, (jbyte)-99);
    (*env)->SetStaticCharField(env, hc, sC, (jchar)'A');
    (*env)->SetStaticShortField(env, hc, sS, (jshort)-777);
    (*env)->SetStaticIntField(env, hc, sI, 8888);
    (*env)->SetStaticLongField(env, hc, sJ, -999999999999LL);
    (*env)->SetStaticFloatField(env, hc, sF, 2.25f);
    (*env)->SetStaticDoubleField(env, hc, sD, -0.5);
    jstring newStr = (*env)->NewStringUTF(env, "static-updated");
    (*env)->SetStaticObjectField(env, hc, sL, newStr);

    return (*env)->NewStringUTF(env, buf);
}

JNIEXPORT jstring JNICALL Java_Test_exerciseShadowedAndInherited(
    JNIEnv *env,
    jclass cls,
    jobject h,
    jclass parentCls,
    jclass holderCls
) {
    char buf[128];
    (void)cls;
    jfieldID parentShadow = (*env)->GetFieldID(env, parentCls, "shadowed", "I");
    jfieldID holderShadow = (*env)->GetFieldID(env, holderCls, "shadowed", "I");
    jfieldID inherited = (*env)->GetFieldID(env, holderCls, "inheritedLong", "J");

    jint pVal = (*env)->GetIntField(env, h, parentShadow);
    jint hVal = (*env)->GetIntField(env, h, holderShadow);
    jlong iVal = (*env)->GetLongField(env, h, inherited);
    snprintf(buf, sizeof(buf), "%d,%d,%lld", (int)pVal, (int)hVal, (long long)iVal);

    (*env)->SetIntField(env, h, parentShadow, pVal + 11);
    (*env)->SetIntField(env, h, holderShadow, hVal + 22);
    (*env)->SetLongField(env, h, inherited, iVal + 1);
    return (*env)->NewStringUTF(env, buf);
}

JNIEXPORT void JNICALL Java_Test_lookupMissingField(JNIEnv *env, jclass cls, jclass hc) {
    (void)cls;
    (void)(*env)->GetFieldID(env, hc, "doesNotExist", "I");
}
