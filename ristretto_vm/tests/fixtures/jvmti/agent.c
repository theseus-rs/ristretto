#include <jvmti.h>
#include <stdio.h>
#include <string.h>

static char g_marker_path[1024] = {0};

/* Check the same native agent against both JVMTI implementations. Return the
 * source line on failure so the report names the failed API contract. */
#define CHECK(expr) do { if (!(expr)) return __LINE__; } while (0)

static int check_independent_environment(JavaVM *vm, jvmtiEnv *primary) {
    jvmtiEnv *other = NULL;
    void *stored = NULL;
    CHECK((*vm)->GetEnv(vm, (void **)&other, JVMTI_VERSION_1_2) == JNI_OK);
    CHECK(other != NULL && other != primary);
    CHECK((*other)->GetEnvironmentLocalStorage(other, &stored) == JVMTI_ERROR_NONE && stored == NULL);
    CHECK((*other)->SetEnvironmentLocalStorage(other, &other) == JVMTI_ERROR_NONE);
    CHECK((*other)->GetEnvironmentLocalStorage(other, &stored) == JVMTI_ERROR_NONE && stored == &other);
    CHECK((*other)->SetEnvironmentLocalStorage(other, NULL) == JVMTI_ERROR_NONE);
    CHECK((*other)->DisposeEnvironment(other) == JVMTI_ERROR_NONE);
    CHECK((*primary)->GetEnvironmentLocalStorage(primary, &stored) == JVMTI_ERROR_NONE && stored == g_marker_path);
    return 0;
}

