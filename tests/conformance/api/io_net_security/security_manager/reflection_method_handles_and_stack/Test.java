import java.lang.invoke.MethodHandles;
import java.lang.reflect.Field;
import java.lang.reflect.ReflectPermission;
import java.security.AccessControlException;
import java.security.AccessController;
import java.security.PrivilegedAction;

public class Test {
    public static class Target {
        private String secret = "hidden-value";
        public String pub = "public-value";
    }

    public interface ReflectWorker {
        String tryDeclaredFields();
        String trySetAccessible(Field f);
        String tryPublicLookupPrivate();
    }

    public static class ReflectWorkerImpl implements ReflectWorker {
        @Override
        public String tryDeclaredFields() {
            try {
                Field[] fields = Target.class.getDeclaredFields();
                return "ALLOWED:" + fields.length;
            } catch (AccessControlException e) {
                return "DENIED";
            }
        }

        @Override
        public String trySetAccessible(Field f) {
            try {
                f.setAccessible(true);
                return "ALLOWED";
            } catch (AccessControlException e) {
                return "DENIED";
            }
        }

        @Override
        public String tryPublicLookupPrivate() {
            try {
                MethodHandles.publicLookup().findGetter(Target.class, "pub", String.class);
                return "ALLOWED";
            } catch (AccessControlException e) {
                return "DENIED";
            } catch (Throwable t) {
                return "ERR:" + t.getClass().getSimpleName();
            }
        }
    }

    @SuppressWarnings("removal")
    static class StackInspector extends SecurityManager {
        Class<?>[] context() {
            return getClassContext();
        }
    }

    static Class<?>[] nestedContextCall(StackInspector inspector) {
        return inspector.context();
    }

    @SuppressWarnings("removal")
    public static void main(String[] args) throws Exception {
        Class<?> deniedCls = DomainHelper.loadInStaticDomain(
                ReflectWorkerImpl.class, "file:/synthetic/reflect-none/");
        ReflectWorker denied = (ReflectWorker) deniedCls.getDeclaredConstructor().newInstance();

        Class<?> grantedCls = DomainHelper.loadInStaticDomain(
                ReflectWorkerImpl.class,
                "file:/synthetic/reflect-granted/",
                new RuntimePermission("accessDeclaredMembers"),
                new ReflectPermission("suppressAccessChecks"));
        ReflectWorker granted = (ReflectWorker) grantedCls.getDeclaredConstructor().newInstance();

        Field secretField = Target.class.getDeclaredField("secret");
        System.out.println("denied.declaredFields=" + denied.tryDeclaredFields());
        System.out.println("denied.setAccessible=" + denied.trySetAccessible(secretField));
        System.out.println("granted.declaredFields=" + granted.tryDeclaredFields());
        System.out.println("granted.setAccessible=" + granted.trySetAccessible(secretField));
        System.out.println("granted.publicLookup=" + granted.tryPublicLookupPrivate());

        // SecurityManager.getClassContext() accuracy across normal and JIT-warmed calls
        final StackInspector inspector = new StackInspector();
        Class<?>[] ctx = null;
        for (int i = 0; i < 300; i++) {
            ctx = nestedContextCall(inspector);
        }
        boolean topIsInspector = ctx != null && ctx.length >= 2 && ctx[0] == StackInspector.class;
        boolean secondIsTest = ctx != null && ctx.length >= 2 && ctx[1] == Test.class;
        System.out.println("getClassContext.topInspector=" + topIsInspector);
        System.out.println("getClassContext.secondTest=" + secondIsTest);

        // getClassContext inside doPrivileged still includes frames
        Class<?>[] privCtx = AccessController.doPrivileged(new PrivilegedAction<Class<?>[]>() {
            @Override
            public Class<?>[] run() {
                return inspector.context();
            }
        });
        boolean hasTestInPriv = false;
        for (Class<?> c : privCtx) {
            if (c == Test.class) {
                hasTestInPriv = true;
                break;
            }
        }
        System.out.println("getClassContext.inPrivileged.hasTest=" + hasTestInPriv);
    }
}
