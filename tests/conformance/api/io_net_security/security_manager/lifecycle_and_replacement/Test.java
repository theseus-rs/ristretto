import java.security.Permission;

public class Test {
    @SuppressWarnings("removal")
    public static void main(String[] args) {
        System.out.println("initial=" + (System.getSecurityManager() == null));

        final boolean[] allowReplace = new boolean[]{false};
        SecurityManager sm1 = new SecurityManager() {
            @Override
            public void checkPermission(Permission perm) {
                if (perm instanceof RuntimePermission && "setSecurityManager".equals(perm.getName())) {
                    if (!allowReplace[0]) {
                        throw new SecurityException("replace-denied");
                    }
                }
            }
        };

        System.setSecurityManager(sm1);
        System.out.println("installed1=" + (System.getSecurityManager() == sm1));

        // Attempt replacement when setSecurityManager permission is denied
        try {
            System.setSecurityManager(new SecurityManager());
            System.out.println("replaceDenied=UNEXPECTED_OK");
        } catch (SecurityException e) {
            System.out.println("replaceDenied=" + e.getMessage());
        }
        System.out.println("stillSm1=" + (System.getSecurityManager() == sm1));

        // Attempt uninstall when setSecurityManager permission is denied
        try {
            System.setSecurityManager(null);
            System.out.println("uninstallDenied=UNEXPECTED_OK");
        } catch (SecurityException e) {
            System.out.println("uninstallDenied=" + e.getMessage());
        }

        // Permit replacement with a second SecurityManager
        allowReplace[0] = true;
        SecurityManager sm2 = new SecurityManager() {
            @Override
            public void checkPermission(Permission perm) {
                // Allow all checks so we can cleanly uninstall
            }
        };
        System.setSecurityManager(sm2);
        System.out.println("installed2=" + (System.getSecurityManager() == sm2));

        // Clean uninstall
        System.setSecurityManager(null);
        System.out.println("uninstalled=" + (System.getSecurityManager() == null));
    }
}
