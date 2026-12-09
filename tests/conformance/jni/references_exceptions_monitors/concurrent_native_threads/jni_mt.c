#include <jni.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

#ifdef _WIN32
#include <windows.h>
#else
#include <pthread.h>
#endif

typedef struct {
    JavaVM *vm;
    jclass test_cls;
    jintArray worker_arr;
    int worker_id;
    int iterations;
    int ok;
} WorkerArgs;

static void run_worker(WorkerArgs *w) {
    JNIEnv *env = NULL;
    char name[32];
    snprintf(name, sizeof(name), "jni-worker-%d", w->worker_id);
    JavaVMAttachArgs args;
    args.version = JNI_VERSION_1_8;
    args.name = name;
    args.group = NULL;

    if ((*w->vm)->AttachCurrentThread(w->vm, (void **)&env, &args) != JNI_OK || env == NULL) {
        w->ok = 0;
        return;
    }

    jmethodID recordMid = (*env)->GetStaticMethodID(env, w->test_cls, "recordWorkerStep", "(I)Z");
    if (recordMid == NULL) {
        (*w->vm)->DetachCurrentThread(w->vm);
        w->ok = 0;
        return;
    }

    int all_ok = 1;
    for (int i = 0; i < w->iterations; i++) {
        /* Exercise GlobalRef / WeakGlobalRef concurrently across threads. */
        jstring s = (*env)->NewStringUTF(env, name);
        jobject gref = (*env)->NewGlobalRef(env, s);
        jweak wref = (*env)->NewWeakGlobalRef(env, gref);
        if (gref == NULL || wref == NULL || (*env)->IsSameObject(env, gref, wref) != JNI_TRUE) {
            all_ok = 0;
        }
        (*env)->DeleteWeakGlobalRef(env, wref);
        (*env)->DeleteGlobalRef(env, gref);
        (*env)->DeleteLocalRef(env, s);

        /* Exercise FindClass & GetPrimitiveArrayCritical concurrently on disjoint arrays
         * (safe under both pinning GCs and copying GCs / -Xcheck:jni). */
        jclass strCls = (*env)->FindClass(env, "java/lang/String");
        if (strCls == NULL) {
            all_ok = 0;
        } else {
            (*env)->DeleteLocalRef(env, strCls);
        }

        jint *crit = (jint *)(*env)->GetPrimitiveArrayCritical(env, w->worker_arr, NULL);
        if (crit == NULL) {
            all_ok = 0;
        } else {
            if (crit[0] < 0) {
                all_ok = 0;
            }
            crit[0] += 1;
            (*env)->ReleasePrimitiveArrayCritical(env, w->worker_arr, crit, 0);
        }

        jboolean stepOk = (*env)->CallStaticBooleanMethod(env, w->test_cls, recordMid, (jint)w->worker_id);
        if (stepOk != JNI_TRUE || (*env)->ExceptionCheck(env)) {
            (*env)->ExceptionClear(env);
            all_ok = 0;
        }
    }

    w->ok = all_ok;
    (*w->vm)->DetachCurrentThread(w->vm);
}

typedef struct {
    JavaVM *vm;
    jclass test_cls;
    jobject lock_obj;
    int entered_ok;
} MonitorDetachArgs;

static MonitorDetachArgs g_monitor_args;
static int g_monitor_started = 0;
#ifdef _WIN32
static HANDLE g_monitor_thread = NULL;
#else
static pthread_t g_monitor_thread;
#endif

static void run_monitor_detach(MonitorDetachArgs *m) {
    JNIEnv *env = NULL;
    JavaVMAttachArgs args;
    args.version = JNI_VERSION_1_8;
    args.name = "jni-monitor-holder";
    args.group = NULL;

    if ((*m->vm)->AttachCurrentThread(m->vm, (void **)&env, &args) != JNI_OK || env == NULL) {
        return;
    }

    /* Acquire Java monitor via MonitorEnter and intentionally DO NOT call MonitorExit. */
    if ((*env)->MonitorEnter(env, m->lock_obj) == JNI_OK) {
        m->entered_ok = 1;
    }

    /* Publish this native thread's java.lang.Thread object and hold the lock until Java releases. */
    jmethodID pubMid = (*env)->GetStaticMethodID(
        env,
        m->test_cls,
        "onMonitorHolderReady",
        "(Ljava/lang/Object;)V"
    );
    if (pubMid != NULL) {
        (*env)->CallStaticVoidMethod(env, m->test_cls, pubMid, m->lock_obj);
        if ((*env)->ExceptionCheck(env)) {
            (*env)->ExceptionClear(env);
        }
    }

    /* Per JNI spec §5, DetachCurrentThread MUST release held monitors and notify Thread.join(). */
    (*m->vm)->DetachCurrentThread(m->vm);
}

#ifdef _WIN32
static DWORD WINAPI win_worker_main(LPVOID p) { run_worker((WorkerArgs *)p); return 0; }
static DWORD WINAPI win_monitor_main(LPVOID p) { run_monitor_detach((MonitorDetachArgs *)p); return 0; }
#else
static void *posix_worker_main(void *p) { run_worker((WorkerArgs *)p); return NULL; }
static void *posix_monitor_main(void *p) { run_monitor_detach((MonitorDetachArgs *)p); return NULL; }
#endif

