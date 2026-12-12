import java.lang.ref.WeakReference;
import java.lang.reflect.Method;

public class UnloadingTest {
    private static Object holdInstance;
    private static WeakReference<ClassLoader> loaderRef;
    private static WeakReference<Class<?>> classRef;
    private static WeakReference<Object> staticInstRef;

    private static String keptInterned;
    private static WeakReference<String> ephemeralInternRef;

    static final class EphemeralLoader extends ClassLoader {
        EphemeralLoader() {
            super(UnloadingTest.class.getClassLoader());
        }

        Class<?> define(String name, byte[] bytes) {
            return defineClass(name, bytes, 0, bytes.length);
        }
    }

    public static void setupSelfCycle(byte[] classBytes) throws Exception {
        EphemeralLoader loader = new EphemeralLoader();
        Class<?> cls = loader.define("SelfCyclePayload", classBytes);
        Object inst = cls.getDeclaredConstructor().newInstance();
        Object staticInst = cls.getField("INSTANCE").get(null);
        if (staticInst == null || staticInst.getClass() != cls) {
            throw new AssertionError("expected static self-cycle instance");
        }
        holdInstance = inst;
        loaderRef = new WeakReference<ClassLoader>(loader);
        classRef = new WeakReference<Class<?>>(cls);
        staticInstRef = new WeakReference<Object>(staticInst);
    }

    public static boolean allSelfCycleRefsAlive() {
        return loaderRef.get() != null
            && classRef.get() != null
            && staticInstRef.get() != null;
    }

    public static void releaseSelfCycleInstance() {
        holdInstance = null;
    }

    public static boolean allSelfCycleRefsCleared() {
        return loaderRef.get() == null
            && classRef.get() == null
            && staticInstRef.get() == null;
    }

    public static boolean loadAndDropEphemeral(byte[] classBytes) throws Exception {
        EphemeralLoader loader = new EphemeralLoader();
        Class<?> cls = loader.define("SelfCyclePayload", classBytes);
        Object inst = cls.getDeclaredConstructor().newInstance();
        Method tagMethod = cls.getMethod("tag");
        Object result = tagMethod.invoke(inst);
        return Integer.valueOf(42).equals(result);
    }

    public static boolean setupInternTest() {
        String keptA = new StringBuilder("ristretto-kept-intern-").append(42).toString().intern();
        String keptB = new StringBuilder("ristretto-kept-intern-").append(42).toString().intern();
        if (keptA != keptB) {
            return false;
        }
        keptInterned = keptA;

        String ephA = new StringBuilder("ristretto-ephemeral-intern-").append(99).toString().intern();
        String ephB = new StringBuilder("ristretto-ephemeral-intern-").append(99).toString().intern();
        if (ephA != ephB) {
            return false;
        }
        ephemeralInternRef = new WeakReference<String>(ephA);
        return true;
    }

    public static boolean verifyInternAfterGc() {
        String keptAgain = new StringBuilder("ristretto-kept-intern-").append(42).toString().intern();
        return ephemeralInternRef.get() == null && keptAgain == keptInterned;
    }
}
