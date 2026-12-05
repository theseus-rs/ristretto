#include <jvmti.h>
#include <stdio.h>
#include <string.h>

static char g_marker_path[1024] = {0};

/* Check the same native agent against both JVMTI implementations. Return the
 * source line on failure so the report names the failed API contract. */
#define CHECK(expr) do { if (!(expr)) return __LINE__; } while (0)

static int check_live_services(jvmtiEnv *env) {
    jvmtiPhase phase;
    jint processors = 0;
    jvmtiJlocationFormat locations;
    void *stored = NULL;
    CHECK((*env)->GetPhase(env, &phase) == JVMTI_ERROR_NONE && phase == JVMTI_PHASE_LIVE);
    CHECK((*env)->GetAvailableProcessors(env, &processors) == JVMTI_ERROR_NONE && processors > 0);
    CHECK((*env)->GetJLocationFormat(env, &locations) == JVMTI_ERROR_NONE && locations == JVMTI_JLOCATION_JVMBCI);
    CHECK((*env)->GetEnvironmentLocalStorage(env, &stored) == JVMTI_ERROR_NONE && stored == g_marker_path);

    jrawMonitorID monitor;
    CHECK((*env)->CreateRawMonitor(env, "agent test", &monitor) == JVMTI_ERROR_NONE);
    CHECK((*env)->RawMonitorEnter(env, monitor) == JVMTI_ERROR_NONE);
    CHECK((*env)->RawMonitorNotify(env, monitor) == JVMTI_ERROR_NONE);
    CHECK((*env)->RawMonitorNotifyAll(env, monitor) == JVMTI_ERROR_NONE);
    CHECK((*env)->RawMonitorWait(env, monitor, 1) == JVMTI_ERROR_NONE);
    CHECK((*env)->RawMonitorExit(env, monitor) == JVMTI_ERROR_NONE);
    CHECK((*env)->DestroyRawMonitor(env, monitor) == JVMTI_ERROR_NONE);

    jint count = 0;
    char **properties = NULL;
    CHECK((*env)->GetSystemProperties(env, &count, &properties) == JVMTI_ERROR_NONE);
    CHECK(count > 0 && properties != NULL);
    for (jint i = 0; i < count; i++) {
        CHECK(properties[i] && properties[i][0]);
        CHECK((*env)->Deallocate(env, (unsigned char *)properties[i]) == JVMTI_ERROR_NONE);
    }
    CHECK((*env)->Deallocate(env, (unsigned char *)properties) == JVMTI_ERROR_NONE);

#define ERROR_NAME(e) { e, #e }
    const struct { jvmtiError code; const char *name; } errors[] = {
        ERROR_NAME(JVMTI_ERROR_INVALID_THREAD), ERROR_NAME(JVMTI_ERROR_THREAD_NOT_SUSPENDED),
        ERROR_NAME(JVMTI_ERROR_INVALID_OBJECT), ERROR_NAME(JVMTI_ERROR_INVALID_CLASS),
        ERROR_NAME(JVMTI_ERROR_INVALID_METHODID), ERROR_NAME(JVMTI_ERROR_INVALID_FIELDID),
        ERROR_NAME(JVMTI_ERROR_NO_MORE_FRAMES), ERROR_NAME(JVMTI_ERROR_TYPE_MISMATCH),
        ERROR_NAME(JVMTI_ERROR_ABSENT_INFORMATION), ERROR_NAME(JVMTI_ERROR_INVALID_EVENT_TYPE),
        ERROR_NAME(JVMTI_ERROR_MUST_POSSESS_CAPABILITY), ERROR_NAME(JVMTI_ERROR_WRONG_PHASE),
        ERROR_NAME(JVMTI_ERROR_NULL_POINTER), ERROR_NAME(JVMTI_ERROR_INVALID_ENVIRONMENT)
    };
    for (size_t i = 0; i < sizeof(errors) / sizeof(errors[0]); i++) {
        char *name = NULL;
        CHECK((*env)->GetErrorName(env, errors[i].code, &name) == JVMTI_ERROR_NONE);
        CHECK(name != NULL && strcmp(name, errors[i].name) == 0);
        CHECK((*env)->Deallocate(env, (unsigned char *)name) == JVMTI_ERROR_NONE);
    }
    return 0;
}

