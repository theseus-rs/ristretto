import java.lang.invoke.MethodHandles;
import java.lang.ref.WeakReference;

public class HiddenTest {
    private static Object holdWeakInstance;
    private static WeakReference<Class<?>> weakClassRef;
    private static WeakReference<Object> weakStaticRef;
    private static WeakReference<Class<?>> strongClassRef;

    public static boolean setupHiddenClasses(byte[] classBytes) throws Throwable {
        MethodHandles.Lookup lookup = MethodHandles.lookup();

        Class<?> weakCls = lookup.defineHiddenClass(classBytes, true).lookupClass();
        if (!weakCls.isHidden()) {
            return false;
        }
        Object inst = weakCls.getDeclaredConstructor().newInstance();
        Object selfObj = weakCls.getField("SELF").get(null);
        if (selfObj == null || selfObj.getClass() != weakCls) {
            return false;
        }
        holdWeakInstance = inst;
        weakClassRef = new WeakReference<>(weakCls);
        weakStaticRef = new WeakReference<>(selfObj);

        Class<?> strongCls = lookup
            .defineHiddenClass(classBytes, true, MethodHandles.Lookup.ClassOption.STRONG)
            .lookupClass();
        if (!strongCls.isHidden()) {
            return false;
        }
        strongClassRef = new WeakReference<>(strongCls);
        return true;
    }

    public static boolean weakHiddenAlive() {
        return weakClassRef.get() != null
            && weakStaticRef.get() != null
            && strongClassRef.get() != null;
    }

    public static void releaseWeakHiddenInstance() {
        holdWeakInstance = null;
    }

    public static boolean weakHiddenUnloadedAndStrongAlive() {
        return weakClassRef.get() == null
            && weakStaticRef.get() == null
            && strongClassRef.get() != null;
    }
}
