import java.security.AccessControlException;
import java.security.AccessController;
import java.security.PrivilegedAction;
import java.util.PropertyPermission;

public class Test {
    private static final PropertyPermission TEST_PERM = new PropertyPermission("vt.secret.prop", "read");

    @SuppressWarnings("removal")
    public static void main(String[] args) throws Exception {
        // Main platform thread has AllPermission via all.policy
        AccessController.checkPermission(TEST_PERM);
        System.out.println("main.allowed=true");

        final String[] results = new String[2];
        Thread vt = Thread.startVirtualThread(() -> {
            // Virtual threads inherit NO_PERMISSIONS_ACC even when started from an AllPermission thread
            try {
                AccessController.checkPermission(TEST_PERM);
                results[0] = "UNEXPECTED_OK";
            } catch (AccessControlException e) {
                results[0] = "DENIED";
            }

            // doPrivileged from Test (which has AllPermission) overrides inherited NO_PERMISSIONS_ACC
            results[1] = AccessController.doPrivileged((PrivilegedAction<String>) () -> {
                try {
                    AccessController.checkPermission(TEST_PERM);
                    return "ALLOWED";
                } catch (AccessControlException e) {
                    return "DENIED";
                }
            });
        });
        vt.join();

        System.out.println("vt.unprivileged=" + results[0]);
        System.out.println("vt.privileged=" + results[1]);
    }
}
