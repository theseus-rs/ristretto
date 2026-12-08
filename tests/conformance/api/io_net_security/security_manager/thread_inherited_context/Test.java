import java.security.AccessControlException;
import java.security.AccessController;
import java.security.AllPermission;
import java.security.PrivilegedAction;
import java.util.PropertyPermission;

public class Test {
    public interface TrustedWork {
        String runUnprivileged();
        String runPrivileged();
    }

    public interface UntrustedSpawner {
        Thread spawnThread(TrustedWork work, String[] results);
        String checkModifyThread(Thread target);
        String checkModifyGroup(ThreadGroup group);
    }

    @SuppressWarnings("removal")
    public static class TrustedWorkImpl implements TrustedWork {
        private static final PropertyPermission PERM = new PropertyPermission("thread.secret", "read");

        @Override
        public String runUnprivileged() {
            try {
                AccessController.checkPermission(PERM);
                return "ALLOWED";
            } catch (AccessControlException e) {
                return "DENIED";
            }
        }

        @Override
        public String runPrivileged() {
            return AccessController.doPrivileged(new PrivilegedAction<String>() {
                @Override
                public String run() {
                    try {
                        AccessController.checkPermission(PERM);
                        return "ALLOWED";
                    } catch (AccessControlException e) {
                        return "DENIED";
                    }
                }
            });
        }
    }

    @SuppressWarnings("removal")
    public static class UntrustedSpawnerImpl implements UntrustedSpawner {
        @Override
        public Thread spawnThread(final TrustedWork work, final String[] results) {
            return new Thread(new Runnable() {
                @Override
                public void run() {
                    results[0] = work.runUnprivileged();
                    results[1] = work.runPrivileged();
                }
            });
        }

        @Override
        public String checkModifyThread(Thread target) {
            try {
                target.setPriority(Thread.NORM_PRIORITY);
                return "ALLOWED";
            } catch (SecurityException e) {
                return "DENIED";
            }
        }

        @Override
        public String checkModifyGroup(ThreadGroup group) {
            try {
                group.checkAccess();
                return "ALLOWED";
            } catch (SecurityException e) {
                return "DENIED";
            }
        }
    }

    @SuppressWarnings("removal")
    public static void main(String[] args) throws Exception {
        Class<?>[] trustedClasses = DomainHelper.loadGroupInStaticDomain(
                new Class<?>[]{
                    TrustedWorkImpl.class,
                    Class.forName(TrustedWorkImpl.class.getName() + "$1"),
                },
                "file:/synthetic/trusted-thread/",
                new AllPermission());
        TrustedWork trustedWork = (TrustedWork) trustedClasses[0].getDeclaredConstructor().newInstance();

        Class<?>[] untrustedClasses = DomainHelper.loadGroupInStaticDomain(
                new Class<?>[]{
                    UntrustedSpawnerImpl.class,
                    Class.forName(UntrustedSpawnerImpl.class.getName() + "$1"),
                },
                "file:/synthetic/untrusted-thread/");
        UntrustedSpawner spawner = (UntrustedSpawner) untrustedClasses[0].getDeclaredConstructor().newInstance();

        // Child thread created by untrusted code inherits untrusted AccessControlContext
        String[] childResults = new String[2];
        Thread child = spawner.spawnThread(trustedWork, childResults);
        child.start();
        child.join();
        System.out.println("child.unprivileged=" + childResults[0]);
        System.out.println("child.privileged=" + childResults[1]);

        // Child thread created by trusted main thread inherits AllPermission context
        final String[] trustedChildRes = new String[1];
        Thread trustedChild = new Thread(new Runnable() {
            @Override
            public void run() {
                trustedChildRes[0] = trustedWork.runUnprivileged();
            }
        });
        trustedChild.start();
        trustedChild.join();
        System.out.println("trustedChild.unprivileged=" + trustedChildRes[0]);

        // SecurityManager.getThreadGroup() is non-null
        System.out.println("sm.threadGroup.nonNull=" + (System.getSecurityManager().getThreadGroup() != null));

        // System root thread group checkAccess from untrusted code
        ThreadGroup rootGroup = Thread.currentThread().getThreadGroup();
        while (rootGroup.getParent() != null) {
            rootGroup = rootGroup.getParent();
        }
        System.out.println("untrusted.checkRootGroup=" + spawner.checkModifyGroup(rootGroup));
    }
}
