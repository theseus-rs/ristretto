import java.security.AccessControlException;
import java.security.AccessController;
import java.security.PrivilegedAction;
import java.util.PropertyPermission;

public class Test {
    @SuppressWarnings("removal")
    public static void main(String[] args) {
        System.out.println("sm.null=" + (System.getSecurityManager() == null));

        try {
            System.setSecurityManager(new SecurityManager());
            System.out.println("setNonNull=UNEXPECTED_OK");
        } catch (UnsupportedOperationException e) {
            System.out.println("setNonNull=UOE");
        }

        try {
            System.setSecurityManager(null);
            System.out.println("setNull=OK");
        } catch (UnsupportedOperationException e) {
            System.out.println("setNull=UOE");
        }

        String priv = AccessController.doPrivileged(new PrivilegedAction<String>() {
            @Override
            public String run() {
                return "ran";
            }
        });
        System.out.println("doPrivileged=" + priv);

        try {
            AccessController.checkPermission(new PropertyPermission("java.version", "read"));
            System.out.println("checkPerm=OK");
        } catch (AccessControlException e) {
            System.out.println("checkPerm=ACE");
        }
    }
}