static int check_live_services(jvmtiEnv *env) {
    jvmtiPhase phase;
    jint processors = 0;
    jvmtiJlocationFormat locations;
    void *stored = NULL;
    CHECK((*env)->GetPhase(env, &phase) == JVMTI_ERROR_NONE && phase == JVMTI_PHASE_LIVE);
    CHECK((*env)->GetAvailableProcessors(env, &processors) == JVMTI_ERROR_NONE && processors > 0);
    CHECK((*env)->GetJLocationFormat(env, &locations) == JVMTI_ERROR_NONE && locations == JVMTI_JLOCATION_JVMBCI);
    CHECK((*env)->GetEnvironmentLocalStorage(env, &stored) == JVMTI_ERROR_NONE && stored == g_marker_path);

    const jvmtiEvent notifications[] = {
        JVMTI_EVENT_THREAD_START, JVMTI_EVENT_THREAD_END, JVMTI_EVENT_CLASS_LOAD,
        JVMTI_EVENT_CLASS_PREPARE, JVMTI_EVENT_DATA_DUMP_REQUEST, JVMTI_EVENT_VM_DEATH
    };
    for (size_t i = 0; i < sizeof(notifications) / sizeof(notifications[0]); ++i) {
        CHECK((*env)->SetEventNotificationMode(env, JVMTI_ENABLE, notifications[i], NULL) == JVMTI_ERROR_NONE);
        CHECK((*env)->SetEventNotificationMode(env, JVMTI_DISABLE, notifications[i], NULL) == JVMTI_ERROR_NONE);
    }
    CHECK((*env)->SetEventNotificationMode(env, JVMTI_ENABLE, (jvmtiEvent)10000, NULL) == JVMTI_ERROR_INVALID_EVENT_TYPE);

    jvmtiCapabilities held = {0}, release = {0};
    CHECK((*env)->GetCapabilities(env, &held) == JVMTI_ERROR_NONE);
    CHECK(held.can_get_bytecodes && held.can_get_source_file_name);
    release.can_get_bytecodes = 1;
    CHECK((*env)->RelinquishCapabilities(env, &release) == JVMTI_ERROR_NONE);
    CHECK((*env)->GetCapabilities(env, &held) == JVMTI_ERROR_NONE);
    CHECK(!held.can_get_bytecodes && held.can_get_source_file_name);
    CHECK((*env)->AddCapabilities(env, &release) == JVMTI_ERROR_NONE);
    CHECK((*env)->GetCapabilities(env, &held) == JVMTI_ERROR_NONE && held.can_get_bytecodes);
    CHECK((*env)->ForceGarbageCollection(env) == JVMTI_ERROR_NONE);

    unsigned char *memory = NULL;
    CHECK((*env)->Allocate(env, -1, &memory) == JVMTI_ERROR_ILLEGAL_ARGUMENT);
    CHECK((*env)->Allocate(env, 0, &memory) == JVMTI_ERROR_NONE && memory == NULL);
    CHECK((*env)->Deallocate(env, memory) == JVMTI_ERROR_NONE);
    CHECK((*env)->GetPhase(env, NULL) == JVMTI_ERROR_NULL_POINTER);
    CHECK((*env)->GetVersionNumber(env, NULL) == JVMTI_ERROR_NULL_POINTER);
    CHECK((*env)->GetAvailableProcessors(env, NULL) == JVMTI_ERROR_NULL_POINTER);
    CHECK((*env)->GetJLocationFormat(env, NULL) == JVMTI_ERROR_NULL_POINTER);
    CHECK((*env)->GetCapabilities(env, NULL) == JVMTI_ERROR_NULL_POINTER);
    CHECK((*env)->GetEnvironmentLocalStorage(env, NULL) == JVMTI_ERROR_NULL_POINTER);

    jrawMonitorID monitor;
    CHECK((*env)->CreateRawMonitor(env, "agent test", &monitor) == JVMTI_ERROR_NONE);
    CHECK((*env)->RawMonitorNotify(env, monitor) == JVMTI_ERROR_NOT_MONITOR_OWNER);
    CHECK((*env)->RawMonitorNotifyAll(env, monitor) == JVMTI_ERROR_NOT_MONITOR_OWNER);
    CHECK((*env)->RawMonitorWait(env, monitor, 1) == JVMTI_ERROR_NOT_MONITOR_OWNER);
    CHECK((*env)->RawMonitorExit(env, monitor) == JVMTI_ERROR_NOT_MONITOR_OWNER);
    CHECK((*env)->RawMonitorEnter(env, monitor) == JVMTI_ERROR_NONE);
    CHECK((*env)->RawMonitorEnter(env, monitor) == JVMTI_ERROR_NONE);
    CHECK((*env)->RawMonitorNotify(env, monitor) == JVMTI_ERROR_NONE);
    CHECK((*env)->RawMonitorNotifyAll(env, monitor) == JVMTI_ERROR_NONE);
    CHECK((*env)->RawMonitorWait(env, monitor, 1) == JVMTI_ERROR_NONE);
    CHECK((*env)->RawMonitorExit(env, monitor) == JVMTI_ERROR_NONE);
    CHECK((*env)->RawMonitorNotify(env, monitor) == JVMTI_ERROR_NONE);
    CHECK((*env)->RawMonitorExit(env, monitor) == JVMTI_ERROR_NONE);
    CHECK((*env)->RawMonitorExit(env, monitor) == JVMTI_ERROR_NOT_MONITOR_OWNER);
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

    return 0;
}

/* Query the full numeric range, including reserved gaps, against each VM. */
static int record_error_names(jvmtiEnv *env, FILE *report) {
    for (jint code = 0; code <= JVMTI_ERROR_MAX; code++) {
        char *name = NULL;
        jvmtiError result = (*env)->GetErrorName(env, (jvmtiError)code, &name);
        if (result == JVMTI_ERROR_ILLEGAL_ARGUMENT) continue;
        CHECK(result == JVMTI_ERROR_NONE && name != NULL);
        fprintf(report, "ERROR_NAME %d %s\n", code, name);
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
        if (result == 0) result = record_error_names(env, f);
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
    int environment_error = check_independent_environment(vm, jvmti);
    if (environment_error != 0) {
        fprintf(stderr, "JVMTI environment check failed at line %d\n", environment_error);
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
