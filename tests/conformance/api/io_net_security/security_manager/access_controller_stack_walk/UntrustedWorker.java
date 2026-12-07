import java.security.AccessControlContext;
import java.security.AccessControlException;
import java.security.AccessController;
import java.security.Permission;
import java.security.PrivilegedAction;
import java.security.ProtectionDomain;
import java.util.PropertyPermission;

@SuppressWarnings("removal")
public class UntrustedWorker implements Test.UntrustedEntry {
    private static final Permission SECRET_PERM = new PropertyPermission("sm.secret.prop", "read");

    @Override
    public String directCheck() {
        try {
            AccessController.checkPermission(SECRET_PERM);
            return "ALLOWED";
        } catch (AccessControlException e) {
            return "DENIED";
        }
    }

    @Override
    public String callTrustedNoPriv(Test.TrustedEntry trusted) {
        return trusted.noPrivCheck();
    }

    @Override
    public String callTrustedWithPriv(Test.TrustedEntry trusted) {
        return trusted.withPrivCheck();
    }

    @Override
    public String selfPrivilegedCheck() {
        return AccessController.doPrivileged(new PrivilegedAction<String>() {
            @Override
            public String run() {
                try {
                    AccessController.checkPermission(SECRET_PERM);
                    return "ALLOWED";
                } catch (AccessControlException e) {
                    return "DENIED";
                }
            }
        });
    }

    @Override
    public String lambdaPrivilegedCheck() {
        return AccessController.doPrivileged((PrivilegedAction<String>) () -> {
            try {
                AccessController.checkPermission(SECRET_PERM);
                return "ALLOWED";
            } catch (AccessControlException e) {
                return "DENIED";
            }
        });
    }

    @Override
    public String forgedAccEscalation() {
        AccessControlContext forged = new AccessControlContext(new ProtectionDomain[0]);
        return AccessController.doPrivileged(new PrivilegedAction<String>() {
            @Override
            public String run() {
                try {
                    AccessController.checkPermission(SECRET_PERM);
                    return "ALLOWED";
                } catch (AccessControlException e) {
                    return "DENIED";
                }
            }
        }, forged);
    }

    @Override
    public AccessControlContext captureContext() {
        return AccessController.getContext();
    }
}
