import java.security.AccessControlException;
import java.security.Permission;
import java.util.PropertyPermission;

public class Test {
    @SuppressWarnings("removal")
    public static void main(String[] args) {
        SecurityManager prev = System.getSecurityManager();
        final String blockedProp = "conformance.blocked.property";
        SecurityManager sm = new SecurityManager() {
            @Override
            public void checkPermission(Permission perm) {
                if (perm instanceof PropertyPermission && blockedProp.equals(perm.getName())) {
                    throw new AccessControlException("blocked:" + blockedProp, perm);
                }
            }
        };
        try {
            System.setSecurityManager(sm);
            System.out.println("SM_SET:" + (System.getSecurityManager() == sm));
            try {
                System.getProperty(blockedProp);
                System.out.println("BLOCKED:UNEXPECTED_OK");
            } catch (AccessControlException e) {
                System.out.println("BLOCKED:AccessControlException");
            }
            // Unblocked property remains readable
            System.out.println("ALLOWED:" + (System.getProperty("java.version") != null));
        } catch (UnsupportedOperationException e) {
            System.out.println("SM_UOE");
        } finally {
            try {
                System.setSecurityManager(prev);
            } catch (Throwable ignored) {}
        }
    }
}
