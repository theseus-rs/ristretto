import java.security.Permission;
import java.util.PropertyPermission;

public class Test {
    @SuppressWarnings("removal")
    public static void main(String[] args) {
        System.out.println("initial.null=" + (System.getSecurityManager() == null));
        SecurityManager sm = new SecurityManager() {
            @Override
            public void checkPermission(Permission perm) {
                if (perm instanceof PropertyPermission && "jep411.secret".equals(perm.getName())) {
                    throw new SecurityException("jep411-denied");
                }
            }
        };
        System.setSecurityManager(sm);
        System.out.println("installed=" + (System.getSecurityManager() == sm));
        try {
            System.getProperty("jep411.secret");
            System.out.println("secret=UNEXPECTED_OK");
        } catch (SecurityException e) {
            System.out.println("secret=" + e.getMessage());
        }
        System.setSecurityManager(null);
        System.out.println("cleared=" + (System.getSecurityManager() == null));
    }
}
