import java.security.AccessControlException;

public class Test {
    @SuppressWarnings("removal")
    public static void main(String[] args) {
        SecurityManager sm = System.getSecurityManager();
        System.out.println("sm.present=" + (sm != null));
        System.out.println("sm.class=" + (sm != null ? sm.getClass().getName() : "null"));

        // Default JDK policy grants read access to standard read-only properties like java.version
        System.out.println("java.version.readable=" + (System.getProperty("java.version") != null));

        // Default JDK policy denies reading arbitrary system properties and setting properties
        try {
            System.getProperty("user.home");
            System.out.println("user.home=UNEXPECTED_OK");
        } catch (AccessControlException e) {
            System.out.println("user.home=DENIED");
        }

        try {
            System.setProperty("sm.test.prop", "value");
            System.out.println("setProperty=UNEXPECTED_OK");
        } catch (AccessControlException e) {
            System.out.println("setProperty=DENIED");
        }
    }
}
