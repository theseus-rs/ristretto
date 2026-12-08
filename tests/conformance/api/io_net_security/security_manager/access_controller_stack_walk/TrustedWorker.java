import java.io.IOException;
import java.security.AccessControlContext;
import java.security.AccessControlException;
import java.security.AccessController;
import java.security.Permission;
import java.security.PrivilegedAction;
import java.security.PrivilegedActionException;
import java.security.PrivilegedExceptionAction;
import java.util.PropertyPermission;

@SuppressWarnings("removal")
public class TrustedWorker implements Test.TrustedEntry {
    private static final Permission SECRET_PERM = new PropertyPermission("sm.secret.prop", "read");

    @Override
    public String noPrivCheck() {
        try {
            AccessController.checkPermission(SECRET_PERM);
            return "ALLOWED";
        } catch (AccessControlException e) {
            return "DENIED";
        }
    }

    @Override
    public String withPrivCheck() {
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
    public String callUntrusted(Test.UntrustedEntry untrusted) {
        return untrusted.directCheck();
    }

    @Override
    public String withSavedContext(AccessControlContext acc) {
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
        }, acc);
    }

    @Override
    public String withLimitedPrivilege(final String propName) {
        return AccessController.doPrivileged(new PrivilegedAction<String>() {
            @Override
            public String run() {
                try {
                    AccessController.checkPermission(new PropertyPermission(propName, "read"));
                    return "ALLOWED";
                } catch (AccessControlException e) {
                    return "DENIED";
                }
            }
        }, null, new PropertyPermission("sm.limited.allowed", "read"));
    }

    @Override
    public String checkedExceptionWrapped() {
        try {
            AccessController.doPrivileged(new PrivilegedExceptionAction<String>() {
                @Override
                public String run() throws Exception {
                    throw new IOException("checked-boom");
                }
            });
            return "UNEXPECTED_OK";
        } catch (PrivilegedActionException e) {
            Throwable cause = e.getCause();
            return "PAE:" + (cause != null ? cause.getClass().getSimpleName() + ":" + cause.getMessage() : "null");
        }
    }

    @Override
    public String uncheckedExceptionPassThrough() {
        try {
            AccessController.doPrivileged(new PrivilegedExceptionAction<String>() {
                @Override
                public String run() {
                    throw new IllegalStateException("unchecked-boom");
                }
            });
            return "UNEXPECTED_OK";
        } catch (PrivilegedActionException e) {
            return "UNEXPECTED_PAE";
        } catch (IllegalStateException e) {
            return "ISE:" + e.getMessage();
        }
    }

    @Override
    public String errorPassThrough() {
        try {
            AccessController.doPrivileged(new PrivilegedExceptionAction<String>() {
                @Override
                public String run() {
                    throw new AssertionError("error-boom");
                }
            });
            return "UNEXPECTED_OK";
        } catch (PrivilegedActionException e) {
            return "UNEXPECTED_PAE";
        } catch (AssertionError e) {
            return "AE:" + e.getMessage();
        }
    }
}