JNIEXPORT jboolean JNICALL Java_Test_runConcurrentWorkers(
    JNIEnv *env,
    jclass cls,
    jobjectArray perWorkerArrs,
    jint iterations
) {
    JavaVM *vm = NULL;
    if (perWorkerArrs == NULL || (*env)->GetArrayLength(env, perWorkerArrs) < 4) {
        return JNI_FALSE;
    }
    if ((*env)->GetJavaVM(env, &vm) != JNI_OK || vm == NULL) {
        return JNI_FALSE;
    }
    jclass globalCls = (jclass)(*env)->NewGlobalRef(env, cls);
    jintArray globalArrs[4] = {NULL, NULL, NULL, NULL};
    for (int i = 0; i < 4; i++) {
        jintArray elem = (jintArray)(*env)->GetObjectArrayElement(env, perWorkerArrs, i);
        if (elem == NULL || (*env)->GetArrayLength(env, elem) < 1) {
            for (int j = 0; j < i; j++) {
                (*env)->DeleteGlobalRef(env, globalArrs[j]);
            }
            (*env)->DeleteGlobalRef(env, globalCls);
            return JNI_FALSE;
        }
        globalArrs[i] = (jintArray)(*env)->NewGlobalRef(env, elem);
        (*env)->DeleteLocalRef(env, elem);
    }

    WorkerArgs workers[4];
    for (int i = 0; i < 4; i++) {
        workers[i].vm = vm;
        workers[i].test_cls = globalCls;
        workers[i].worker_arr = globalArrs[i];
        workers[i].worker_id = i;
        workers[i].iterations = (int)iterations;
        workers[i].ok = 0;
    }

#ifdef _WIN32
    HANDLE threads[4];
    for (int i = 0; i < 4; i++) {
        threads[i] = CreateThread(NULL, 0, win_worker_main, &workers[i], 0, NULL);
    }
    for (int i = 0; i < 4; i++) {
        if (threads[i] != NULL) {
            WaitForSingleObject(threads[i], INFINITE);
            CloseHandle(threads[i]);
        }
    }
#else
    pthread_t threads[4];
    int created[4] = {0, 0, 0, 0};
    for (int i = 0; i < 4; i++) {
        created[i] = (pthread_create(&threads[i], NULL, posix_worker_main, &workers[i]) == 0);
    }
    for (int i = 0; i < 4; i++) {
        if (created[i]) {
            pthread_join(threads[i], NULL);
        }
    }
#endif

    for (int i = 0; i < 4; i++) {
        (*env)->DeleteGlobalRef(env, globalArrs[i]);
    }
    (*env)->DeleteGlobalRef(env, globalCls);

    for (int i = 0; i < 4; i++) {
        if (!workers[i].ok) {
            return JNI_FALSE;
        }
    }
    return JNI_TRUE;
}

JNIEXPORT jboolean JNICALL Java_Test_startMonitorDetachThread(
    JNIEnv *env,
    jclass cls,
    jobject lockObj
) {
    JavaVM *vm = NULL;
    if ((*env)->GetJavaVM(env, &vm) != JNI_OK || vm == NULL) {
        return JNI_FALSE;
    }
    g_monitor_args.vm = vm;
    g_monitor_args.test_cls = (jclass)(*env)->NewGlobalRef(env, cls);
    g_monitor_args.lock_obj = (*env)->NewGlobalRef(env, lockObj);
    g_monitor_args.entered_ok = 0;

#ifdef _WIN32
    g_monitor_thread = CreateThread(NULL, 0, win_monitor_main, &g_monitor_args, 0, NULL);
    g_monitor_started = (g_monitor_thread != NULL);
#else
    g_monitor_started =
        (pthread_create(&g_monitor_thread, NULL, posix_monitor_main, &g_monitor_args) == 0);
#endif
    if (!g_monitor_started) {
        (*env)->DeleteGlobalRef(env, g_monitor_args.lock_obj);
        (*env)->DeleteGlobalRef(env, g_monitor_args.test_cls);
        return JNI_FALSE;
    }
    return JNI_TRUE;
}

JNIEXPORT jboolean JNICALL Java_Test_joinMonitorDetachThread(JNIEnv *env, jclass cls) {
    (void)cls;
    if (!g_monitor_started) {
        return JNI_FALSE;
    }
#ifdef _WIN32
    if (g_monitor_thread != NULL) {
        WaitForSingleObject(g_monitor_thread, INFINITE);
        CloseHandle(g_monitor_thread);
        g_monitor_thread = NULL;
    }
#else
    pthread_join(g_monitor_thread, NULL);
#endif
    g_monitor_started = 0;
    (*env)->DeleteGlobalRef(env, g_monitor_args.lock_obj);
    (*env)->DeleteGlobalRef(env, g_monitor_args.test_cls);
    return g_monitor_args.entered_ok ? JNI_TRUE : JNI_FALSE;
}
