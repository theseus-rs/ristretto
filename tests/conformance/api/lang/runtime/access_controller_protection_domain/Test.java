import java.security.AccessControlContext;
import java.security.AccessController;
import java.security.PrivilegedAction;
import java.security.ProtectionDomain;

public class Test {
    @SuppressWarnings("removal")
    public static void main(String[] args) {
        System.out.println("sm.null=" + (System.getSecurityManager() == null));

        AccessControlContext acc = AccessController.getContext();
        System.out.println("acc.nonNull=" + (acc != null));

        String result = AccessController.doPrivileged((PrivilegedAction<String>) () -> "ok");
        System.out.println("doPrivileged=" + result);

        ProtectionDomain appPd = Test.class.getProtectionDomain();
        System.out.println("app.pd.nonNull=" + (appPd != null));
        System.out.println("app.cs.nonNull=" + (appPd != null && appPd.getCodeSource() != null));

        ProtectionDomain bootPd = Object.class.getProtectionDomain();
        System.out.println("boot.pd.nonNull=" + (bootPd != null));
        System.out.println("boot.cs.null=" + (bootPd != null && bootPd.getCodeSource() == null));
    }
}
