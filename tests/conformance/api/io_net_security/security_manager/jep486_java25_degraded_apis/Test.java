import java.io.IOException;
import java.security.AccessControlContext;
import java.security.AccessControlException;
import java.security.AccessController;
import java.security.Policy;
import java.security.Principal;
import java.security.PrivilegedAction;
import java.security.PrivilegedActionException;
import java.security.PrivilegedExceptionAction;
import java.util.Collections;
import java.util.PropertyPermission;
import javax.security.auth.Subject;

public class Test {
    static final class TestPrincipal implements Principal {
        private final String name;
        TestPrincipal(String name) { this.name = name; }
        @Override public String getName() { return name; }
    }

    @SuppressWarnings("removal")
    public static void main(String[] args) throws Exception {
        System.out.println("sm.null=" + (System.getSecurityManager() == null));

        try {
            System.setSecurityManager(null);
            System.out.println("setNull=OK");
        } catch (UnsupportedOperationException e) {
            System.out.println("setNull=UOE");
        }

        try {
            System.setSecurityManager(new SecurityManager());
            System.out.println("setNonNull=OK");
        } catch (UnsupportedOperationException e) {
            System.out.println("setNonNull=UOE");
        }

        // Degraded AccessController.doPrivileged still runs actions and wraps checked exceptions
        String val = AccessController.doPrivileged((PrivilegedAction<String>) () -> "ran");
        System.out.println("doPriv.action=" + val);

        try {
            AccessController.doPrivileged((PrivilegedExceptionAction<String>) () -> {
                throw new IOException("j25-checked");
            });
            System.out.println("doPriv.checked=UNEXPECTED_OK");
        } catch (PrivilegedActionException e) {
            System.out.println("doPriv.checked=PAE:" + e.getCause().getClass().getSimpleName());
        }

        // Degraded AccessController.checkPermission and getContext().checkPermission
        PropertyPermission perm = new PropertyPermission("java.version", "read");
        try {
            AccessController.checkPermission(perm);
            System.out.println("ac.checkPerm=ALLOWED");
        } catch (AccessControlException e) {
            System.out.println("ac.checkPerm=ACE");
        }

        AccessControlContext acc = AccessController.getContext();
        System.out.println("acc.nonNull=" + (acc != null));
        try {
            acc.checkPermission(perm);
            System.out.println("acc.checkPerm=ALLOWED");
        } catch (AccessControlException e) {
            System.out.println("acc.checkPerm=ACE");
        }

        // Policy.getPolicy() returns a non-null degraded Policy
        Policy policy = Policy.getPolicy();
        System.out.println("policy.nonNull=" + (policy != null));
        System.out.println("policy.implies=" + policy.implies(Test.class.getProtectionDomain(), perm));

        // Subject.callAs + Subject.current work on Java 25 (JEP 486 replacement for Subject.doAs)
        Subject subj = new Subject(
                true,
                Collections.<Principal>singleton(new TestPrincipal("carol")),
                Collections.emptySet(),
                Collections.emptySet());
        String who = Subject.callAs(subj, () -> {
            Subject cur = Subject.current();
            return cur != null ? cur.getPrincipals().iterator().next().getName() : "NONE";
        });
        System.out.println("subject.callAs=" + who);
        System.out.println("subject.after=" + (Subject.current() == null));
    }
}