static void JNICALL on_vm_init(jvmtiEnv *env, JNIEnv *jni, jthread thread) {
    (void)jni;
    (void)thread;
    int result = check_live_services(env);
    FILE *f = fopen(g_marker_path, "a");
    if (f != NULL) {
        fprintf(f, "LIVE services=%d\n", result);
        fclose(f);
    }
}

JNIEXPORT jint JNICALL Agent_OnLoad(JavaVM *vm, char *options, void *reserved) {
    (void)reserved;
    if (options != NULL) {
        strncpy(g_marker_path, options, sizeof(g_marker_path) - 1);
    }

    jvmtiEnv *jvmti = NULL;
    jint rc = (*vm)->GetEnv(vm, (void **)&jvmti, JVMTI_VERSION_1_2);
    if (rc != JNI_OK || jvmti == NULL) {
        return JNI_ERR;
    }

    jvmtiEventCallbacks callbacks = {0};
    callbacks.VMInit = on_vm_init;
    if ((*jvmti)->SetEnvironmentLocalStorage(jvmti, g_marker_path) != JVMTI_ERROR_NONE ||
        (*jvmti)->SetEventCallbacks(jvmti, &callbacks, sizeof(callbacks)) != JVMTI_ERROR_NONE ||
        (*jvmti)->SetEventNotificationMode(jvmti, JVMTI_ENABLE, JVMTI_EVENT_VM_INIT, NULL) != JVMTI_ERROR_NONE) {
        return JNI_ERR;
    }

    jint version = 0;
    jvmtiPhase phase = JVMTI_PHASE_DEAD;
    jvmtiCapabilities pot;
    memset(&pot, 0, sizeof(pot));

    jvmtiError err1 = (*jvmti)->GetVersionNumber(jvmti, &version);
    jvmtiError err2 = (*jvmti)->GetPhase(jvmti, &phase);
    jvmtiError err3 = (*jvmti)->GetPotentialCapabilities(jvmti, &pot);
    jvmtiError err4 = (*jvmti)->AddCapabilities(jvmti, &pot);
    jvmtiError err5 = (*jvmti)->SetSystemProperty(jvmti, "ristretto.native.test", "ok-from-c");
    char *prop_val = NULL;
    jvmtiError err6 = (*jvmti)->GetSystemProperty(jvmti, "ristretto.native.test", &prop_val);

    unsigned char *buf = NULL;
    jvmtiError err7 = (*jvmti)->Allocate(jvmti, 64, &buf);
    jvmtiError err8 = (buf != NULL) ? (*jvmti)->Deallocate(jvmti, buf) : JVMTI_ERROR_NULL_POINTER;

    FILE *f = fopen(g_marker_path, "w");
    if (f != NULL) {
        fprintf(f, "ONLOAD rc=%d errs=%d,%d,%d,%d,%d,%d,%d,%d ver=0x%x phase=%d prop=%s\n",
                (int)rc, (int)err1, (int)err2, (int)err3, (int)err4,
                (int)err5, (int)err6, (int)err7, (int)err8,
                (unsigned int)version, (int)phase,
                prop_val != NULL ? prop_val : "<null>");
        fclose(f);
    }
    if (prop_val != NULL) {
        (*jvmti)->Deallocate(jvmti, (unsigned char *)prop_val);
    }
    return JNI_OK;
}

JNIEXPORT void JNICALL Agent_OnUnload(JavaVM *vm) {
    (void)vm;
    if (g_marker_path[0] != '\0') {
        FILE *f = fopen(g_marker_path, "a");
        if (f != NULL) {
            fprintf(f, "UNLOADED\n");
            fclose(f);
        }
    }
}
