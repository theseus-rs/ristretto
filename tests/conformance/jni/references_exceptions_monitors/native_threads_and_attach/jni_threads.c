#include <jni.h>
#include <string.h>

#ifdef _WIN32
#include <windows.h>
#else
#include <pthread.h>
#endif

typedef struct {
    JavaVM *vm;
    jclass test_cls;
    jboolean as_daemon;
    char name[64];
    char result[128];
} ThreadJob;

static void run_job(ThreadJob *job) {
    JNIEnv *env = NULL;
    JavaVMAttachArgs args;
    args.version = JNI_VERSION_1_8;
    args.name = job->name;
    args.group = NULL;

    jint rc = job->as_daemon
        ? (*job->vm)->AttachCurrentThreadAsDaemon(job->vm, (void **)&env, &args)
        : (*job->vm)->AttachCurrentThread(job->vm, (void **)&env, &args);
    if (rc != JNI_OK || env == NULL) {
        strcpy(job->result, "ATTACH_FAILED");
        return;
    }

    jmethodID mid = (*env)->GetStaticMethodID(
        env, job->test_cls, "describeCurrentThread", "()Ljava/lang/String;"
    );
    if (mid == NULL) {
        strcpy(job->result, "MID_NULL");
        (*job->vm)->DetachCurrentThread(job->vm);
        return;
    }
    jstring desc = (jstring)(*env)->CallStaticObjectMethod(env, job->test_cls, mid);
    if (desc != NULL) {
        const char *utf = (*env)->GetStringUTFChars(env, desc, NULL);
        if (utf != NULL) {
            strncpy(job->result, utf, sizeof(job->result) - 1);
            job->result[sizeof(job->result) - 1] = '\0';
            (*env)->ReleaseStringUTFChars(env, desc, utf);
        }
    }
    (*job->vm)->DetachCurrentThread(job->vm);
}

#ifdef _WIN32
static DWORD WINAPI win_thread_main(LPVOID param) {
    run_job((ThreadJob *)param);
    return 0;
}
#else
static void *posix_thread_main(void *param) {
    run_job((ThreadJob *)param);
    return NULL;
}
#endif

JNIEXPORT jstring JNICALL Java_Test_runOnNativeOsThread(
    JNIEnv *env,
    jclass cls,
    jboolean asDaemon,
    jstring threadName
) {
    ThreadJob job;
    memset(&job, 0, sizeof(job));
    if ((*env)->GetJavaVM(env, &job.vm) != JNI_OK || job.vm == NULL) {
        return (*env)->NewStringUTF(env, "GET_VM_FAILED");
    }
    job.test_cls = (jclass)(*env)->NewGlobalRef(env, cls);
    job.as_daemon = asDaemon;
    const char *nameUtf = (*env)->GetStringUTFChars(env, threadName, NULL);
    if (nameUtf != NULL) {
        strncpy(job.name, nameUtf, sizeof(job.name) - 1);
        (*env)->ReleaseStringUTFChars(env, threadName, nameUtf);
    }

#ifdef _WIN32
    HANDLE th = CreateThread(NULL, 0, win_thread_main, &job, 0, NULL);
    if (th != NULL) {
        WaitForSingleObject(th, INFINITE);
        CloseHandle(th);
    } else {
        strcpy(job.result, "THREAD_CREATE_FAILED");
    }
#else
    pthread_t th;
    if (pthread_create(&th, NULL, posix_thread_main, &job) == 0) {
        pthread_join(th, NULL);
    } else {
        strcpy(job.result, "THREAD_CREATE_FAILED");
    }
#endif

    (*env)->DeleteGlobalRef(env, job.test_cls);
    return (*env)->NewStringUTF(env, job.result);
}
