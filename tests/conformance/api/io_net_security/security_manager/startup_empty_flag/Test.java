import java.security.AccessControlException;

public class Test {
    @SuppressWarnings("removal")
    public static void main(String[] args) {
        SecurityManager sm = System.getSecurityManager();
        System.out.println("sm.present=" + (sm != null));
        System.out.println("sm.class=" + (sm != null ? sm.getClass().getName() : "null"));
        System.out.println("os.name.readable=" + (System.getProperty("os.name") != null));
        try {
            System.getProperty("user.name");
            System.out.println("user.name=UNEXPECTED_OK");
        } catch (AccessControlException e) {
            System.out.println("user.name=DENIED");
        }
    }
}
