import java.lang.ref.WeakReference;
import support.*;

public class Test {
    static byte[] buildEphemeral() {
        return ClassBuilder.of("EphemeralClass")
            .withDefaultConstructor()
            .withMethod(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC, "id", "()I", 1, 0,
                c -> c.bipush(55).ireturn())
            .build();
    }

    static WeakReference<Class<?>> loadUnreachable() throws Throwable {
        MemoryLoader loader = new MemoryLoader();
        Class<?> cls = loader.define("EphemeralClass", buildEphemeral());
        Checks.assertEquals(((Integer) cls.getMethod("id").invoke(null)).intValue(), 55, "invoke ephemeral");
        return new WeakReference<Class<?>>(cls);
    }

    public static void main(String[] args) throws Throwable {
        // JLS 12.7 normative invariant 1: Bootstrap classes must NEVER be unloaded.
        WeakReference<Class<?>> bootRef = new WeakReference<Class<?>>(String.class);
        System.gc();
        Checks.assertTrue(bootRef.get() == String.class, "bootstrap class must never unload");

        // JLS 12.7 normative invariant 2: A class MUST NOT be unloaded while its defining loader
        // or an instance of the class remains reachable.
        MemoryLoader liveLoader = new MemoryLoader();
        Class<?> liveClass = liveLoader.define("EphemeralClass", buildEphemeral());
        Object instance = liveClass.getDeclaredConstructor().newInstance();
        WeakReference<Class<?>> liveClassRef = new WeakReference<Class<?>>(liveClass);
        WeakReference<ClassLoader> liveLoaderRef = new WeakReference<ClassLoader>(liveLoader);
        liveClass = null;
        liveLoader = null;
        for (int i = 0; i < 4; i++) {
            byte[] churn = new byte[32 * 1024];
            if (churn[0] == 99) throw new AssertionError();
            System.gc();
        }
        Checks.assertTrue(liveClassRef.get() != null, "class must stay loaded while instance is reachable");
        Checks.assertTrue(liveLoaderRef.get() != null, "defining loader must stay reachable while instance is reachable");
        Checks.assertTrue(instance.getClass() == liveClassRef.get(), "instance class matches");

        // JLS 12.7: Unreachable loader/class may be unloaded (or safely retained) across GC without errors.
        WeakReference<Class<?>> ephemeral = loadUnreachable();
        System.gc();
        Class<?> maybeLoaded = ephemeral.get();
        if (maybeLoaded != null) {
            Checks.assertEquals(((Integer) maybeLoaded.getMethod("id").invoke(null)).intValue(), 55, "retained class still valid");
        }

        System.out.println("JLS.12.7.CLASS_UNLOADING passed");
    }
}
